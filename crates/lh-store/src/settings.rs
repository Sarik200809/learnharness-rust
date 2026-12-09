//! `<data>/settings.json`. TS: `src/store/settings.ts`.
//!
//! Reads and writes both run the TS sanitizer
//! (`sanitizeUserSettings`, `src/core/settings.ts:945-995`): known fields
//! are validated strictly (invalid ones drop, out-of-range numbers clamp),
//! unknown top-level keys are preserved verbatim (except the dead `chat`
//! section), and a section the sanitizer declined to emit rides back
//! through that same unknown-key loop — quirks included. On top of the
//! sanitizer, the store keeps a malformed file-access policy blocked
//! (TS `store/settings.ts:114-118,134-139`).
//!
//! [`normalize_base_url`] delegates parsing/canonicalization to the
//! `url` crate (the WHATWG URL parser behind TS's `new URL(...)`,
//! `src/core/settings.ts:295-307`) and mirrors TS's rejection rules on top.
//! Residual divergence: the `url` crate rejects invalid punycode labels
//! (`http://xn--a.com`) that Node's URL parser accepts; see the tests.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use lh_core::settings::{
    Settings, BACKGROUND_MODEL_ROLES, CURRENT_SETTINGS_VERSION, MODEL_SLOTS, THINKING_LEVELS,
};
use serde_json::{json, Map, Number, Value};
use url::Url;

use crate::atomic::{create_parent, is_truly_absent, write_text_atomic};
use crate::error::StoreError;
use crate::json::{parse_ts_json, to_ts_json};

/// The user settings file.
#[derive(Debug, Clone)]
pub struct SettingsStore {
    file: PathBuf,
}

impl SettingsStore {
    /// The record is `<data_dir>/settings.json`.
    pub fn new(data_dir: &Path) -> Self {
        Self {
            file: data_dir.join("settings.json"),
        }
    }

    fn parse(&self) -> Result<Option<Value>, io::Error> {
        let bytes = fs::read(&self.file)?;
        Ok(parse_ts_json(&String::from_utf8_lossy(&bytes))
            .map_err(|e| tracing::warn!(error = %e, "settings.json is corrupt"))
            .ok())
    }

    /// The stored record, or [`Settings::default`] when there is none or it
    /// cannot be read (TS `readSettings` returns `null`). The record is
    /// sanitized like TS's read path (`src/store/settings.ts:112`); unknown
    /// keys stay.
    pub fn load(&self) -> Result<Settings, StoreError> {
        let raw = match self.parse() {
            Ok(raw) => raw,
            Err(e) => {
                if e.kind() != io::ErrorKind::NotFound {
                    tracing::warn!(error = %e, "could not read settings.json");
                }
                None
            }
        };
        let Some(Value::Object(raw)) = raw else {
            return Ok(Settings::default());
        };
        let policy_ok = file_access_readable(&raw);
        let mut record = sanitize_user_settings(&raw);
        if !policy_ok {
            // Never let a malformed policy turn into unrestricted reads.
            block_file_access(&mut record);
        }
        Ok(Settings(record))
    }

    /// Persist the record (sanitized). TS: `writeSettings`
    /// (`src/store/settings.ts:131-142`).
    pub fn save(&self, settings: &Settings) -> Result<(), StoreError> {
        let mut record = sanitize_user_settings(&settings.0);
        match record.get("agent").and_then(|a| a.get("fileAccess")) {
            Some(policy) => {
                let policy = parse_file_access(policy).unwrap_or_else(blocked_policy);
                set_file_access(&mut record, policy);
            }
            // A corrupt file is repaired into a blocked policy, unless this
            // write supplies a valid one.
            None if !self.stored_file_access_readable() => block_file_access(&mut record),
            None => {}
        }
        let text = to_ts_json(&Value::Object(record));
        create_parent(&self.file)
            .and_then(|()| write_text_atomic(&self.file, &text, None, true))
            .map_err(|e| StoreError::io(&self.file, e))
    }

