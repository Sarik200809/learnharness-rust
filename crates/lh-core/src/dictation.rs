//! Dictation engines, languages, and the warm-token state machine.
//! TS: `src/core/dictation.ts` (engines, sample/Pcm limits, language catalog,
//! selection, Deepgram listen URL) and `components/dictation-engines.ts:7-26`
//! (the warm-token minter; the client transport itself is STT2).
//!
//! The language catalog is generated exactly as TS generates it: `multi`
//! first, then every Nova-3 code with its base name as the label for the
//! first code of a group and `Name (code)` for the rest, sorted by label.
//! TS sorts with `localeCompare(label, "en")`; for this closed, ASCII-only
//! label list that collation order is identical to plain code-point order
//! (verified against Node `Intl.Collator("en")` and `localeCompare("en")`
//! on the full list — see the snapshot test), so Rust `str` ordering is
//! used and pinned by that snapshot.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// TS: `DICTATION_ENGINES` (`src/core/dictation.ts:1-8`) ids, in table order.
pub const DICTATION_ENGINES: [DictationEngine; 5] = [
    DictationEngine::Deepgram,
    DictationEngine::Parakeet,
    DictationEngine::Custom,
    DictationEngine::Openai,
    DictationEngine::Groq,
];

/// One dictation engine. TS: `DictationEngineId` (`dictation.ts:8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DictationEngine {
    Deepgram,
    Parakeet,
    Custom,
    Openai,
    Groq,
}

impl DictationEngine {
    /// The wire/settings id. TS: `DICTATION_ENGINES[i].id`.
    pub fn id(self) -> &'static str {
        match self {
            Self::Deepgram => "deepgram",
            Self::Parakeet => "parakeet",
            Self::Custom => "custom",
            Self::Openai => "openai",
            Self::Groq => "groq",
        }
    }

    /// TS: `DICTATION_ENGINES[i].label`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Deepgram => "Deepgram",
            Self::Parakeet => "Parakeet (on-device)",
            Self::Custom => "Custom transcription server",
            Self::Openai => "OpenAI",
            Self::Groq => "Groq",
        }
    }

    /// The env var that keys this engine, when it rides one. TS: `keyId`.
    pub fn key_id(self) -> Option<&'static str> {
        match self {
            Self::Deepgram => Some("DEEPGRAM_API_KEY"),
            Self::Openai => Some("OPENAI_API_KEY"),
            Self::Groq => Some("GROQ_API_KEY"),
            Self::Parakeet | Self::Custom => None,
        }
    }

    /// Parse a settings id. TS: `isDictationEngineId` (`dictation.ts:9-11`).
    pub fn from_id(id: &str) -> Option<Self> {
        DICTATION_ENGINES.iter().copied().find(|e| e.id() == id)
    }
}

/// TS: `isDictationEngineId` (`src/core/dictation.ts:9-11`).
pub fn is_dictation_engine_id(value: &str) -> bool {
    DictationEngine::from_id(value).is_some()
}

/// TS: `GROQ_DICTATION_MODELS` (`src/core/dictation.ts:12`).
pub const GROQ_MODELS: [&str; 2] = ["whisper-large-v3-turbo", "whisper-large-v3"];

/// TS: `GROQ_DICTATION_MODELS` under its TS name.
pub const GROQ_DICTATION_MODELS: [&str; 2] = GROQ_MODELS;

/// TS: `isGroqDictationModel` (`src/core/dictation.ts:14-16`).
pub fn is_groq_dictation_model(value: &str) -> bool {
    GROQ_MODELS.contains(&value)
}

/// TS: `DICTATION_SAMPLE_RATE` (`src/core/dictation.ts:17`).
pub const DICTATION_SAMPLE_RATE: u32 = 16000;

/// TS: `DICTATION_MAX_PCM_BYTES` (`src/core/dictation.ts:19`): batch engines
/// buffer at most ten minutes of mono s16le audio.
pub const DICTATION_MAX_PCM_BYTES: usize = 10 * 60 * DICTATION_SAMPLE_RATE as usize * 2;

