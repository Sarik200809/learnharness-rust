//! The user settings record. TS: `src/core/settings.ts` (`UserSettings`).
//!
//! The record is delta-shaped: it stores explicit user choices only, and an
//! absent key resolves to the factory default. It is kept as an ordered JSON
//! object so unknown keys survive a read → write round trip.
//!
//! The accessors here read the record the way the TS read sanitizer
//! (`sanitizeUserSettings`) would see it: an invalid known value counts as
//! absent.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::dictation::{
    is_dictation_language, is_groq_dictation_model, selected_dictation_engine, DictationEngine,
    GROQ_MODELS,
};

/// TS: `CURRENT_SETTINGS_VERSION` in `src/core/settings.ts`.
pub const CURRENT_SETTINGS_VERSION: u64 = 1;

/// TS: `MODEL_SLOTS` in `src/core/settings.ts`.
pub const MODEL_SLOTS: [&str; 3] = ["strong", "cheap", "vision"];

/// TS: `BACKGROUND_MODEL_ROLES` in `src/core/settings.ts` — the roles whose
/// per-role overrides `agent.models` may carry.
pub const BACKGROUND_MODEL_ROLES: [&str; 6] = [
    "researcher",
    "demoBuilder",
    "visualMaker",
    "extractor",
    "auditor",
    "sideQuestion",
];

/// TS: `THINKING_LEVELS` in `src/core/settings.ts`.
pub const THINKING_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// TS: `FACTORY_SETTINGS.compaction.thresholdTokens`.
pub const DEFAULT_COMPACTION_THRESHOLD_TOKENS: u64 = 150_000;

/// TS: `COMPACTION_THRESHOLD_FLOOR`.
pub const COMPACTION_THRESHOLD_FLOOR: u64 = 32_000;

/// TS: `FACTORY_SETTINGS.agent.workerRequestConcurrency`.
pub const DEFAULT_WORKER_REQUEST_CONCURRENCY: u64 = 8;

/// TS: `EXTRACTION_CHUNK_TOKENS_FLOOR` in `src/core/settings.ts:631`.
pub const EXTRACTION_CHUNK_TOKENS_FLOOR: u64 = 500;

/// TS: `FACTORY_SETTINGS.graph.extractionChunkTokens` (`settings.ts:624`).
pub const DEFAULT_EXTRACTION_CHUNK_TOKENS: u64 = 4096;

/// TS: `CUSTOM_MODEL_DEFAULT_CONTEXT_WINDOW` (`settings.ts:233`).
pub const CUSTOM_MODEL_DEFAULT_CONTEXT_WINDOW: u64 = 8192;

/// TS: `CUSTOM_MODEL_DEFAULT_MAX_TOKENS` (`settings.ts:234`).
pub const CUSTOM_MODEL_DEFAULT_MAX_TOKENS: u64 = 4096;

/// TS: `CUSTOM_MODEL_PIN_FLOOR` (`settings.ts:237`).
pub const CUSTOM_MODEL_PIN_FLOOR: u64 = 1;

/// A per-role model/thinking override, field by field. TS:
/// `RoleModelOverride` in `src/core/settings.ts:66-72`, sanitized by
/// `sanitizeRoleOverride` (`settings.ts:673-690`): `model` survives only
/// with both string coordinates, `thinking_level` only when in
/// [`THINKING_LEVELS`]; an override with neither field drops to `None`.
/// Each field falls back independently at resolution (`resolveModelSpec`,
/// `settings-resolution.ts:173-187`), so a thinking-only override is a
/// real value here — unlike [`ModelSlot`], which requires a model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleModelOverride {
    /// `(provider, id)` when the override pins a well-formed model.
    pub model: Option<(String, String)>,
    /// The thinking-level swap, when declared and valid.
    pub thinking_level: Option<String>,
}

/// One custom-endpoint model, as sanitized by `sanitizeCustomProvider`
/// (`settings.ts:760-778`): `image`/`reasoning` survive only when declared
/// `true`; token counts only as positive integers. TS: `CustomModel`
/// (`settings.ts:242-253`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CustomModel {
    pub id: String,
    pub image: bool,
    pub reasoning: bool,
    pub context: Option<u64>,
    pub max_tokens: Option<u64>,
}

/// A user pin for one custom model (`settings.ts:255-264`, sanitized at
/// `settings.ts:718-728`): wins over endpoint metadata at resolution; absent
/// field = no pin. `reasoning` is tri-state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CustomModelOverride {
    pub reasoning: Option<bool>,
    pub context: Option<u64>,
    pub max_tokens: Option<u64>,
}

/// The single custom endpoint's stored config (non-secret: base URL + model
/// ids; the API key lives in the auth store). TS: `CustomProviderSettings`
/// (`settings.ts:267-285`), read through `sanitizeCustomProvider`
/// (`settings.ts:752-784`). `base_url` is the normalized form (`""` = not
/// configured); `auth_mode` is `"keyless"`/`"apiKey"` when declared.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CustomProviderSettings {
    /// Server-owned random authorization nonce (32 lowercase hex).
    pub credential_binding_id: Option<String>,
    /// Explicit authentication intent; never inferred from a saved key.
    pub auth_mode: Option<String>,
    /// Normalized base URL. Empty = not configured.
    pub base_url: String,
    pub models: Vec<CustomModel>,
    /// User pins keyed by model id.
    pub overrides: BTreeMap<String, CustomModelOverride>,
    /// Model ids the user typed by hand.
    pub manual_models: Vec<String>,
}