    /// TS: `readFileAccessSettings().ok`.
    fn stored_file_access_readable(&self) -> bool {
        match self.parse() {
            Ok(Some(Value::Object(raw))) => file_access_readable(&raw),
            Ok(_) => false,
            Err(e) => e.kind() == io::ErrorKind::NotFound && is_truly_absent(&self.file),
        }
    }
}

// ─── The sanitizer (TS `src/core/settings.ts:633-995`) ──────────────────────

/// `EXTRACTION_CHUNK_TOKENS_FLOOR` (`settings.ts:631`).
const EXTRACTION_CHUNK_TOKENS_FLOOR: f64 = 500.0;
/// `COMPACTION_THRESHOLD_FLOOR` (`settings.ts:926`).
const COMPACTION_THRESHOLD_FLOOR: f64 = 32_000.0;
/// `PROSE_FONT_MIN`/`MAX` (`settings.ts:635-636`).
const PROSE_FONT_MIN: f64 = 12.0;
const PROSE_FONT_MAX: f64 = 24.0;
/// `Number.MAX_SAFE_INTEGER` (`settings.ts:798`).
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// `CACHE_RETENTIONS` (`settings.ts:201`).
const CACHE_RETENTIONS: [&str; 3] = ["none", "short", "long"];
/// `SEARCH_ENGINES` ids (`src/core/search.ts:32-38`).
const SEARCH_ENGINE_IDS: [&str; 5] = ["tavily", "brave", "exa", "firecrawl", "ollama"];
/// `COLOR_OVERRIDE_KEYS` (`src/core/themes.ts:46-56`).
const COLOR_OVERRIDE_KEYS: [&str; 9] = [
    "surface",
    "border",
    "text",
    "textMuted",
    "accent",
    "code",
    "error",
    "success",
    "warning",
];
/// `DISCLOSURE_KINDS` (`settings.ts:420-427`).
const DISCLOSURE_KINDS: [&str; 3] = ["userThinking", "why", "agentThinking"];
/// `DICTATION_ENGINES` ids (`src/core/dictation.ts:1-11`).
const DICTATION_ENGINE_IDS: [&str; 5] = ["deepgram", "parakeet", "custom", "openai", "groq"];
/// `GROQ_DICTATION_MODELS` (`src/core/dictation.ts:12-16`).
const GROQ_DICTATION_MODELS: [&str; 2] = ["whisper-large-v3-turbo", "whisper-large-v3"];
/// `DICTATION_LANGUAGES` codes (`src/core/dictation.ts:31-104`, incl. `multi`).
const DICTATION_LANGUAGES: [&str; 105] = [
    "multi", "af", "af-ZA", "ar", "ar-AE", "ar-SA", "ar-QA", "ar-KW", "ar-SY", "ar-LB", "ar-PS",
    "ar-JO", "ar-EG", "ar-SD", "ar-TD", "ar-MA", "ar-DZ", "ar-TN", "ar-IQ", "ar-IR", "hy", "as",
    "as-IN", "be", "bn", "bs", "bg", "ca", "zh-HK", "zh", "zh-CN", "zh-Hans", "zh-TW", "zh-Hant",
    "hr", "cs", "cs-CZ", "da", "da-DK", "nl", "en", "en-US", "en-AU", "en-GB", "en-IN", "en-NZ",
    "et", "fi", "nl-BE", "fr", "fr-CA", "ka", "ka-GE", "de", "de-CH", "el", "gu", "gu-IN", "he",
    "hi", "hu", "id", "it", "ja", "kn", "kk", "kk-KZ", "ko", "ko-KR", "lv", "lt", "mk", "ms", "mr",
    "mn", "ne", "no", "ps", "ps-AF", "fa", "pl", "pt", "pt-BR", "pt-PT", "pa", "pa-IN", "ro", "ru",
    "sr", "sk", "sl", "es", "es-419", "sv", "sv-SE", "tl", "ta", "te", "th", "th-TH", "tr",
    "tr-TR", "uk", "ur", "vi",
];