/// Preserve configured legacy Deepgram setups without picking a cloud engine
/// for a new learner. TS: `selectedDictationEngine` (`dictation.ts:23-25`):
/// the saved engine wins; otherwise Deepgram iff its key is present.
pub fn selected_dictation_engine(
    saved: Option<DictationEngine>,
    deepgram_key_present: bool,
) -> Option<DictationEngine> {
    saved.or(deepgram_key_present.then_some(DictationEngine::Deepgram))
}

// ─── language catalog ───────────────────────────────────────────────────────

/// Nova-3 monolingual language codes, including documented locale aliases,
/// grouped by base name. TS: `NOVA_3_LANGUAGES` (`dictation.ts:31-95`).
/// Source in TS: https://developers.deepgram.com/docs/models-languages-overview
const NOVA_3_LANGUAGES: &[(&str, &[&str])] = &[
    ("Afrikaans", &["af", "af-ZA"]),
    (
        "Arabic",
        &[
            "ar", "ar-AE", "ar-SA", "ar-QA", "ar-KW", "ar-SY", "ar-LB", "ar-PS", "ar-JO", "ar-EG",
            "ar-SD", "ar-TD", "ar-MA", "ar-DZ", "ar-TN", "ar-IQ", "ar-IR",
        ],
    ),
    ("Armenian", &["hy"]),
    ("Assamese", &["as", "as-IN"]),
    ("Belarusian", &["be"]),
    ("Bengali", &["bn"]),
    ("Bosnian", &["bs"]),
    ("Bulgarian", &["bg"]),
    ("Catalan", &["ca"]),
    ("Chinese (Cantonese, Traditional)", &["zh-HK"]),
    (
        "Chinese (Mandarin, Simplified)",
        &["zh", "zh-CN", "zh-Hans"],
    ),
    ("Chinese (Mandarin, Traditional)", &["zh-TW", "zh-Hant"]),
    ("Croatian", &["hr"]),
    ("Czech", &["cs", "cs-CZ"]),
    ("Danish", &["da", "da-DK"]),
    ("Dutch", &["nl"]),
    (
        "English",
        &["en", "en-US", "en-AU", "en-GB", "en-IN", "en-NZ"],
    ),
    ("Estonian", &["et"]),
    ("Finnish", &["fi"]),
    ("Flemish", &["nl-BE"]),
    ("French", &["fr", "fr-CA"]),
    ("Georgian", &["ka", "ka-GE"]),
    ("German", &["de"]),
    ("German (Switzerland)", &["de-CH"]),
    ("Greek", &["el"]),
    ("Gujarati", &["gu", "gu-IN"]),
    ("Hebrew", &["he"]),
    ("Hindi", &["hi"]),
    ("Hungarian", &["hu"]),
    ("Indonesian", &["id"]),
    ("Italian", &["it"]),
    ("Japanese", &["ja"]),
    ("Kannada", &["kn"]),
    ("Kazakh", &["kk", "kk-KZ"]),
    ("Korean", &["ko", "ko-KR"]),
    ("Latvian", &["lv"]),
    ("Lithuanian", &["lt"]),
    ("Macedonian", &["mk"]),
    ("Malay", &["ms"]),
    ("Marathi", &["mr"]),
    ("Mongolian", &["mn"]),
    ("Nepali", &["ne"]),
    ("Norwegian", &["no"]),
    ("Pashto", &["ps", "ps-AF"]),
    ("Persian", &["fa"]),
    ("Polish", &["pl"]),
    ("Portuguese", &["pt", "pt-BR", "pt-PT"]),
    ("Punjabi", &["pa", "pa-IN"]),
    ("Romanian", &["ro"]),
    ("Russian", &["ru"]),
    ("Serbian", &["sr"]),
    ("Slovak", &["sk"]),
    ("Slovenian", &["sl"]),
    ("Spanish", &["es", "es-419"]),
    ("Swedish", &["sv", "sv-SE"]),
    ("Tagalog", &["tl"]),
    ("Tamil", &["ta"]),
    ("Telugu", &["te"]),
    ("Thai", &["th", "th-TH"]),
    ("Turkish", &["tr", "tr-TR"]),
    ("Ukrainian", &["uk"]),
    ("Urdu", &["ur"]),
    ("Vietnamese", &["vi"]),
];