/// Factory `dictation.groqModel`. TS: `FACTORY_SETTINGS.dictation.groqModel`
/// (`src/core/settings.ts:607`).
pub const DEFAULT_GROQ_DICTATION_MODEL: &str = GROQ_MODELS[0];

/// The resolved dictation preference. TS: `DictationSettings` in
/// `src/core/settings.ts:349-356`, resolved over `FACTORY_SETTINGS.dictation`
/// (`settings.ts:607`) by `resolveSettings` (`settings-resolution.ts:209`).
///
/// `engine` is the exception to the factory spread: it stays the *saved*
/// selection (`None` = absent/invalid), because runtime selection must run
/// the saved value through `selectedDictationEngine` against live Deepgram
/// key presence — the factory `deepgram` would wrongly enable dictation on
/// a fresh install (TS `app/api/settings/route.ts:30-32` reads the saved
/// record, not the resolved one). Every other field is factory-resolved:
/// `language` defaults to `"en"`, `groq_model` to the factory turbo model,
/// the custom fields to `""`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictationSettings {
    /// Saved engine selection; `None` when absent or invalid on disk.
    pub engine: Option<DictationEngine>,
    /// Resolved language (factory `"en"` when absent/invalid).
    pub language: String,
    /// Normalized custom transcription base URL (`""` = not configured).
    pub custom_base_url: String,
    /// Custom transcription model name, trimmed (`""` = not configured).
    pub custom_model: String,
    /// Resolved Groq batch model (factory default when absent/invalid).
    pub groq_model: String,
}

impl Default for DictationSettings {
    fn default() -> Self {
        Self {
            engine: None,
            language: "en".into(),
            custom_base_url: String::new(),
            custom_model: String::new(),
            groq_model: DEFAULT_GROQ_DICTATION_MODEL.into(),
        }
    }
}

/// The whole settings record. TS: `UserSettings` in `src/core/settings.ts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Settings(pub Map<String, Value>);

impl Default for Settings {
    /// First boot: `{"version": 1}`, every knob at its factory default.
    fn default() -> Self {
        let mut m = Map::new();
        m.insert("version".into(), Value::from(CURRENT_SETTINGS_VERSION));
        Self(m)
    }
}

/// A configured model slot. TS: `ModelSlot` in `src/core/settings.ts`,
/// resolved as `resolveSlot` in `src/core/settings-resolution.ts` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSlot {
    pub provider: String,
    pub id: String,
    pub thinking_level: Option<String>,
}

/// Return `parent[key]` as an object, replacing anything that is not one.
fn object_entry<'a>(parent: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    let entry = parent
        .entry(key.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    match entry {
        Value::Object(map) => map,
        _ => unreachable!("the entry was just made an object"),
    }
}

/// `positiveInt` (`settings.ts:713-715`): an integer `> 0`, or `None`.
/// Float spellings of integers (`4096.0`) count, as JS `Number.isInteger` does.
fn positive_int_u64(v: &Value) -> Option<u64> {
    if let Some(u) = v.as_u64() {
        return (u > 0).then_some(u);
    }
    v.as_f64()
        .filter(|n| n.is_finite() && n.fract() == 0.0 && *n > 0.0 && *n < 1_844_674_407_370_955_1616.0)
        .map(|n| n as u64)
}