/// ECMAScript `String.prototype.trim` whitespace (WhiteSpace + line
/// terminators, `settings.ts` `.trim()` calls).
fn is_js_trim_char(c: char) -> bool {
    matches!(c, '\t'..='\r' | ' ' | '\u{00a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_trim_char)
}

/// JS string length (UTF-16 code units), as in the `<= 2048`/`<= 256`
/// guards at `settings.ts:362-363`.
fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn is_js_space(c: char) -> bool {
    is_js_trim_char(c)
}

/// A finite JS `number`, or `None`.
fn finite_number(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.is_finite())
}

/// `Number.isInteger(value)` for a JSON number.
fn integer_number(v: &Value) -> Option<f64> {
    let n = v.as_f64()?;
    (n.fract() == 0.0).then_some(n)
}

/// A JSON number for a computed integer value: an `i64` while it is a safe
/// integer, else the `f64` the TS code would have held.
fn int_value(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() <= MAX_SAFE_INTEGER {
        Value::from(n as i64)
    } else {
        Number::from_f64(n).map_or(Value::Null, Value::Number)
    }
}

/// JS `Math.round` (half toward +∞, via `floor(x + 0.5)`), clamped.
fn clamp_rounded(v: f64, min: f64, max: f64) -> Value {
    int_value((v + 0.5).floor().clamp(min, max))
}

/// `positiveInt` (`settings.ts:713-715`): a positive integer, kept as written.
fn positive_int(v: &Value) -> Option<Value> {
    match v.as_f64() {
        Some(n) if n.fract() == 0.0 && n > 0.0 => Some(v.clone()),
        _ => None,
    }
}

/// `boolOrDrop` (`settings.ts:653-654`).
fn bool_or_drop(v: &Value) -> Option<bool> {
    v.as_bool()
}

/// `isHexColor` (`settings.ts:641-643`): `#rgb` / `#rrggbb`.
fn is_hex_color(s: &str) -> bool {
    let b = s.as_bytes();
    (b.len() == 4 || b.len() == 7)
        && b.first() == Some(&b'#')
        && b[1..].iter().all(|c| c.is_ascii_hexdigit())
}

/// `sanitizeHexOrNull` (`settings.ts:647-651`).
fn sanitize_hex_or_null(v: &Value) -> Value {
    match v {
        Value::Null => Value::Null,
        Value::String(s) if is_hex_color(s) => v.clone(),
        _ => Value::Null,
    }
}

/// `isThemeId` (`src/core/themes.ts:124-126`): slug grammar, length ≤ 64.
fn is_theme_id(v: &Value) -> bool {
    let Some(s) = v.as_str() else { return false };
    if s.is_empty() || s.len() > 64 {
        return false;
    }
    // /^[a-z0-9]+(?:-[a-z0-9]+)*$/
    let bytes = s.as_bytes();
    let part = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    !s.starts_with('-')
        && !s.ends_with('-')
        && !s.contains("--")
        && bytes.iter().all(|&b| part(b) || b == b'-')
}

/// `isTranscriptMaxWidth` (`settings.ts:475-483`): even integer 46–120.
fn is_transcript_max_width(v: &Value) -> bool {
    match integer_number(v) {
        Some(n) => (46.0..=120.0).contains(&n) && (n - 46.0) % 2.0 == 0.0,
        None => false,
    }
}

fn section(out: &mut Map<String, Value>, key: &str, value: Map<String, Value>) {
    out.insert(key.to_string(), Value::Object(value));
}

// `sanitizeGeneral` (`settings.ts:656-661`).
fn sanitize_general(raw: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(auto_update) = raw.get("autoUpdate").and_then(bool_or_drop) {
        out.insert("autoUpdate".into(), Value::Bool(auto_update));
    }
    out
}