/// One picker entry. TS: `DICTATION_LANGUAGES` items (`dictation.ts:99-104`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictationLanguageInfo {
    pub code: String,
    pub label: String,
}

/// TS: `DICTATION_LANGUAGES` (`dictation.ts:99-104`): `multi` first, then the
/// flat Nova-3 list (first code of each group takes the bare base name,
/// later codes take `Name (code)`) sorted by label. The sort is plain
/// code-point order, proven identical to TS's `localeCompare(.., "en")`
/// for this closed ASCII list (Node check recorded in the module docs).
pub fn dictation_languages() -> &'static [DictationLanguageInfo] {
    static CATALOG: OnceLock<Vec<DictationLanguageInfo>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let mut rest: Vec<DictationLanguageInfo> = Vec::new();
        for (name, codes) in NOVA_3_LANGUAGES {
            for (i, code) in codes.iter().enumerate() {
                let label = if i == 0 {
                    (*name).to_string()
                } else {
                    format!("{name} ({code})")
                };
                rest.push(DictationLanguageInfo {
                    code: (*code).to_string(),
                    label,
                });
            }
        }
        rest.sort_by(|a, b| a.label.cmp(&b.label));
        let mut out = vec![DictationLanguageInfo {
            code: "multi".to_string(),
            label: "Multilingual".to_string(),
        }];
        out.extend(rest);
        out
    })
}

/// TS: `isDictationLanguage` (`dictation.ts:128-130`).
pub fn is_dictation_language(code: &str) -> bool {
    dictation_languages().iter().any(|l| l.code == code)
}

/// The catalog label for one code, when the code is in the catalog.
pub fn dictation_language_label(code: &str) -> Option<&'static str> {
    dictation_languages()
        .iter()
        .find(|l| l.code == code)
        .map(|l| l.label.as_str())
}

/// The base-ISO hint of a saved code (TS `batchDictationLanguageHint`,
/// `dictation.ts:115-119`): `multi` has no hint; every other saved code
/// (a catalog code) hints at its part before the first `-`. Returns
/// `None` for `multi` and for codes outside the catalog (the TS type
/// restricts callers to catalog codes).
fn batch_hint_code(code: &str) -> Option<&str> {
    if code == "multi" || !is_dictation_language(code) {
        return None;
    }
    Some(code.split('-').next().unwrap_or(code))
}

/// Batch HTTP engines send a single ISO 639-1 hint, or omit the hint for
/// automatic detection (`multi` → `None`). Returns `(hint, label)` where
/// the label is the batch picker's label for that hint: TS relabels only
/// `zh` to `"Chinese"` (`dictation.ts:121-126` — the filter keeps codes
/// equal to their own hint, then maps `zh`); every other hint keeps its
/// catalog base label (e.g. `zh-HK`/`zh-TW` → `("zh", "Chinese")`,
/// `en-GB` → `("en", "English")`, `de-CH` → `("de", "German")`).
/// TS: `batchDictationLanguageHint` + `BATCH_DICTATION_LANGUAGES`
/// (`dictation.ts:115-126`).
pub fn batch_dictation_language_hint(code: &str) -> Option<(String, String)> {
    let hint = batch_hint_code(code)?;
    let label = if hint == "zh" {
        "Chinese".to_string()
    } else {
        dictation_language_label(hint)?.to_string()
    };
    Some((hint.to_string(), label))
}