/// `parseModelIds` (`settings.ts:287-291`): a string splits on whitespace/
/// commas; an array keeps its string items. Trimmed, empties dropped,
/// first occurrence wins.
fn parse_model_ids(raw: &Value) -> Vec<String> {
    let is_js_space = |c: char| {
        matches!(c, '\t'..='\r' | ' ' | '\u{00a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
    };
    let items: Vec<String> = match raw {
        Value::String(s) => s
            .split(|c: char| is_js_space(c) || c == ',')
            .filter_map(|p| {
                let t = crate::custom_provider_auth::js_trim(p);
                (!t.is_empty()).then(|| t.to_string())
            })
            .collect(),
        Value::Array(list) => list
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|s| {
                let t = crate::custom_provider_auth::js_trim(s);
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

impl Settings {
    /// `models.<slot>`. `None` when the slot holds no well-formed model (a
    /// level-only slot is inert). TS: `sanitizeRoleOverride` + `resolveSlot`.
    pub fn model_slot(&self, slot: &str) -> Option<ModelSlot> {
        if !MODEL_SLOTS.contains(&slot) {
            return None;
        }
        let entry = self.0.get("models")?.get(slot)?;
        let model = entry.get("model")?;
        Some(ModelSlot {
            provider: model.get("provider")?.as_str()?.to_string(),
            id: model.get("id")?.as_str()?.to_string(),
            thinking_level: entry
                .get("thinkingLevel")
                .and_then(Value::as_str)
                .filter(|level| THINKING_LEVELS.contains(level))
                .map(str::to_string),
        })
    }

    /// Replace the model and thinking level of one slot. `None` (or a level
    /// outside the TS enum, which the TS sanitizer drops) removes
    /// `thinkingLevel`. Other keys in the slot, such as `cacheRetention`, stay.
    /// Unknown slot names are ignored, as the TS sanitizer drops them.
    pub fn set_model_slot(
        &mut self,
        slot: &str,
        provider: &str,
        id: &str,
        thinking_level: Option<&str>,
    ) {
        if !MODEL_SLOTS.contains(&slot) {
            return;
        }
        let models = object_entry(&mut self.0, "models");
        let entry = object_entry(models, slot);
        let old = std::mem::take(entry);

        let mut model = Map::new();
        model.insert("provider".into(), Value::from(provider));
        model.insert("id".into(), Value::from(id));
        // Key order of the TS sanitizer: model, thinkingLevel, then the rest.
        entry.insert("model".into(), Value::Object(model));
        if let Some(level) = thinking_level.filter(|level| THINKING_LEVELS.contains(level)) {
            entry.insert("thinkingLevel".into(), Value::from(level));
        }
        for (key, value) in old {
            if key != "model" && key != "thinkingLevel" {
                entry.insert(key, value);
            }
        }
    }

    fn agent_tool(&self, tool: &str) -> Option<bool> {
        self.0.get("agent")?.get("tools")?.get(tool)?.as_bool()
    }

    /// `agent.tools.<tool>`: only an explicit `false` disables a tool.
    /// TS: `filterEnabledTools` in `src/core/pending.ts`.
    pub fn tool_enabled(&self, tool: &str) -> bool {
        self.agent_tool(tool) != Some(false)
    }

    /// `agent.tools.explain === true` switches quizzing to free recall.
    /// TS: `quizMechanics` in `src/agent/tools.ts`.
    pub fn explain_mode(&self) -> bool {
        self.agent_tool("explain") == Some(true)
    }

    /// `compaction.thresholdTokens`: a positive number is floored and clamped
    /// up to [`COMPACTION_THRESHOLD_FLOOR`]; anything else resolves to the
    /// factory default. TS: `sanitizeCompaction` + `resolveSettings`.
    /// `compaction.includeReasoning`: only a declared JSON `true`
    /// counts (the TS sanitizer's bool-or-drop, then `?? false`).
    /// TS: `sanitizeCompaction`/`resolveSettings` in
    /// `src/core/settings.ts:928-937`, `settings-resolution.ts:256`.
    pub fn compaction_include_reasoning(&self) -> bool {
        self.0
            .get("compaction")
            .and_then(|c| c.get("includeReasoning"))
            .and_then(Value::as_bool)
            == Some(true)
    }

    /// `agent.workerRequestConcurrency`: a positive safe whole number is
    /// kept; anything else (absent, zero, negative, fractional, a string,
    /// beyond the JS safe-integer bound) counts as absent and resolves to
    /// the factory default 8 — never clamped. TS: `sanitizeAgent`
    /// (`settings.ts:798-800`, invalid disk values drop) +
    /// `resolveSettings` (`settings-resolution.ts:211`,
    /// `?? FACTORY_SETTINGS.agent.workerRequestConcurrency`).
    pub fn worker_request_concurrency(&self) -> u64 {
        // Integer literals keep their exact serde form (`as_u64`/`as_i64`);
        // float literals (`3.0`) go through f64, where the safe bound is
        // 2^53 — `MAX_SAFE_INTEGER as f64` would round UP to 2^53 and
        // wrongly admit it. `Number.isSafeInteger` rejects 2^53 itself.
        const TWO_POW_53: f64 = 9_007_199_254_740_992.0;
        let kept = self
            .0
            .get("agent")
            .and_then(|a| a.get("workerRequestConcurrency"))
            .and_then(|v| {
                if let Some(u) = v.as_u64() {
                    (u > 0 && u <= crate::plugin_questions::MAX_SAFE_INTEGER).then_some(u)
                } else if let Some(i) = v.as_i64() {
                    (i > 0 && (i as u64) <= crate::plugin_questions::MAX_SAFE_INTEGER)
                        .then_some(i as u64)
                } else if let Some(f) = v.as_f64() {
                    (f.is_finite() && f.fract() == 0.0 && f > 0.0 && f < TWO_POW_53)
                        .then_some(f as u64)
                } else {
                    None
                }
            });
        kept.unwrap_or(DEFAULT_WORKER_REQUEST_CONCURRENCY)
    }

    /// `graph.enabled`: only a declared JSON boolean counts; absent (or a
    /// sanitizer-dropped non-boolean) resolves to the factory `true`.
    /// TS: `sanitizeGraph` (`settings.ts:911-912`, `boolOrDrop`) +
    /// `resolveSettings` (`settings-resolution.ts:245`, `?? FACTORY`).
    pub fn graph_enabled(&self) -> bool {
        self.0
            .get("graph")
            .and_then(|g| g.get("enabled"))
            .and_then(Value::as_bool)
            .unwrap_or(true)
    }

    /// `graph.extractionChunkTokens`: a finite positive number floors and
    /// clamps up to [`EXTRACTION_CHUNK_TOKENS_FLOOR`]; anything else
    /// (absent, `<= 0`, non-finite, non-number) resolves to the factory
    /// 4096. The disk sanitizer already clamps stored values; the floor
    /// is re-applied here defensively so a hand-edited record still
    /// clamps up. TS: `sanitizeGraph` (`settings.ts:915-918`) +
    /// `resolveSettings` (`settings-resolution.ts:252`).
    pub fn extraction_chunk_tokens(&self) -> u64 {
        self.0
            .get("graph")
            .and_then(|g| g.get("extractionChunkTokens"))
            .and_then(Value::as_f64)
            .filter(|tokens| tokens.is_finite() && *tokens > 0.0)
            .map(|tokens| (tokens.floor() as u64).max(EXTRACTION_CHUNK_TOKENS_FLOOR))
            .unwrap_or(DEFAULT_EXTRACTION_CHUNK_TOKENS)
    }

    /// `agent.models.<role>` for a background role, sanitized the way
    /// `sanitizeRoleOverride` (`settings.ts:673-690`) sanitizes it and
    /// gated to [`BACKGROUND_MODEL_ROLES`] like `resolveRoleSpec`
    /// (`settings-resolution.ts:150-154`): a non-background role, a
    /// non-object entry, or an entry with neither a well-formed model
    /// nor a valid thinking level reads as absent (`None`).
    pub fn role_override(&self, role: &str) -> Option<RoleModelOverride> {
        if !BACKGROUND_MODEL_ROLES.contains(&role) {
            return None;
        }
        let entry = self
            .0
            .get("agent")
            .and_then(|a| a.get("models"))
            .and_then(|m| m.get(role))?;
        let model = entry.get("model").and_then(|m| {
            Some((
                m.get("provider")?.as_str()?.to_string(),
                m.get("id")?.as_str()?.to_string(),
            ))
        });
        let thinking_level = entry
            .get("thinkingLevel")
            .and_then(Value::as_str)
            .filter(|level| THINKING_LEVELS.contains(level))
            .map(str::to_string);
        if model.is_none() && thinking_level.is_none() {
            return None;
        }
        Some(RoleModelOverride {
            model,
            thinking_level,
        })
    }

    /// `customProvider`, sanitized the way `sanitizeCustomProvider`
    /// (`settings.ts:752-784`) sanitizes it — the disk reader already did,
    /// and this re-applies the same law so a hand-built record reads the
    /// same. `None` when the section is absent or not an object.
    /// TS: `CustomProviderSettings` (`settings.ts:267-285`).
    pub fn custom_provider(&self) -> Option<CustomProviderSettings> {
        let raw = self.0.get("customProvider")?.as_object()?;
        let mut cp = CustomProviderSettings::default();
        if let Some(id) = raw.get("credentialBindingId").and_then(Value::as_str) {
            if crate::custom_provider_auth::is_binding_id(id) {
                cp.credential_binding_id = Some(id.to_string());
            }
        }
        if let Some(mode) = raw.get("authMode").and_then(Value::as_str) {
            if mode == "keyless" || mode == "apiKey" {
                cp.auth_mode = Some(mode.to_string());
            }
        }
        if let Some(base) = raw.get("baseUrl").and_then(Value::as_str) {
            cp.base_url = crate::custom_provider_auth::normalize_base_url(base);
        }
        if let Some(models) = raw.get("models").and_then(Value::as_array) {
            for entry in models {
                let Some(rec) = entry.as_object() else { continue };
                let Some(id) = rec.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let id = crate::custom_provider_auth::js_trim(id);
                if id.is_empty() {
                    continue;
                }
                let model = CustomModel {
                    id: id.to_string(),
                    image: rec.get("image").and_then(Value::as_bool) == Some(true),
                    reasoning: rec.get("reasoning").and_then(Value::as_bool) == Some(true),
                    context: rec.get("context").and_then(positive_int_u64),
                    max_tokens: rec.get("maxTokens").and_then(positive_int_u64),
                };
                // TS Map semantics: a later duplicate replaces the value at
                // the first insertion's position.
                match cp.models.iter_mut().find(|m| m.id == model.id) {
                    Some(existing) => *existing = model,
                    None => cp.models.push(model),
                }
            }
        }
        if let Some(overrides) = raw.get("overrides").and_then(Value::as_object) {
            for (key, value) in overrides {
                let id = crate::custom_provider_auth::js_trim(key);
                if id.is_empty() {
                    continue;
                }
                let Some(pin) = value.as_object().and_then(|pin_raw| {
                    let pin = CustomModelOverride {
                        reasoning: pin_raw.get("reasoning").and_then(Value::as_bool),
                        context: pin_raw.get("context").and_then(positive_int_u64),
                        max_tokens: pin_raw.get("maxTokens").and_then(positive_int_u64),
                    };
                    (pin.reasoning.is_some() || pin.context.is_some() || pin.max_tokens.is_some())
                        .then_some(pin)
                }) else {
                    continue;
                };
                cp.overrides.insert(id.to_string(), pin);
            }
        }
        if let Some(manual) = raw.get("manualModels") {
            cp.manual_models = parse_model_ids(manual);
        }
        Some(cp)
    }

    /// Write the `customProvider` section the way the TS sanitizer emits it
    /// (`settings.ts:752-784` key order: credentialBindingId, authMode,
    /// baseUrl, models, overrides, manualModels); `None` removes the section
    /// (TS commit with no config, `custom-provider-http.ts:74`). Invalid
    /// coordinates (bad binding id/mode, unnormalizable URL) drop exactly as
    /// the sanitizer drops them; the store sanitizes again on save.
    pub fn set_custom_provider(&mut self, cp: Option<&CustomProviderSettings>) {
        let Some(cp) = cp else {
            self.0.shift_remove("customProvider");
            return;
        };
        let mut section = Map::new();
        if let Some(id) = cp
            .credential_binding_id
            .as_deref()
            .filter(|id| crate::custom_provider_auth::is_binding_id(id))
        {
            section.insert("credentialBindingId".into(), Value::from(id));
        }
        if let Some(mode) = cp
            .auth_mode
            .as_deref()
            .filter(|m| *m == "keyless" || *m == "apiKey")
        {
            section.insert("authMode".into(), Value::from(mode));
        }
        let base = crate::custom_provider_auth::normalize_base_url(&cp.base_url);
        if !base.is_empty() {
            section.insert("baseUrl".into(), Value::from(base));
        }
        let models: Vec<Value> = cp
            .models
            .iter()
            .map(|m| {
                let mut model = Map::new();
                model.insert("id".into(), Value::from(m.id.clone()));
                if m.image {
                    model.insert("image".into(), Value::Bool(true));
                }
                if m.reasoning {
                    model.insert("reasoning".into(), Value::Bool(true));
                }
                if let Some(context) = m.context {
                    model.insert("context".into(), Value::from(context));
                }
                if let Some(max_tokens) = m.max_tokens {
                    model.insert("maxTokens".into(), Value::from(max_tokens));
                }
                Value::Object(model)
            })
            .collect();
        section.insert("models".into(), Value::Array(models));
        if !cp.overrides.is_empty() {
            let mut overrides = Map::new();
            for (id, pin) in &cp.overrides {
                let mut out = Map::new();
                if let Some(context) = pin.context {
                    out.insert("context".into(), Value::from(context.max(CUSTOM_MODEL_PIN_FLOOR)));
                }
                if let Some(max_tokens) = pin.max_tokens {
                    out.insert(
                        "maxTokens".into(),
                        Value::from(max_tokens.max(CUSTOM_MODEL_PIN_FLOOR)),
                    );
                }
                if let Some(reasoning) = pin.reasoning {
                    out.insert("reasoning".into(), Value::Bool(reasoning));
                }
                if !out.is_empty() {
                    overrides.insert(id.clone(), Value::Object(out));
                }
            }
            if !overrides.is_empty() {
                section.insert("overrides".into(), Value::Object(overrides));
            }
        }
        if !cp.manual_models.is_empty() {
            section.insert(
                "manualModels".into(),
                Value::Array(cp.manual_models.iter().cloned().map(Value::from).collect()),
            );
        }
        self.0.insert("customProvider".into(), Value::Object(section));
    }

    /// `dictation`, resolved over the factory defaults the way
    /// `resolveSettings` does (`settings-resolution.ts:209`, factory at
    /// `settings.ts:607`), with the TS read sanitizer's law re-applied
    /// defensively (`sanitizeDictationSettings`, `settings.ts:358-366`):
    /// an invalid engine/language/groq model counts as absent, a
    /// `customBaseUrl` longer than 2048 UTF-16 units drops (and the rest
    /// is normalized), a `customModel` longer than 256 drops (and the
    /// rest is JS-trimmed). The store sanitizer already enforced this on
    /// disk; `engine` remains the saved selection — see
    /// [`DictationSettings`]. TS: `DictationSettings`
    /// (`settings.ts:349-356`).
    pub fn dictation(&self) -> DictationSettings {
        let mut out = DictationSettings::default();
        let Some(raw) = self.0.get("dictation").and_then(Value::as_object) else {
            return out;
        };
        if let Some(engine) = raw.get("engine").and_then(Value::as_str) {
            out.engine = DictationEngine::from_id(engine);
        }
        if let Some(language) = raw
            .get("language")
            .and_then(Value::as_str)
            .filter(|l| is_dictation_language(l))
        {
            out.language = language.to_string();
        }
        if let Some(url) = raw.get("customBaseUrl").and_then(Value::as_str) {
            // TS guards on JS string length (UTF-16 code units).
            if url.encode_utf16().count() <= 2048 {
                out.custom_base_url = crate::custom_provider_auth::normalize_base_url(url);
            }
        }
        if let Some(model) = raw.get("customModel").and_then(Value::as_str) {
            if model.encode_utf16().count() <= 256 {
                out.custom_model = crate::custom_provider_auth::js_trim(model).to_string();
            }
        }
        if let Some(model) = raw
            .get("groqModel")
            .and_then(Value::as_str)
            .filter(|m| is_groq_dictation_model(m))
        {
            out.groq_model = model.to_string();
        }
        out
    }

    /// The runtime dictation engine selection: the saved engine wins,
    /// else Deepgram only when its key is (currently) present — never
    /// inferred from other keys. `deepgram_key_present` is computed by
    /// the caller (live auth/env read). TS: `selectedDictationEngine`
    /// (`src/core/dictation.ts:23-25`) over the saved record's engine
    /// (`app/api/settings/route.ts:30-32`; the route's malformed-record
    /// gate is the server snapshot layer's job, not this accessor's).
    pub fn dictation_engine_selected(
        &self,
        deepgram_key_present: bool,
    ) -> Option<DictationEngine> {
        selected_dictation_engine(self.dictation().engine, deepgram_key_present)
    }

    pub fn compaction_threshold(&self) -> u64 {
        self.0
            .get("compaction")
            .and_then(|c| c.get("thresholdTokens"))
            .and_then(Value::as_f64)
            .filter(|tokens| tokens.is_finite() && *tokens > 0.0)
            // `as` saturates for values beyond u64.
            .map(|tokens| (tokens.floor() as u64).max(COMPACTION_THRESHOLD_FLOOR))
            .unwrap_or(DEFAULT_COMPACTION_THRESHOLD_TOKENS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn settings(v: Value) -> Settings {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn default_is_version_one_and_factory_values() {
        let s = Settings::default();
        assert_eq!(Value::Object(s.0.clone()), json!({"version": 1}));
        assert_eq!(s.model_slot("strong"), None);
        assert!(s.tool_enabled("research"));
        assert!(!s.explain_mode());
        assert_eq!(s.compaction_threshold(), 150_000);
    }

    #[test]
    fn slot_set_and_get() {
        let mut s = Settings::default();
        s.set_model_slot("strong", "openrouter", "a/b", Some("low"));
        assert_eq!(
            s.model_slot("strong"),
            Some(ModelSlot {
                provider: "openrouter".into(),
                id: "a/b".into(),
                thinking_level: Some("low".into())
            })
        );
        assert_eq!(s.model_slot("cheap"), None);
        s.set_model_slot("strong", "anthropic", "c", None);
        assert_eq!(s.model_slot("strong").unwrap().thinking_level, None);
        assert_eq!(
            s.0["models"]["strong"],
            json!({"model": {"provider": "anthropic", "id": "c"}})
        );
    }

    // parity: learnharness/src/core/settings.ts:683 sanitizeModels
    #[test]
    fn slot_set_keeps_other_keys_in_sanitizer_order() {
        let mut s = settings(
            json!({"version": 1, "models": {"cheap": {"cacheRetention": "long"}, "future": 1}}),
        );
        assert_eq!(
            s.model_slot("cheap"),
            None,
            "a slot without a model is inert"
        );
        s.set_model_slot("cheap", "p", "i", Some("high"));
        let keys: Vec<_> = s.0["models"]["cheap"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys, ["model", "thinkingLevel", "cacheRetention"]);
        assert_eq!(s.0["models"]["future"], json!(1));
    }

    #[test]
    fn invalid_values_read_as_absent() {
        let mut s = settings(
            json!({"models": {"strong": {"model": {"provider": "p", "id": "i"}, "thinkingLevel": "huge"}, "cheap": {"model": {"provider": "p"}}}}),
        );
        assert_eq!(s.model_slot("strong").unwrap().thinking_level, None);
        assert_eq!(s.model_slot("cheap"), None);
        s.set_model_slot("nope", "p", "i", None);
        assert_eq!(s.model_slot("nope"), None);
        assert!(s.0["models"].get("nope").is_none());
    }

    // parity: learnharness/src/core/pending.ts:108 filterEnabledTools
    #[test]
    fn tool_toggles() {
        let s = settings(
            json!({"agent": {"tools": {"research": false, "demo": true, "visual": "false", "explain": true}}}),
        );
        assert!(!s.tool_enabled("research"));
        assert!(s.tool_enabled("demo"));
        assert!(s.tool_enabled("visual"));
        assert!(s.tool_enabled("pdf"));
        assert!(s.explain_mode());
        assert!(!settings(json!({"agent": {"tools": {"explain": false}}})).explain_mode());
    }

    // parity: learnharness/src/core/settings.ts:798-800 sanitizeAgent,
    // settings-resolution.ts:211 resolveSettings (spec 03 §4.2) —
    // tests/settings-resolution.test.ts:28-35, tests/settings.test.ts:60-64
    #[test]
    fn worker_request_concurrency_drops_invalid_values() {
        let c = |v: Value| {
            settings(json!({"agent": {"workerRequestConcurrency": v}})).worker_request_concurrency()
        };
        assert_eq!(c(json!(3)), 3);
        assert_eq!(c(json!(1)), 1);
        assert_eq!(c(json!(29)), 29);
        // Absent and every invalid shape resolve to the factory 8.
        assert_eq!(settings(json!({})).worker_request_concurrency(), 8);
        assert_eq!(
            settings(json!({"agent": {}})).worker_request_concurrency(),
            8
        );
        for invalid in [
            json!(0),
            json!(-1),
            json!(1.5),
            json!("2"),
            json!(null),
            json!(true),
        ] {
            assert_eq!(c(invalid), 8);
        }
        assert_eq!(
            c(json!(9_007_199_254_740_992_u64)),
            8,
            "MAX_SAFE_INTEGER + 1 drops"
        );
    }

    // parity: learnharness/src/core/settings.ts:928-937,
    // settings-resolution.ts:256 — spec 03 §6.1
    #[test]
    fn compaction_include_reasoning_is_declared_true_only() {
        let r = |v: Value| {
            settings(json!({"compaction": {"includeReasoning": v}})).compaction_include_reasoning()
        };
        assert!(r(json!(true)));
        assert!(!r(json!(false)));
        assert!(!r(json!("true")));
        assert!(!r(json!(1)));
        assert!(!settings(json!({})).compaction_include_reasoning());
        assert!(!settings(json!({"compaction": {}})).compaction_include_reasoning());
    }

    // parity: learnharness/src/core/settings.ts:911-912 sanitizeGraph,
    // settings-resolution.ts:245 — spec 04 §2.3
    #[test]
    fn graph_enabled_is_declared_bool_or_factory_true() {
        let g = |v: Value| settings(json!({"graph": {"enabled": v}})).graph_enabled();
        assert!(g(json!(true)));
        assert!(!g(json!(false)));
        // Non-booleans drop in the sanitizer, so the factory true resumes.
        assert!(g(json!("false")));
        assert!(g(json!(0)));
        assert!(g(json!(null)));
        assert!(settings(json!({})).graph_enabled());
        assert!(settings(json!({"graph": {}})).graph_enabled());
        assert!(settings(json!({"graph": 7})).graph_enabled());
    }

    // parity: learnharness/src/core/settings.ts:915-918 sanitizeGraph,
    // settings-resolution.ts:252 — spec 04 §2.3
    #[test]
    fn extraction_chunk_tokens_floors_clamps_and_defaults() {
        let t = |v: Value| {
            settings(json!({"graph": {"extractionChunkTokens": v}})).extraction_chunk_tokens()
        };
        assert_eq!(t(json!(6000)), 6000);
        assert_eq!(t(json!(4096.9)), 4096);
        assert_eq!(t(json!(500.9)), 500);
        // Below the floor clamps UP (defensive re-application of the
        // sanitizer's clamp), never rejected on the read path.
        assert_eq!(t(json!(499)), 500);
        assert_eq!(t(json!(499.9)), 500);
        assert_eq!(t(json!(1)), 500);
        // <= 0 / non-number resolve to the factory 4096, NOT the floor.
        assert_eq!(t(json!(0)), 4096);
        assert_eq!(t(json!(-5)), 4096);
        assert_eq!(t(json!("8192")), 4096);
        assert_eq!(t(json!(null)), 4096);
        assert_eq!(t(json!(true)), 4096);
        assert_eq!(settings(json!({})).extraction_chunk_tokens(), 4096);
        assert_eq!(
            settings(json!({"graph": {}})).extraction_chunk_tokens(),
            4096
        );
    }

    // parity: learnharness/src/core/settings.ts:673-690 sanitizeRoleOverride,
    // settings-resolution.ts:150-154 resolveRoleSpec — spec 04 §2.3/§2.5
    #[test]
    fn role_override_mirrors_sanitizer_and_background_gate() {
        let s = settings(json!({"agent": {"models": {
            "extractor": {"model": {"provider": "openrouter", "id": "a/b"}, "thinkingLevel": "low"},
            "auditor": {"thinkingLevel": "high"},
            "researcher": {"model": {"provider": "p"}},
            "sideQuestion": {"model": {"provider": "p", "id": "m"}, "thinkingLevel": "huge"},
            "teacher": {"model": {"provider": "p", "id": "m"}}
        }}}));
        assert_eq!(
            s.role_override("extractor"),
            Some(RoleModelOverride {
                model: Some(("openrouter".into(), "a/b".into())),
                thinking_level: Some("low".into()),
            })
        );
        // Thinking-only override is real (each field falls back alone).
        assert_eq!(
            s.role_override("auditor"),
            Some(RoleModelOverride {
                model: None,
                thinking_level: Some("high".into()),
            })
        );
        // Model without both coordinates + no valid level -> absent.
        assert_eq!(s.role_override("researcher"), None);
        // Invalid thinking level drops, well-formed model survives.
        assert_eq!(
            s.role_override("sideQuestion"),
            Some(RoleModelOverride {
                model: Some(("p".into(), "m".into())),
                thinking_level: None,
            })
        );
        // Non-background roles have no override slot at all.
        assert_eq!(s.role_override("teacher"), None);
        assert_eq!(s.role_override("nope"), None);
        assert_eq!(settings(json!({})).role_override("extractor"), None);
    }

    // parity: learnharness/src/core/settings.ts:752-784 sanitizeCustomProvider
    #[test]
    fn custom_provider_accessor_sanitizes_like_ts() {
        let s = settings(json!({"version": 1, "customProvider": {
            "credentialBindingId": "0123456789abcdef0123456789abcdef",
            "authMode": "apiKey",
            "baseUrl": " http://127.0.0.1:11434/v1/ ",
            "models": [
                {"id": " m1 ", "image": true, "reasoning": true, "context": 128000, "maxTokens": 4096},
                {"id": "m1", "context": 64000},
                {"id": "m2", "image": false, "reasoning": "yes", "context": -1, "maxTokens": 1.5},
                {"id": "  "},
                {"noId": true},
                "bare",
                {"id": "m3", "maxTokens": 8192.0}
            ],
            "overrides": {
                "m1": {"context": 32768, "reasoning": false},
                " m2 ": {"maxTokens": 1024},
                "empty": {"context": 0},
                "junk": "x"
            },
            "manualModels": "typed-1, typed-2  typed-1"
        }}));
        let cp = s.custom_provider().expect("section present");
        assert_eq!(
            cp.credential_binding_id.as_deref(),
            Some("0123456789abcdef0123456789abcdef")
        );
        assert_eq!(cp.auth_mode.as_deref(), Some("apiKey"));
        assert_eq!(cp.base_url, "http://127.0.0.1:11434/v1");
        assert_eq!(
            cp.models,
            vec![
                // Later duplicate replaces the value (TS Map), keeps position.
                CustomModel { id: "m1".into(), image: false, reasoning: false, context: Some(64000), max_tokens: None },
                CustomModel { id: "m2".into(), image: false, reasoning: false, context: None, max_tokens: None },
                CustomModel { id: "m3".into(), image: false, reasoning: false, context: None, max_tokens: Some(8192) },
            ]
        );
        assert_eq!(
            cp.overrides.get("m1"),
            Some(&CustomModelOverride { reasoning: Some(false), context: Some(32768), max_tokens: None })
        );
        assert_eq!(
            cp.overrides.get("m2"),
            Some(&CustomModelOverride { reasoning: None, context: None, max_tokens: Some(1024) })
        );
        assert!(!cp.overrides.contains_key("empty"));
        assert!(!cp.overrides.contains_key("junk"));
        assert_eq!(cp.manual_models, ["typed-1", "typed-2"]);
    }

    #[test]
    fn custom_provider_accessor_drops_invalid_coordinates() {
        let s = settings(json!({"customProvider": {
            "credentialBindingId": "not-hex", "authMode": "oauth",
            "baseUrl": "ftp://x.test", "models": "nope", "manualModels": [1, " a ", "a", ""]
        }}));
        let cp = s.custom_provider().expect("object section reads as Some");
        assert_eq!(cp.credential_binding_id, None);
        assert_eq!(cp.auth_mode, None);
        assert_eq!(cp.base_url, "");
        assert!(cp.models.is_empty());
        assert_eq!(cp.manual_models, ["a"]);
        // Absent / non-object sections read as absent.
        assert_eq!(settings(json!({})).custom_provider(), None);
        assert_eq!(settings(json!({"customProvider": [1]})).custom_provider(), None);
        assert_eq!(settings(json!({"customProvider": "x"})).custom_provider(), None);
    }

    // parity: learnharness/src/core/settings.ts:752-784 (emission order/shape)
    #[test]
    fn custom_provider_setter_emits_sanitizer_shape_and_removes() {
        let mut s = Settings::default();
        let mut cp = CustomProviderSettings {
            credential_binding_id: Some("0123456789abcdef0123456789abcdef".into()),
            auth_mode: Some("keyless".into()),
            base_url: "http://127.0.0.1:11434/v1/".into(),
            models: vec![CustomModel {
                id: "m1".into(),
                image: true,
                reasoning: false,
                context: Some(8192),
                max_tokens: None,
            }],
            overrides: BTreeMap::from([(
                "m1".to_string(),
                CustomModelOverride { reasoning: Some(true), context: None, max_tokens: Some(2048) },
            )]),
            manual_models: vec!["typed".into()],
        };
        s.set_custom_provider(Some(&cp));
        assert_eq!(
            s.0["customProvider"],
            json!({
                "credentialBindingId": "0123456789abcdef0123456789abcdef",
                "authMode": "keyless",
                "baseUrl": "http://127.0.0.1:11434/v1",
                "models": [{"id": "m1", "image": true, "context": 8192}],
                "overrides": {"m1": {"maxTokens": 2048, "reasoning": true}},
                "manualModels": ["typed"]
            })
        );
        // Round-trip through the accessor (setter normalized the URL).
        cp.base_url = "http://127.0.0.1:11434/v1".into();
        assert_eq!(s.custom_provider(), Some(cp));
        // None removes the section entirely.
        s.set_custom_provider(None);
        assert!(s.0.get("customProvider").is_none());
        assert_eq!(s.custom_provider(), None);
    }

    // parity: learnharness/src/core/settings.ts:349-366 sanitizeDictationSettings,
    // settings.ts:607 FACTORY_SETTINGS.dictation, settings-resolution.ts:209,
    // tests/dictation-language.test.ts:37-58
    #[test]
    fn dictation_accessor_resolves_factory_and_drops_invalid() {
        // Absent section / absent record: factory values, no saved engine.
        for s in [settings(json!({})), settings(json!({"version": 1}))] {
            let d = s.dictation();
            assert_eq!(d.engine, None);
            assert_eq!(d.language, "en");
            assert_eq!(d.custom_base_url, "");
            assert_eq!(d.custom_model, "");
            assert_eq!(d.groq_model, "whisper-large-v3-turbo");
        }
        // Fully saved section round-trips (URL normalized, model trimmed).
        let s = settings(json!({"dictation": {
            "engine": "custom", "language": "zh-HK",
            "customBaseUrl": " http://localhost:8000/v1/ ",
            "customModel": " whisper ", "groqModel": "whisper-large-v3"
        }}));
        let d = s.dictation();
        assert_eq!(d.engine, Some(crate::dictation::DictationEngine::Custom));
        assert_eq!(d.language, "zh-HK", "saved locale aliases never rewrite");
        assert_eq!(d.custom_base_url, "http://localhost:8000/v1");
        assert_eq!(d.custom_model, "whisper");
        assert_eq!(d.groq_model, "whisper-large-v3");
        // Every invalid field counts as absent, independently.
        let s = settings(json!({"dictation": {
            "engine": "not-an-engine", "language": "xx",
            "customBaseUrl": "ftp://x.test", "customModel": 7,
            "groqModel": "whisper-1"
        }}));
        let d = s.dictation();
        assert_eq!(d.engine, None);
        assert_eq!(d.language, "en");
        assert_eq!(d.custom_base_url, "");
        assert_eq!(d.custom_model, "");
        assert_eq!(d.groq_model, "whisper-large-v3-turbo");
        // Non-object section resolves to factory.
        let s = settings(json!({"dictation": "parakeet"}));
        assert_eq!(s.dictation().language, "en");
        assert_eq!(s.dictation().engine, None);
        // Over-long custom fields drop (JS UTF-16 length guards).
        let s = settings(json!({"dictation": {
            "customBaseUrl": format!("http://x.test/{}", "a".repeat(2048)),
            "customModel": "m".repeat(257)
        }}));
        assert_eq!(s.dictation().custom_base_url, "");
        assert_eq!(s.dictation().custom_model, "");
    }

    // parity: learnharness/src/core/dictation.ts:23-25 selectedDictationEngine
    // via app/api/settings/route.ts:30-32 — tests/batch-stt.test.ts:52-66
    #[test]
    fn dictation_engine_selected_uses_saved_then_legacy_deepgram() {
        let none = settings(json!({"dictation": {"language": "pl"}}));
        assert_eq!(
            none.dictation_engine_selected(true),
            Some(crate::dictation::DictationEngine::Deepgram),
            "legacy Deepgram key selects dictation"
        );
        assert_eq!(none.dictation_engine_selected(false), None);
        let saved = settings(json!({"dictation": {"engine": "parakeet"}}));
        assert_eq!(
            saved.dictation_engine_selected(false),
            Some(crate::dictation::DictationEngine::Parakeet)
        );
        assert_eq!(
            saved.dictation_engine_selected(true),
            Some(crate::dictation::DictationEngine::Parakeet)
        );
    }

    // parity: learnharness/src/core/settings.ts:911-922
    #[test]
    fn compaction_threshold_clamps_like_the_sanitizer() {
        let t = |v: Value| {
            settings(json!({"compaction": {"thresholdTokens": v}})).compaction_threshold()
        };
        assert_eq!(t(json!(50000)), 50000);
        assert_eq!(t(json!(40000.9)), 40000);
        assert_eq!(t(json!(10)), 32_000);
        assert_eq!(t(json!(0)), 150_000);
        assert_eq!(t(json!(-5)), 150_000);
        assert_eq!(t(json!("90000")), 150_000);
    }
}