// `sanitizeDictationSettings` (`settings.ts:358-366`).
fn sanitize_dictation(raw: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(engine) = raw.get("engine").and_then(Value::as_str) {
        if DICTATION_ENGINE_IDS.contains(&engine) {
            out.insert("engine".into(), Value::from(engine));
        }
    }
    if let Some(language) = raw.get("language").and_then(Value::as_str) {
        if DICTATION_LANGUAGES.contains(&language) {
            out.insert("language".into(), Value::from(language));
        }
    }
    if let Some(url) = raw.get("customBaseUrl").and_then(Value::as_str) {
        if js_len(url) <= 2048 {
            out.insert("customBaseUrl".into(), Value::from(normalize_base_url(url)));
        }
    }
    if let Some(model) = raw.get("customModel").and_then(Value::as_str) {
        if js_len(model) <= 256 {
            out.insert("customModel".into(), Value::from(js_trim(model)));
        }
    }
    if let Some(model) = raw.get("groqModel").and_then(Value::as_str) {
        if GROQ_DICTATION_MODELS.contains(&model) {
            out.insert("groqModel".into(), Value::from(model));
        }
    }
    out
}

// `sanitizeRoleOverride` (`settings.ts:673-693`).
fn sanitize_role_override(raw: &Value) -> Option<Map<String, Value>> {
    let r = raw.as_object()?;
    let mut out = Map::new();
    if let Some(model) = r.get("model").and_then(Value::as_object) {
        if let (Some(provider), Some(id)) = (model.get("provider"), model.get("id")) {
            if provider.is_string() && id.is_string() {
                let mut m = Map::new();
                m.insert("provider".into(), provider.clone());
                m.insert("id".into(), id.clone());
                out.insert("model".into(), Value::Object(m));
            }
        }
    }
    if let Some(level) = r.get("thinkingLevel").and_then(Value::as_str) {
        if THINKING_LEVELS.contains(&level) {
            out.insert("thinkingLevel".into(), Value::from(level));
        }
    }
    (!out.is_empty()).then_some(out)
}

// `sanitizeModels` (`settings.ts:698-710`).
fn sanitize_models(raw: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for slot in MODEL_SLOTS {
        let value = raw.get(slot);
        let mut cleaned = value.and_then(sanitize_role_override).unwrap_or_default();
        if let Some(retention) = value
            .and_then(Value::as_object)
            .and_then(|o| o.get("cacheRetention"))
            .and_then(Value::as_str)
        {
            if CACHE_RETENTIONS.contains(&retention) {
                cleaned.insert("cacheRetention".into(), Value::from(retention));
            }
        }
        if !cleaned.is_empty() {
            out.insert(slot.to_string(), Value::Object(cleaned));
        }
    }
    out
}

// `sanitizeCustomModelOverride` (`settings.ts:718-728`).
fn sanitize_custom_model_override(raw: &Value) -> Option<Map<String, Value>> {
    let rec = raw.as_object()?;
    let mut out = Map::new();
    if let Some(context) = rec.get("context").and_then(positive_int) {
        // TS applies Math.max(CUSTOM_MODEL_PIN_FLOOR=1, context)
        // (`settings.ts:723`); a positive integer already meets the floor.
        out.insert("context".into(), context);
    }
    if let Some(max_tokens) = rec.get("maxTokens").and_then(positive_int) {
        out.insert("maxTokens".into(), max_tokens);
    }
    if let Some(reasoning) = rec.get("reasoning").and_then(bool_or_drop) {
        out.insert("reasoning".into(), Value::Bool(reasoning));
    }
    (!out.is_empty()).then_some(out)
}

// `sanitizeCustomModelOverrides` without `liveIds` (`settings.ts:733-747`);
// the pruning variant belongs to the custom-provider routes, not the
// settings save path.
fn sanitize_custom_model_overrides(raw: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(map) = raw.as_object() else {
        return out;
    };
    for (key, value) in map {
        let id = js_trim(key);
        if id.is_empty() {
            continue;
        }
        if let Some(pin) = sanitize_custom_model_override(value) {
            out.insert(id.to_string(), Value::Object(pin));
        }
    }
    out
}