/// TS: `BATCH_DICTATION_LANGUAGES` (`dictation.ts:121-126`): automatic
/// detection first, then only the codes that are their own batch hint
/// (bare ISO codes), with `zh` relabeled `"Chinese"`, sorted by label
/// (code-point order — proven equal to the TS `localeCompare(.., "en")`
/// order for this list, as for the main catalog).
pub fn batch_dictation_languages() -> &'static [DictationLanguageInfo] {
    static CATALOG: OnceLock<Vec<DictationLanguageInfo>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let mut rest: Vec<DictationLanguageInfo> = dictation_languages()
            .iter()
            .filter(|l| l.code != "multi" && batch_hint_code(&l.code) == Some(l.code.as_str()))
            .map(|l| {
                let label = if l.code == "zh" {
                    "Chinese".to_string()
                } else {
                    l.label.clone()
                };
                DictationLanguageInfo {
                    code: l.code.clone(),
                    label,
                }
            })
            .collect();
        rest.sort_by(|a, b| a.label.cmp(&b.label));
        let mut out = vec![DictationLanguageInfo {
            code: "multi".to_string(),
            label: "Automatic (detect language)".to_string(),
        }];
        out.extend(rest);
        out
    })
}

/// JS `encodeURIComponent`: every byte except `A-Z a-z 0-9 - _ . ! ~ * ' ( )`
/// becomes uppercase `%XX` of its UTF-8 bytes.
fn encode_uri_component(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for &b in value.as_bytes() {
        let unescaped = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if unescaped {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

/// Only the language varies; the tuned streaming parameters are fixed.
/// TS: `deepgramListenUrl` (`dictation.ts:133-138`).
pub fn deepgram_listen_url(language: &str) -> String {
    format!(
        "wss://api.deepgram.com/v1/listen?model=nova-3&encoding=linear16&sample_rate=16000&channels=1&smart_format=true&punctuate=true&endpointing=300&language={}",
        encode_uri_component(language)
    )
}

/// Validate the unsanitized routing choice (TS `dictationRoutingValid`,
/// `src/store/settings.ts:88-95`): a genuinely absent engine is eligible
/// for the legacy Deepgram default; a malformed explicit choice must
/// never silently convert to that default. Takes the parsed raw record.
pub fn dictation_routing_valid(raw: &Value) -> bool {
    let Some(record) = raw.as_object() else {
        return false;
    };
    let Some(dictation) = record.get("dictation") else {
        return true;
    };
    let Some(dictation) = dictation.as_object() else {
        return false;
    };
    match dictation.get("engine") {
        None => true,
        Some(engine) => engine
            .as_str()
            .is_some_and(|id| DictationEngine::from_id(id).is_some()),
    }
}

// ─── warm-token minter (pure core) ──────────────────────────────────────────

/// TS: `WARM_TOKEN_TTL_MS` (`components/dictation-engines.ts:7`).
pub const WARM_TOKEN_TTL_MS: i64 = 3 * 60_000;

/// The warm-token cache state machine, without the promise. TS:
/// `createWarmMinter` (`components/dictation-engines.ts:10-26`): one mint
/// is shared while in flight (single-flight), a failed mint clears the
/// cache so the next call re-mints, a token is served only within the
/// TTL window (`now - minted_at > ttl` re-mints — the exact boundary is
/// still fresh), and `refresh` drops the entry and warms again in the
/// background, swallowing a refresh failure (the caller drives the async
/// mint and simply ignores its error via [`WarmMinter::on_mint_err`]).
///
/// The clock is injected: every method takes `now_ms`. `on_mint_ok`'s
/// `now_ms` is the mint's start time, matching TS, which stamps the
/// entry when the mint begins (`warm = { p, at: now() }`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarmMinter {
    /// `(token, expires_at_ms)` once a mint has landed.
    pub token: Option<(String, i64)>,
    /// A mint is currently in flight (single-flight gate).
    pub in_flight: bool,
    /// Freshness window in milliseconds.
    pub ttl_ms: i64,
}

impl WarmMinter {
    pub fn new() -> Self {
        Self {
            token: None,
            in_flight: false,
            ttl_ms: WARM_TOKEN_TTL_MS,
        }
    }

    /// A minter with a custom TTL (TS's third `createWarmMinter` argument).
    pub fn with_ttl(ttl_ms: i64) -> Self {
        Self {
            ttl_ms,
            ..Self::new()
        }
    }

    /// Whether the next caller must mint (TS's `!warm || now() - warm.at
    /// > ttlMs` guard): nothing cached, or the cached token is past its
    /// window. An in-flight mint covers the caller (the shared promise),
    /// so this is `false` while one runs.
    pub fn needs_mint(&self, now_ms: i64) -> bool {
        if self.in_flight {
            return false;
        }
        match &self.token {
            None => true,
            Some((_, expires_at_ms)) => now_ms > *expires_at_ms,
        }
    }

    /// The cached token when it is still fresh at `now_ms`.
    pub fn cached_token(&self, now_ms: i64) -> Option<&str> {
        match &self.token {
            Some((token, expires_at_ms)) if now_ms <= *expires_at_ms => Some(token),
            _ => None,
        }
    }

    /// Claim the single mint slot: `true` for the first caller while no
    /// mint is in flight (that caller drives the async mint and reports
    /// back via `on_mint_ok`/`on_mint_err`), `false` while one runs.
    pub fn take_single_flight(&mut self) -> bool {
        if self.in_flight {
            false
        } else {
            self.in_flight = true;
            true
        }
    }

    /// A mint landed: cache the token with expiry `now_ms + ttl` and
    /// release the single-flight gate.
    pub fn on_mint_ok(&mut self, token: String, now_ms: i64) {
        self.token = Some((token, now_ms + self.ttl_ms));
        self.in_flight = false;
    }

    /// A mint failed: clear the cache and the gate (TS clears `warm` in
    /// the mint's catch so the next call re-mints honestly). A background
    /// refresh caller swallows the error itself; the state is the same.
    pub fn on_mint_err(&mut self) {
        self.token = None;
        self.in_flight = false;
    }

    /// Drop the cached entry (and any in-flight marker) so the next mint
    /// starts fresh. TS: `refresh` (`dictation-engines.ts:23`) — the
    /// caller then mints in the background and ignores failure.
    pub fn refresh(&mut self) {
        self.token = None;
        self.in_flight = false;
    }
}

impl Default for WarmMinter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Snapshot pin: the exact DICTATION_LANGUAGES code order TS produces
    // (`dictation.ts:99-104`). Generated from the oracle with Node
    // (`localeCompare(.., "en")` and `Intl.Collator("en")` agree with each
    // other and with plain code-point order on this closed list — verified
    // 2026-12-09; see module docs).
    const EXPECTED_CATALOG_ORDER: [&str; 105] = [
        "multi", "af", "af-ZA", "ar", "ar-AE", "ar-DZ", "ar-EG", "ar-IQ", "ar-IR", "ar-JO",
        "ar-KW", "ar-LB", "ar-MA", "ar-PS", "ar-QA", "ar-SA", "ar-SD", "ar-SY", "ar-TD", "ar-TN",
        "hy", "as", "as-IN", "be", "bn", "bs", "bg", "ca", "zh-HK", "zh", "zh-CN", "zh-Hans",
        "zh-TW", "zh-Hant", "hr", "cs", "cs-CZ", "da", "da-DK", "nl", "en", "en-AU", "en-GB",
        "en-IN", "en-NZ", "en-US", "et", "fi", "nl-BE", "fr", "fr-CA", "ka", "ka-GE", "de",
        "de-CH", "el", "gu", "gu-IN", "he", "hi", "hu", "id", "it", "ja", "kn", "kk", "kk-KZ",
        "ko", "ko-KR", "lv", "lt", "mk", "ms", "mr", "mn", "ne", "no", "ps", "ps-AF", "fa", "pl",
        "pt", "pt-BR", "pt-PT", "pa", "pa-IN", "ro", "ru", "sr", "sk", "sl", "es", "es-419", "sv",
        "sv-SE", "tl", "ta", "te", "th", "th-TH", "tr", "tr-TR", "uk", "ur", "vi",
    ];

    // parity: learnharness/src/core/dictation.ts:99-104, tests/dictation-language.test.ts:12-24
    #[test]
    fn catalog_order_snapshot_matches_ts_collation() {
        let catalog = dictation_languages();
        assert_eq!(catalog.len(), 105);
        assert_eq!(catalog[0].code, "multi");
        assert_eq!(catalog[0].label, "Multilingual");
        let codes: Vec<&str> = catalog.iter().map(|l| l.code.as_str()).collect();
        assert_eq!(codes, EXPECTED_CATALOG_ORDER.to_vec());
        // Unique codes; labels after `multi` are in sorted order.
        let mut seen = std::collections::HashSet::new();
        assert!(codes.iter().all(|c| seen.insert(*c)));
        let labels: Vec<&str> = catalog[1..].iter().map(|l| l.label.as_str()).collect();
        let mut sorted = labels.clone();
        sorted.sort();
        assert_eq!(labels, sorted);
        // Label rule: first code of a group takes the bare name, later
        // codes take `Name (code)`.
        let label = |code: &str| dictation_language_label(code).expect(code).to_string();
        assert_eq!(label("af"), "Afrikaans");
        assert_eq!(label("af-ZA"), "Afrikaans (af-ZA)");
        assert_eq!(label("ar"), "Arabic");
        assert_eq!(label("ar-EG"), "Arabic (ar-EG)");
        assert_eq!(label("zh-HK"), "Chinese (Cantonese, Traditional)");
        assert_eq!(label("zh"), "Chinese (Mandarin, Simplified)");
        assert_eq!(label("zh-CN"), "Chinese (Mandarin, Simplified) (zh-CN)");
        assert_eq!(
            label("zh-Hant"),
            "Chinese (Mandarin, Traditional) (zh-Hant)"
        );
        assert_eq!(label("en-US"), "English (en-US)");
        assert_eq!(label("de-CH"), "German (Switzerland)");
        assert_eq!(label("nl-BE"), "Flemish");
        assert_eq!(label("pt-PT"), "Portuguese (pt-PT)");
    }

    // parity: tests/dictation-language.test.ts:15-21
    #[test]
    fn language_membership_matches_ts() {
        for code in [
            "en", "fr", "ru", "sv", "pl", "en-GB", "pt-BR", "zh-Hant", "ar-EG", "multi",
        ] {
            assert!(is_dictation_language(code), "{code}");
        }
        for code in [
            "xh",
            "zu",
            "en-CA",
            "auto",
            "xx",
            "pl&model=other",
            "",
            "EN",
        ] {
            assert!(!is_dictation_language(code), "{code}");
        }
    }

    // parity: learnharness/src/core/dictation.ts:115-126, tests/dictation-language.test.ts:62-73
    #[test]
    fn batch_hint_maps_locales_and_relabels_only_zh() {
        assert_eq!(batch_dictation_language_hint("multi"), None);
        let hint = |code: &str| batch_dictation_language_hint(code).expect(code);
        assert_eq!(hint("en"), ("en".into(), "English".into()));
        assert_eq!(hint("en-GB"), ("en".into(), "English".into()));
        assert_eq!(hint("pt-BR"), ("pt".into(), "Portuguese".into()));
        assert_eq!(hint("de-CH"), ("de".into(), "German".into()));
        assert_eq!(hint("nl-BE"), ("nl".into(), "Dutch".into()));
        // The only relabel: zh (incl. every zh-* alias) reads "Chinese".
        assert_eq!(hint("zh"), ("zh".into(), "Chinese".into()));
        assert_eq!(hint("zh-HK"), ("zh".into(), "Chinese".into()));
        assert_eq!(hint("zh-TW"), ("zh".into(), "Chinese".into()));
        assert_eq!(hint("zh-Hans"), ("zh".into(), "Chinese".into()));
        // Every catalog code maps to a displayed batch hint.
        let batch = batch_dictation_languages();
        for info in dictation_languages().iter().filter(|l| l.code != "multi") {
            let (h, label) = hint(&info.code);
            assert_eq!(h, info.code.split('-').next().unwrap());
            let shown = batch.iter().find(|b| b.code == h).expect("hint shown");
            assert_eq!(shown.label, label);
        }
        // Outside the catalog there is no hint.
        assert_eq!(batch_dictation_language_hint("xx"), None);
        assert_eq!(batch_dictation_language_hint("en-CA"), None);
    }

    // parity: tests/dictation-language.test.ts:62-67
    #[test]
    fn batch_catalog_shape_matches_ts() {
        let batch = batch_dictation_languages();
        assert_eq!(batch.len(), 60);
        assert_eq!(batch[0].code, "multi");
        assert_eq!(batch[0].label, "Automatic (detect language)");
        let hints = &batch[1..];
        assert!(
            hints
                .iter()
                .all(|l| l.code.len() == 2 && l.code.bytes().all(|b| b.is_ascii_lowercase()))
        );
        assert_eq!(
            hints.iter().find(|l| l.code == "zh").unwrap().label,
            "Chinese"
        );
        let labels: Vec<&str> = hints.iter().map(|l| l.label.as_str()).collect();
        let mut sorted = labels.clone();
        sorted.sort();
        assert_eq!(labels, sorted);
    }

    // parity: learnharness/src/core/dictation.ts:23-25
    #[test]
    fn selection_matrix_saved_wins_then_legacy_deepgram() {
        for engine in DICTATION_ENGINES {
            assert_eq!(selected_dictation_engine(Some(engine), false), Some(engine));
            assert_eq!(selected_dictation_engine(Some(engine), true), Some(engine));
        }
        assert_eq!(
            selected_dictation_engine(None, true),
            Some(DictationEngine::Deepgram)
        );
        assert_eq!(selected_dictation_engine(None, false), None);
    }

    // parity: learnharness/src/core/dictation.ts:1-19,133-138, tests/dictation-language.test.ts:26-35
    #[test]
    fn engines_limits_and_listen_url_match_ts() {
        assert_eq!(DICTATION_SAMPLE_RATE, 16000);
        assert_eq!(DICTATION_MAX_PCM_BYTES, 19_200_000);
        assert_eq!(GROQ_MODELS, ["whisper-large-v3-turbo", "whisper-large-v3"]);
        assert!(is_groq_dictation_model("whisper-large-v3"));
        assert!(!is_groq_dictation_model("whisper-1"));
        assert_eq!(DictationEngine::Deepgram.key_id(), Some("DEEPGRAM_API_KEY"));
        assert_eq!(DictationEngine::Openai.key_id(), Some("OPENAI_API_KEY"));
        assert_eq!(DictationEngine::Groq.key_id(), Some("GROQ_API_KEY"));
        assert_eq!(DictationEngine::Parakeet.key_id(), None);
        assert_eq!(DictationEngine::Custom.key_id(), None);
        for engine in DICTATION_ENGINES {
            assert_eq!(DictationEngine::from_id(engine.id()), Some(engine));
            assert!(is_dictation_engine_id(engine.id()));
        }
        assert_eq!(DictationEngine::from_id("bogus"), None);
        assert_eq!(
            serde_json::to_string(&DictationEngine::Openai).unwrap(),
            "\"openai\""
        );
        assert_eq!(
            serde_json::from_str::<DictationEngine>("\"groq\"").unwrap(),
            DictationEngine::Groq
        );
        for code in ["multi", "en", "en-GB", "zh-HK", "es-419"] {
            assert_eq!(
                deepgram_listen_url(code),
                format!(
                    "wss://api.deepgram.com/v1/listen?model=nova-3&encoding=linear16&sample_rate=16000&channels=1&smart_format=true&punctuate=true&endpointing=300&language={code}"
                )
            );
        }
        // encodeURIComponent escapes query-breaking input.
        assert!(deepgram_listen_url("pl&model=other").ends_with("language=pl%26model%3Dother"));
        assert!(deepgram_listen_url("a b").ends_with("language=a%20b"));
    }

    // parity: components/dictation-engines.ts:10-26, tests/dictation-warm.test.ts
    #[test]
    fn warm_minter_shares_one_flight_and_caches() {
        let mut m = WarmMinter::with_ttl(60_000);
        assert!(m.needs_mint(1000));
        assert!(m.take_single_flight(), "first caller mints");
        assert!(
            !m.take_single_flight(),
            "concurrent caller shares the flight"
        );
        assert!(!m.needs_mint(1000), "in-flight mint covers callers");
        m.on_mint_ok("t1".into(), 1000);
        assert_eq!(m.cached_token(1000), Some("t1"));
        assert!(!m.needs_mint(1000), "repeat mint served from cache");
        assert_eq!(m.token, Some(("t1".into(), 61_000)));
    }

    // parity: tests/dictation-warm.test.ts (failed mint resets the cache)
    #[test]
    fn warm_minter_failure_clears_and_remints() {
        let mut m = WarmMinter::with_ttl(60_000);
        assert!(m.take_single_flight());
        m.on_mint_err();
        assert_eq!(m.cached_token(1000), None);
        assert!(m.needs_mint(1000), "next call re-mints after failure");
        assert!(m.take_single_flight());
        m.on_mint_ok("t2".into(), 1000);
        assert_eq!(m.cached_token(1000), Some("t2"));
    }

    // parity: tests/dictation-warm.test.ts (TTL expiry; TS uses `> ttl`)
    #[test]
    fn warm_minter_ttl_boundary_is_strictly_greater() {
        let mut m = WarmMinter::with_ttl(1000);
        assert!(m.take_single_flight());
        m.on_mint_ok("t1".into(), 0);
        assert!(!m.needs_mint(1000), "exactly at the TTL is still fresh");
        assert_eq!(m.cached_token(1000), Some("t1"));
        assert!(m.needs_mint(1001), "past the TTL re-mints");
        assert_eq!(m.cached_token(1001), None);
        assert!(m.take_single_flight());
        m.on_mint_ok("t2".into(), 1500);
        assert_eq!(m.cached_token(1600), Some("t2"));
        assert!(!m.needs_mint(1600));
    }

    // parity: tests/dictation-warm.test.ts (refresh re-mints; failure swallowed)
    #[test]
    fn warm_minter_refresh_drops_and_swallows() {
        let mut m = WarmMinter::with_ttl(60_000);
        assert!(m.take_single_flight());
        m.on_mint_ok("t1".into(), 1000);
        m.refresh();
        assert_eq!(m.cached_token(1000), None);
        assert!(m.needs_mint(1000), "refresh forces the next mint");
        assert!(m.take_single_flight());
        m.on_mint_ok("t2".into(), 1000);
        assert_eq!(m.cached_token(1000), Some("t2"));
        // A failed background refresh leaves no token and no stuck gate;
        // the (swallowing) caller simply proceeds keyless.
        m.refresh();
        assert!(m.take_single_flight());
        m.on_mint_err();
        assert_eq!(m.token, None);
        assert!(!m.in_flight);
        assert!(m.needs_mint(2000));
    }

    // parity: src/store/settings.ts:88-95 dictationRoutingValid (via the
    // settings route, tests/batch-stt.test.ts:68-80)
    #[test]
    fn routing_validity_matches_ts_snapshot_law() {
        let valid = |v: Value| dictation_routing_valid(&v);
        assert!(!valid(Value::Null));
        assert!(!valid(serde_json::json!([])));
        assert!(!valid(serde_json::json!("x")));
        assert!(valid(serde_json::json!({"version": 1})));
        assert!(valid(serde_json::json!({"dictation": {}})));
        assert!(valid(
            serde_json::json!({"dictation": {"engine": "parakeet"}})
        ));
        assert!(!valid(serde_json::json!({"dictation": null})));
        assert!(!valid(serde_json::json!({"dictation": []})));
        assert!(!valid(serde_json::json!({"dictation": "parakeet"})));
        assert!(!valid(serde_json::json!({"dictation": {"engine": null}})));
        assert!(!valid(
            serde_json::json!({"dictation": {"engine": "not-an-engine"}})
        ));
        assert!(!valid(serde_json::json!({"dictation": {"engine": 7}})));
    }
}