// `parseModelIds` (`settings.ts:287-291`).
fn parse_model_ids(raw: &Value) -> Vec<String> {
    let items: Vec<String> = match raw {
        Value::String(s) => s
            .split(|c| is_js_space(c) || c == ',')
            .filter_map(|p| {
                let t = js_trim(p);
                (!t.is_empty()).then(|| t.to_string())
            })
            .collect(),
        Value::Array(list) => list
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|s| {
                let t = js_trim(s);
                (!t.is_empty()).then(|| t.to_string())
            })
            .collect(),
        _ => Vec::new(),
    };
    let mut out: Vec<String> = Vec::new();
    for id in items {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

// `sanitizeCustomProvider` (`settings.ts:752-784`).
fn sanitize_custom_provider(raw: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(id) = raw.get("credentialBindingId").and_then(Value::as_str) {
        if id.len() == 32
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            out.insert("credentialBindingId".into(), Value::from(id));
        }
    }
    if let Some(mode) = raw.get("authMode").and_then(Value::as_str) {
        if mode == "keyless" || mode == "apiKey" {
            out.insert("authMode".into(), Value::from(mode));
        }
    }
    if let Some(base) = raw
        .get("baseUrl")
        .and_then(Value::as_str)
        .map(normalize_base_url)
    {
        if !base.is_empty() {
            out.insert("baseUrl".into(), Value::from(base));
        }
    }
    if let Some(Value::Array(models)) = raw.get("models") {
        let mut by_id: Map<String, Value> = Map::new();
        for entry in models {
            let Some(rec) = entry.as_object() else {
                continue;
            };
            let Some(id) = rec.get("id").and_then(Value::as_str) else {
                continue;
            };
            let id = js_trim(id);
            if id.is_empty() {
                continue;
            }
            let mut model = Map::new();
            model.insert("id".into(), Value::from(id));
            if rec.get("image") == Some(&Value::Bool(true)) {
                model.insert("image".into(), Value::Bool(true));
            }
            if rec.get("reasoning") == Some(&Value::Bool(true)) {
                model.insert("reasoning".into(), Value::Bool(true));
            }
            if let Some(context) = rec.get("context").and_then(positive_int) {
                model.insert("context".into(), context);
            }
            if let Some(max_tokens) = rec.get("maxTokens").and_then(positive_int) {
                model.insert("maxTokens".into(), max_tokens);
            }
            by_id.insert(id.to_string(), Value::Object(model));
        }
        out.insert("models".into(), Value::Array(by_id.into_values().collect()));
    }
    if let Some(overrides) = raw.get("overrides") {
        let pins = sanitize_custom_model_overrides(overrides);
        if !pins.is_empty() {
            section(&mut out, "overrides", pins);
        }
    }
    if let Some(manual) = raw.get("manualModels").map(parse_model_ids) {
        if !manual.is_empty() {
            out.insert(
                "manualModels".into(),
                Value::Array(manual.into_iter().map(Value::from).collect()),
            );
        }
    }
    out
}

// `sanitizeBooleanMap` (`settings.ts:786-793`).
fn sanitize_boolean_map(raw: &Value) -> Option<Map<String, Value>> {
    let map = raw.as_object()?;
    let mut out = Map::new();
    for (key, value) in map {
        if let Some(b) = value.as_bool() {
            out.insert(key.clone(), Value::Bool(b));
        }
    }
    (!out.is_empty()).then_some(out)
}

// `sanitizeAgent` (`settings.ts:795-838`).
fn sanitize_agent(raw: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(value) = raw.get("workerRequestConcurrency") {
        if let Some(n) = integer_number(value) {
            if n > 0.0 && n.abs() <= MAX_SAFE_INTEGER {
                out.insert("workerRequestConcurrency".into(), value.clone());
            }
        }
    }
    if let Some(models) = raw.get("models").and_then(Value::as_object) {
        let mut cleaned_models = Map::new();
        for (role, model_override) in models {
            if BACKGROUND_MODEL_ROLES.contains(&role.as_str()) {
                if let Some(cleaned) = sanitize_role_override(model_override) {
                    cleaned_models.insert(role.clone(), Value::Object(cleaned));
                }
            }
        }
        if !cleaned_models.is_empty() {
            section(&mut out, "models", cleaned_models);
        }
    }
    if let Some(tools) = raw.get("tools").and_then(sanitize_boolean_map) {
        section(&mut out, "tools", tools);
    }
    if let Some(prompts) = raw.get("prompts").and_then(sanitize_boolean_map) {
        section(&mut out, "prompts", prompts);
    }
    if let Some(engine) = raw
        .get("search")
        .and_then(Value::as_object)
        .and_then(|s| s.get("engine"))
        .and_then(Value::as_str)
    {
        if SEARCH_ENGINE_IDS.contains(&engine) {
            let mut search = Map::new();
            search.insert("engine".into(), Value::from(engine));
            section(&mut out, "search", search);
        }
    }
    if let Some(graph_tools) = raw.get("graphTools").and_then(Value::as_object) {
        match graph_tools.get("enabled") {
            None => section(&mut out, "graphTools", Map::new()),
            Some(enabled) => {
                if let Some(b) = enabled.as_bool() {
                    let mut gt = Map::new();
                    gt.insert("enabled".into(), Value::Bool(b));
                    section(&mut out, "graphTools", gt);
                }
            }
        }
    }
    if let Some(file_access) = raw.get("fileAccess") {
        let parsed = parse_file_access(file_access).unwrap_or_else(blocked_policy);
        out.insert("fileAccess".into(), parsed);
    }
    out
}

// `sanitizeMdRendering` (`settings.ts:840-850`).
fn sanitize_md_rendering(raw: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(r) = raw.as_object() else {
        return out;
    };
    if let Some(weight) = r.get("headingWeight").and_then(finite_number) {
        out.insert("headingWeight".into(), clamp_rounded(weight, 100.0, 900.0));
    }
    if let Some(bold) = r.get("boldColor") {
        out.insert("boldColor".into(), sanitize_hex_or_null(bold));
    }
    if let Some(italic) = r.get("italicColor") {
        out.insert("italicColor".into(), sanitize_hex_or_null(italic));
    }
    out
}

// `sanitizeAppearance` (`settings.ts:852-894`).
fn sanitize_appearance(raw: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(theme) = raw.get("theme") {
        if is_theme_id(theme) {
            out.insert("theme".into(), theme.clone());
        }
    }
    if let Some(background) = raw.get("background") {
        out.insert("background".into(), sanitize_hex_or_null(background));
    }
    if let Some(colors) = raw.get("colors").and_then(Value::as_object) {
        let mut kept = Map::new();
        for key in COLOR_OVERRIDE_KEYS {
            if let Some(value) = colors.get(key) {
                kept.insert(key.to_string(), sanitize_hex_or_null(value));
            }
        }
        section(&mut out, "colors", kept);
    }
    if let Some(font_family) = raw.get("fontFamily") {
        let value = match font_family.as_str() {
            Some(s) if !js_trim(s).is_empty() => font_family.clone(),
            _ => Value::Null,
        };
        out.insert("fontFamily".into(), value);
    }
    if let Some(size) = raw.get("proseFontSize").and_then(finite_number) {
        out.insert(
            "proseFontSize".into(),
            clamp_rounded(size, PROSE_FONT_MIN, PROSE_FONT_MAX),
        );
    }
    for key in ["codeLigatures", "sessionNameSerif", "compactSessionList"] {
        if let Some(b) = raw.get(key).and_then(bool_or_drop) {
            out.insert(key.into(), Value::Bool(b));
        }
    }
    if let Some(width) = raw.get("transcriptMaxWidth") {
        if is_transcript_max_width(width) {
            out.insert("transcriptMaxWidth".into(), width.clone());
        }
    }
    if let Some(b) = raw.get("adaptiveQuestions").and_then(bool_or_drop) {
        out.insert("adaptiveQuestions".into(), Value::Bool(b));
    }
    if let Some(md) = raw.get("mdRendering") {
        section(&mut out, "mdRendering", sanitize_md_rendering(md));
    }
    if let Some(expand) = raw.get("expandByDefault").and_then(Value::as_object) {
        let mut kept = Map::new();
        for kind in DISCLOSURE_KINDS {
            if let Some(b) = expand.get(kind).and_then(bool_or_drop) {
                kept.insert(kind.to_string(), Value::Bool(b));
            }
        }
        section(&mut out, "expandByDefault", kept);
    }
    out
}

// `sanitizeGraph` (`settings.ts:896-920`).
fn sanitize_graph(raw: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for key in ["enabled", "rendering"] {
        if let Some(b) = raw.get(key).and_then(bool_or_drop) {
            out.insert(key.into(), Value::Bool(b));
        }
    }
    if let Some(tokens) = raw.get("extractionChunkTokens").and_then(finite_number) {
        if tokens > 0.0 {
            out.insert(
                "extractionChunkTokens".into(),
                int_value(tokens.floor().max(EXTRACTION_CHUNK_TOKENS_FLOOR)),
            );
        }
    }
    out
}

// `sanitizeCompaction` (`settings.ts:928-937`).
fn sanitize_compaction(raw: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(b) = raw.get("includeReasoning").and_then(bool_or_drop) {
        out.insert("includeReasoning".into(), Value::Bool(b));
    }
    if let Some(tokens) = raw.get("thresholdTokens").and_then(finite_number) {
        if tokens > 0.0 {
            out.insert(
                "thresholdTokens".into(),
                int_value(tokens.floor().max(COMPACTION_THRESHOLD_FLOOR)),
            );
        }
    }
    out
}

/// `sanitizeUserSettings` (`settings.ts:945-995`), for an object record:
/// known sections in TS order, then unknown keys verbatim except `chat`.
/// A section that sanitized to "not emitted" (non-object input, or
/// `models` sanitizing empty) is picked up again by the unknown-key loop
/// when present in the raw record — the same quirk TS has.
fn sanitize_user_settings(raw: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    let version = raw
        .get("version")
        .filter(|v| integer_number(v).is_some_and(|n| n >= 1.0))
        .cloned()
        .unwrap_or_else(|| Value::from(CURRENT_SETTINGS_VERSION));
    out.insert("version".into(), version);

    if let Some(general) = raw.get("general").and_then(Value::as_object) {
        section(&mut out, "general", sanitize_general(general));
    }
    if let Some(dictation) = raw.get("dictation") {
        let cleaned = dictation
            .as_object()
            .map(sanitize_dictation)
            .unwrap_or_default();
        section(&mut out, "dictation", cleaned);
    }
    if let Some(claude_code) = raw.get("claudeCode") {
        let mut cleaned = Map::new();
        if let Some(enabled) = claude_code
            .as_object()
            .and_then(|o| o.get("enabled"))
            .and_then(bool_or_drop)
        {
            cleaned.insert("enabled".into(), Value::Bool(enabled));
        }
        section(&mut out, "claudeCode", cleaned);
    }
    if let Some(agent) = raw.get("agent").and_then(Value::as_object) {
        section(&mut out, "agent", sanitize_agent(agent));
    }
    if let Some(appearance) = raw.get("appearance").and_then(Value::as_object) {
        section(&mut out, "appearance", sanitize_appearance(appearance));
    }
    if let Some(models) = raw.get("models").and_then(Value::as_object) {
        let cleaned = sanitize_models(models);
        if !cleaned.is_empty() {
            section(&mut out, "models", cleaned);
        }
    }
    if let Some(cp) = raw.get("customProvider").and_then(Value::as_object) {
        section(&mut out, "customProvider", sanitize_custom_provider(cp));
    }
    if let Some(graph) = raw.get("graph").and_then(Value::as_object) {
        section(&mut out, "graph", sanitize_graph(graph));
    }
    // TS: `!== undefined && !== null && typeof === "object"` — arrays pass
    // (and sanitize empty); anything else non-object rides back below.
    if let Some(compaction) = raw.get("compaction") {
        if compaction.is_object() || compaction.is_array() {
            let cleaned = compaction
                .as_object()
                .map(sanitize_compaction)
                .unwrap_or_default();
            section(&mut out, "compaction", cleaned);
        }
    }

    for (key, value) in raw {
        if key == "chat" || out.contains_key(key) {
            continue;
        }
        out.insert(key.clone(), value.clone());
    }
    out
}

// ─── `normalizeBaseUrl` (`settings.ts:295-307`) ─────────────────────────────

/// Canonical base URL (TS `normalizeBaseUrl`, `src/core/settings.ts:295-307`):
/// JS-trim, parse with the WHATWG URL parser (`url` crate), require
/// http(s), reject any non-empty username/password or query/fragment (and
/// any literal `?`/`#` in the trimmed input, as TS does), then strip
/// trailing slashes from the serialized URL. `""` for anything invalid
/// ("not configured"). Host canonicalization (IDNA/punycode,
/// percent-decoding, IPv4 numeric forms, IPv6 compression, default-port
/// elision) comes from the URL parser, as in TS.
fn normalize_base_url(raw: &str) -> String {
    let value = js_trim(raw);
    if value.is_empty() {
        return String::new();
    }
    let Ok(url) = Url::parse(value) else {
        return String::new();
    };
    if url.scheme() != "http" && url.scheme() != "https" {
        return String::new();
    }
    // TS: `url.username || url.password || url.search || url.hash ||
    // value.includes("?") || value.includes("#")` — an empty query or
    // fragment still rejects via the literal `?`/`#` check (and via
    // `query()`/`fragment()` returning `Some("")`).
    let password_nonempty = url.password().is_some_and(|p| !p.is_empty());
    if !url.username().is_empty()
        || password_nonempty
        || url.query().is_some()
        || url.fragment().is_some()
        || value.contains('?')
        || value.contains('#')
    {
        return String::new();
    }
    url.as_str().trim_end_matches('/').to_string()
}

// ─── File access (pre-existing store strict view + parser) ─────────────────

/// TS: `isFileAccessFolder` (`src/core/file-access.ts:10-12`).
fn is_file_access_folder(folder: &str) -> bool {
    let b = folder.as_bytes();
    let drive =
        b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    !folder.contains('\0')
        && (folder == "~"
            || folder.starts_with("~/")
            || folder.starts_with('/')
            || folder.starts_with("\\\\")
            || drive)
}

/// TS: `parseFileAccessSettings` (`src/core/file-access.ts:20-41`). `None`
/// when the policy is malformed.
fn parse_file_access(raw: &Value) -> Option<Value> {
    let map = raw.as_object()?;
    if map.keys().any(|k| k != "restricted" && k != "folders") {
        return None;
    }
    let restricted = match map.get("restricted") {
        None => false,
        Some(v) => v.as_bool()?,
    };
    let mut folders: Vec<&str> = Vec::new();
    if let Some(list) = map.get("folders") {
        for entry in list.as_array()? {
            let folder = entry.as_str()?.trim();
            if !is_file_access_folder(folder) {
                return None;
            }
            if !folders.contains(&folder) {
                folders.push(folder);
            }
        }
    }
    Some(json!({"restricted": restricted, "folders": folders}))
}

/// The strict view of a stored record. TS: `fileAccessFromRecord`.
fn file_access_readable(record: &Map<String, Value>) -> bool {
    let Some(agent) = record.get("agent") else {
        return true;
    };
    let Some(agent) = agent.as_object() else {
        return false;
    };
    let Some(policy) = agent.get("fileAccess") else {
        return true;
    };
    parse_file_access(policy).is_some_and(|parsed| {
        parsed["folders"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .all(|folder| {
                folder == "~" || folder.starts_with("~/") || Path::new(folder).is_absolute()
            })
    })
}

fn blocked_policy() -> Value {
    json!({"restricted": true, "folders": []})
}

fn block_file_access(record: &mut Map<String, Value>) {
    set_file_access(record, blocked_policy());
}

fn set_file_access(record: &mut Map<String, Value>, policy: Value) {
    let agent = record
        .entry("agent")
        .or_insert_with(|| Value::Object(Map::new()));
    if !agent.is_object() {
        *agent = Value::Object(Map::new());
    }
    if let Some(agent) = agent.as_object_mut() {
        agent.insert("fileAccess".into(), policy);
    }
}
