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

// ─── Deepgram finals assembly (pure) ────────────────────────────────────────

/// Accumulates finalized Deepgram transcripts for one recording. TS:
/// `finals` in `deepgramSession` (`components/dictation-engines.ts:76,121-122`):
/// a message contributes iff `type === "Results" && is_final` and its
/// `channel.alternatives[0].transcript` is a non-empty string; non-final,
/// empty, and malformed messages are ignored. The settled text is the
/// finals joined with single spaces (`finals.join(" ")`, :92).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FinalsAssembler {
    /// Finalized transcript fragments, in arrival order.
    pub finals: Vec<String>,
}

impl FinalsAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold one wire message into the assembler. Returns whether the
    /// message contributed a final.
    pub fn push(&mut self, msg: &Value) -> bool {
        if msg.get("type").and_then(Value::as_str) != Some("Results") {
            return false;
        }
        if msg.get("is_final") != Some(&Value::Bool(true)) {
            return false;
        }
        let Some(text) = msg
            .pointer("/channel/alternatives/0/transcript")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
        else {
            return false;
        };
        self.finals.push(text.to_string());
        true
    }

    /// The settled transcript: finals joined with single spaces.
    pub fn text(&self) -> String {
        self.finals.join(" ")
    }

    pub fn is_empty(&self) -> bool {
        self.finals.is_empty()
    }
}

/// A terminal streaming failure that still carries finalized speech. TS:
/// `DictationTransportError` (`components/dictation-engines.ts:57-61`): the
/// recorder appends `transcript` to the original destination *before*
/// surfacing `message` as the failure. Unlike cancel, transport failure
/// must deliver these words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictationTransportError {
    /// Finalized words received before the failure (may be empty).
    pub transcript: String,
    /// The underlying failure message (the TS `Error.message`).
    pub message: String,
}

impl DictationTransportError {
    pub fn new(transcript: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            transcript: transcript.into(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for DictationTransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DictationTransportError {}

// ─── recorder pure machine ──────────────────────────────────────────────────
//
// TS: `useDictation` (`components/dictation.tsx:130-330`). The GPUI executor
// (STT3) owns the mic, audio graph, session transport and React-style
// effects; this machine owns only the transition law those effects hang off:
// phases, the generation guard (every pending await checks
// `gen === genRef.current`; `cleanup` bumps the generation once, retiring
// the run), single global ownership (`recordingOwner`), the fixed
// destination captured at start, `finishFor(dest)` no-ops for other
// destinations, cancel discards, and the post-cleanup Deepgram token warm.

/// TS: `DictationPhase` (`components/dictation.tsx:109`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecorderPhase {
    Idle,
    Connecting,
    Recording,
    Stopping,
}

/// The task's short alias for [`RecorderPhase`].
pub type Phase = RecorderPhase;

/// TS: `DICTATION_ACTIVE_ELSEWHERE` (`components/dictation.tsx:24`): the
/// error shown when another hook instance owns the one recording.
pub const DICTATION_ACTIVE_ELSEWHERE: &str = "Dictation is active elsewhere";

/// TS: `METER_FLOOR_DB` / `METER_CEILING_DB` (`components/dictation.tsx:19-20`).
pub const METER_FLOOR_DB: f64 = -50.0;
/// See [`METER_FLOOR_DB`].
pub const METER_CEILING_DB: f64 = -10.0;

/// TS: `rmsToMeter` (`components/dictation.tsx:66-70`): `rms <= 0` reads 0;
/// otherwise 20·log10(rms) mapped linearly from [-50 dB, -10 dB] to [0, 1]
/// and clamped.
pub fn rms_to_meter(rms: f64) -> f64 {
    if rms <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * rms.log10();
    ((db - METER_FLOOR_DB) / (METER_CEILING_DB - METER_FLOOR_DB)).clamp(0.0, 1.0)
}

/// One instruction for the executor (the GPUI hook), produced by a machine
/// transition. The machine never performs IO.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecorderEffect {
    /// Open the engine session for the run (TS `startDictationSession`):
    /// the executor mints the warm Deepgram token concurrently with mic
    /// setup but opens the socket only once capture is live.
    OpenSession { engine: DictationEngine },
    /// Append the settled transcript to its fixed destination. TS:
    /// `cleanup` `(destinationRef.current?.append ?? appendRef.current)(text)`
    /// — the destination captured at start, never a later claim.
    AppendText { dest: String, text: String },
    /// Stop capture, flush the worklet tail, and call `session.finish()`.
    /// TS: `stop` -> worklet flush -> `session.finish()`.
    StopSession,
    /// Abort the session transport without delivering text. TS:
    /// `session.cancel()` inside `cleanup` on the cancel path.
    CancelSession,
    /// Warm the next Deepgram token in the background. TS: `warmDeepgram()`
    /// after a cleanup whose run owned the recording on the Deepgram engine.
    WarmToken,
    /// Discard any settled text: the cancel/unmount path resolves `""` and
    /// appends nothing, ever.
    Discard,
}

/// Returned by [`RecorderMachine::start`] when another instance owns the
/// single recording (TS `setError(DICTATION_ACTIVE_ELSEWHERE)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveElsewhere;

impl std::fmt::Display for ActiveElsewhere {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(DICTATION_ACTIVE_ELSEWHERE)
    }
}

impl std::error::Error for ActiveElsewhere {}

/// The outcome of a `finishFor` call: whether the caller must wait for the
/// run to settle, and the effects to run now (if any).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FinishFor {
    /// Run these executor effects now (usually `StopSession`).
    pub effects: Vec<RecorderEffect>,
    /// The caller waits for settlement (TS pushes a waiter and, from
    /// recording/connecting, stops). `false` resolves immediately.
    pub waits: bool,
    /// The finish named a different destination: TS resolves at once and
    /// never waits for or stops the current run.
    pub wrong_destination: bool,
    /// The generation was stale: the call is a no-op (TS's gen guard).
    pub stale_generation: bool,
}

/// The pure recorder state machine. Mirrors `useDictation`'s transition
/// law; every async completion is presented with the generation captured
/// when the run started, and a mismatch is ignored entirely.
#[derive(Debug, Clone, PartialEq)]
pub struct RecorderMachine {
    /// TS `genRef`: bumped at each `start` and each `cleanup`.
    pub generation: u64,
    pub phase: RecorderPhase,
    /// Whether this machine holds the global recording slot (TS
    /// `recordingOwner === owner`).
    pub owner: bool,
    /// Whether the global slot is held by *another* instance. The executor
    /// owns the registry (TS module-level `recordingOwner`); it mirrors
    /// that fact here before calling [`Self::start`].
    pub owner_taken_by_other: bool,
    /// The fixed destination id captured at start (TS `destinationRef` /
    /// `destinationId`). Retained after settlement, as in TS.
    pub destination: Option<String>,
    /// The engine captured at start, for the post-cleanup warm decision.
    pub engine: Option<DictationEngine>,
    /// TS `disabled` prop: `start` is a no-op while disabled.
    pub disabled: bool,
    /// The last failure message (TS `error` state).
    pub error: Option<String>,
}

impl Default for RecorderMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl RecorderMachine {
    pub fn new() -> Self {
        Self {
            generation: 0,
            phase: RecorderPhase::Idle,
            owner: false,
            owner_taken_by_other: false,
            destination: None,
            engine: None,
            disabled: false,
            error: None,
        }
    }

    pub fn is_active(&self) -> bool {
        self.phase != RecorderPhase::Idle
    }

    fn stale(&self, gen: u64) -> bool {
        gen != self.generation
    }

    /// TS `start` (`dictation.tsx:246-254`): no-op unless idle (and not
    /// disabled); refuses with [`ActiveElsewhere`] when another instance
    /// owns the recording; otherwise takes ownership, captures the
    /// destination, enters `connecting` with the next generation, and asks
    /// the executor to open the session. Returns the run's generation.
    pub fn start(
        &mut self,
        destination: &str,
        engine: DictationEngine,
    ) -> Result<(u64, Vec<RecorderEffect>), ActiveElsewhere> {
        if self.disabled || self.phase != RecorderPhase::Idle {
            return Ok((self.generation, Vec::new()));
        }
        if self.owner_taken_by_other && !self.owner {
            self.error = Some(DICTATION_ACTIVE_ELSEWHERE.to_string());
            return Err(ActiveElsewhere);
        }
        self.destination = Some(destination.to_string());
        self.engine = Some(engine);
        self.owner = true;
        self.owner_taken_by_other = false;
        self.error = None;
        self.phase = RecorderPhase::Connecting;
        self.generation += 1;
        Ok((
            self.generation,
            vec![RecorderEffect::OpenSession { engine }],
        ))
    }

    /// TS session `ready` event (`dictation.tsx:262`): connecting ->
    /// recording, only for the live generation.
    pub fn on_ready(&mut self, gen: u64) -> Vec<RecorderEffect> {
        if self.stale(gen) || self.phase != RecorderPhase::Connecting {
            return Vec::new();
        }
        self.phase = RecorderPhase::Recording;
        Vec::new()
    }

    /// TS session `limit` event (`dictation.tsx:263`): the ten-minute PCM
    /// cap stops the current run.
    pub fn on_limit(&mut self, gen: u64) -> Vec<RecorderEffect> {
        if self.stale(gen) {
            return Vec::new();
        }
        self.stop(gen)
    }

    /// TS `stop` (`dictation.tsx:221-244`): only from connecting/recording;
    /// enters `stopping` and asks the executor to drain the worklet tail
    /// and finish the session. The generation is *not* bumped — the flush
    /// completion checks the same generation.
    pub fn stop(&mut self, gen: u64) -> Vec<RecorderEffect> {
        if self.stale(gen)
            || !matches!(
                self.phase,
                RecorderPhase::Connecting | RecorderPhase::Recording
            )
        {
            return Vec::new();
        }
        self.phase = RecorderPhase::Stopping;
        vec![RecorderEffect::StopSession]
    }

    /// TS `toggleFor` (`dictation.tsx:322-325`): idle starts, connecting /
    /// recording stops, stopping does nothing.
    pub fn toggle(
        &mut self,
        destination: &str,
        engine: DictationEngine,
    ) -> Result<Vec<RecorderEffect>, ActiveElsewhere> {
        match self.phase {
            RecorderPhase::Idle => self.start(destination, engine).map(|(_, fx)| fx),
            RecorderPhase::Connecting | RecorderPhase::Recording => Ok(self.stop(self.generation)),
            RecorderPhase::Stopping => Ok(Vec::new()),
        }
    }

    /// TS `cleanup` settlement (the session-result arm,
    /// `dictation.tsx:267-271`): bump the generation (retiring the run),
    /// append any finalized text to the fixed destination, release
    /// ownership, return to idle, and warm the next Deepgram token when
    /// this run owned the recording on the Deepgram engine. A stale
    /// generation is ignored completely (no append, no state change).
    fn settle(&mut self, gen: u64, text: &str, failure: Option<String>) -> Vec<RecorderEffect> {
        if self.stale(gen) {
            return Vec::new();
        }
        self.generation += 1;
        let was_owner = self.owner;
        let mut effects = Vec::new();
        if !text.is_empty() {
            if let Some(dest) = &self.destination {
                effects.push(RecorderEffect::AppendText {
                    dest: dest.clone(),
                    text: text.to_string(),
                });
            }
        }
        if let Some(message) = failure {
            self.error = Some(message);
        }
        if self.owner {
            self.owner = false;
        }
        self.phase = RecorderPhase::Idle;
        if was_owner && self.engine == Some(DictationEngine::Deepgram) {
            effects.push(RecorderEffect::WarmToken);
        }
        effects
    }

    /// The session resolved with `text` (TS `cleanup(text)`, no failure).
    pub fn on_session_result(&mut self, gen: u64, text: &str) -> Vec<RecorderEffect> {
        self.settle(gen, text, None)
    }

    /// The session rejected: TS appends the transport error's transcript
    /// (or `""` for a plain failure) and surfaces the message
    /// (`dictation.tsx:270`).
    pub fn on_session_error(
        &mut self,
        gen: u64,
        transcript: &str,
        message: &str,
    ) -> Vec<RecorderEffect> {
        self.settle(gen, transcript, Some(message.to_string()))
    }

    /// TS `cancel` (`dictation.tsx:306`): from any active phase, cleanup
    /// with no text — the session is cancelled, settled text is discarded,
    /// ownership is released, and the generation is bumped so late
    /// completions are stale. Cancelling while idle is a no-op.
    pub fn cancel(&mut self, gen: u64) -> Vec<RecorderEffect> {
        if self.stale(gen) || self.phase == RecorderPhase::Idle {
            return Vec::new();
        }
        self.generation += 1;
        self.owner = false;
        self.phase = RecorderPhase::Idle;
        vec![RecorderEffect::CancelSession, RecorderEffect::Discard]
    }

    /// TS `finishFor` (`dictation.tsx:315`): a finish naming any other
    /// destination resolves immediately without waiting for or stopping
    /// this run. For the run's own destination: from idle there is nothing
    /// to wait for; from connecting/recording it stops (and waits); from
    /// stopping it just waits.
    pub fn finish_for(&mut self, gen: u64, destination: &str) -> FinishFor {
        if self.stale(gen) {
            return FinishFor {
                stale_generation: true,
                ..FinishFor::default()
            };
        }
        if self.destination.as_deref() != Some(destination) {
            return FinishFor {
                wrong_destination: true,
                ..FinishFor::default()
            };
        }
        match self.phase {
            RecorderPhase::Idle => FinishFor::default(),
            RecorderPhase::Connecting | RecorderPhase::Recording => FinishFor {
                effects: self.stop(gen),
                waits: true,
                ..FinishFor::default()
            },
            RecorderPhase::Stopping => FinishFor {
                waits: true,
                ..FinishFor::default()
            },
        }
    }

    /// TS `finish` (`dictation.tsx:316`): `finishFor("main")`.
    pub fn finish(&mut self, gen: u64) -> FinishFor {
        self.finish_for(gen, "main")
    }

    /// TS `clearError` (the failure chip's click, `dictation.tsx:329`).
    pub fn clear_error(&mut self) {
        self.error = None;
    }
}

/// The global Mod+D toggle (TS `toggleGlobalDictation`,
/// `dictation.tsx:29-34`): the primary controller's toggle. Plugin-shortcut
/// precedence (`dispatchFocusedPluginShortcut`) is the executor's concern;
/// for the primary machine this is exactly [`RecorderMachine::toggle`].
pub fn mod_d_toggle(
    machine: &mut RecorderMachine,
    destination: &str,
    engine: DictationEngine,
) -> Result<Vec<RecorderEffect>, ActiveElsewhere> {
    machine.toggle(destination, engine)
}

/// TS `joinDictation` (`components/dictation.tsx:86-88`): with a non-empty
/// current text, trim its trailing whitespace (JS `\s`), add one space and
/// the final; an empty current yields the final untouched (a
/// whitespace-only current therefore yields a leading space — TS-exact).
pub fn join_dictation(current: &str, final_text: &str) -> String {
    if current.is_empty() {
        return final_text.to_string();
    }
    let trimmed = current.trim_end_matches(is_js_whitespace);
    format!("{trimmed} {final_text}")
}

/// JS `\s` whitespace (the `String.prototype.trim` set minus the interior).
fn is_js_whitespace(c: char) -> bool {
    matches!(c, '\t'..='\r' | ' ' | '\u{00a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

// ─── PCM accumulator (pure) ─────────────────────────────────────────────────

/// Buffers batch-engine PCM (s16le mono) up to the ten-minute cap. TS:
/// the worklet's Float32 -> Int16 conversion (`public/worklets/pcm-capture.js:53-55`)
/// feeding the batch session's capped buffer
/// (`components/dictation-engines.ts:164-170`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PcmAccumulator {
    /// Little-endian s16 PCM bytes, length always even and ≤
    /// [`DICTATION_MAX_PCM_BYTES`].
    pub buf: Vec<u8>,
}

impl PcmAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// Whether the cap is reached (TS `bytes >= DICTATION_MAX_PCM_BYTES`,
    /// which fires the session's `limit` event).
    pub fn limit_hit(&self) -> bool {
        self.buf.len() >= DICTATION_MAX_PCM_BYTES
    }

    /// Convert one Float32 frame and append it, truncating the frame at
    /// the cap exactly as TS does (`frame.slice(0, remaining / 2)` —
    /// remaining is always even here). Returns `true` when the accumulator
    /// is at the cap after this push (TS `events.limit()`).
    ///
    /// Conversion is the worklet's, precisely: clamp to [-1, 1], scale
    /// negatives by 0x8000 and non-negatives by 0x7fff, then the
    /// `Int16Array` assignment truncates toward zero (NaN becomes 0).
    pub fn push_frame(&mut self, samples: &[f32]) -> bool {
        let remaining_samples = DICTATION_MAX_PCM_BYTES.saturating_sub(self.buf.len()) / 2;
        for &sample in &samples[..samples.len().min(remaining_samples)] {
            self.buf
                .extend_from_slice(&f32_to_pcm16le(sample).to_le_bytes());
        }
        self.limit_hit()
    }
}

/// One Float32 sample -> s16le, worklet-exact (see [`PcmAccumulator::push_frame`]).
fn f32_to_pcm16le(sample: f32) -> i16 {
    let s = sample.clamp(-1.0, 1.0);
    if s.is_nan() {
        return 0; // JS Int16Array assignment of NaN is 0; clamp keeps NaN.
    }
    let scaled = if s < 0.0 {
        f64::from(s) * 0x8000 as f64
    } else {
        f64::from(s) * 0x7fff as f64
    };
    // `as` truncates toward zero, matching JS ToIntegerOrInfinity; the
    // clamped range lands inside i16, so no wrap can occur.
    scaled as i16
}

// ─── WAV builder (pure) ─────────────────────────────────────────────────────

/// The 44-byte canonical WAV header for `pcm_len` bytes of s16le mono PCM
/// at [`DICTATION_SAMPLE_RATE`]. TS: `wav` (`src/server/batch-stt.ts:116-128`)
/// — the header is generated server-side, never trusted from the client.
pub fn wav_header(pcm_len: usize) -> [u8; 44] {
    let mut header = [0u8; 44];
    let put = |header: &mut [u8; 44], offset: usize, bytes: &[u8]| {
        header[offset..offset + bytes.len()].copy_from_slice(bytes);
    };
    let put_u32 = |header: &mut [u8; 44], offset: usize, value: u32| {
        header[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    };
    let put_u16 = |header: &mut [u8; 44], offset: usize, value: u16| {
        header[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    };
    put(&mut header, 0, b"RIFF");
    put_u32(&mut header, 4, (pcm_len as u32).wrapping_add(36));
    put(&mut header, 8, b"WAVE");
    put(&mut header, 12, b"fmt ");
    put_u32(&mut header, 16, 16);
    put_u16(&mut header, 20, 1); // PCM
    put_u16(&mut header, 22, 1); // mono
    put_u32(&mut header, 24, DICTATION_SAMPLE_RATE);
    put_u32(&mut header, 28, DICTATION_SAMPLE_RATE * 2);
    put_u16(&mut header, 32, 2); // block align
    put_u16(&mut header, 34, 16); // bits per sample
    put(&mut header, 36, b"data");
    put_u32(&mut header, 40, pcm_len as u32);
    header
}

/// Header + PCM bytes as one `audio/wav` payload (TS `wav`'s `Blob`).
pub fn wav_bytes(pcm: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(&wav_header(pcm.len()));
    out.extend_from_slice(pcm);
    out
}

// ─── OpenAI error classifier (pure) ─────────────────────────────────────────

/// Classify an OpenAI transcription failure by its structured code/type.
/// Only known codes are named; upstream text is never displayed. TS:
/// `openAITranscriptionError` (`src/server/batch-stt.ts:95-110`) — the
/// body-parsing half lives in the caller (lh-server), which passes the
/// extracted `error.code` / `error.type` (or `None` when absent,
/// malformed, or over the 16 KiB diagnostic cap).
pub fn openai_error_guidance(status: u16, code: Option<&str>, error_type: Option<&str>) -> String {
    if code == Some("model_not_found") {
        return format!("OpenAI transcription model is unavailable ({status}). Check that your API project has access to gpt-transcribe; the free API tier is not supported.");
    }
    if status != 429 {
        return format!("OpenAI transcription failed ({status}).");
    }
    match code {
        Some("credit_balance_exhausted") => {
            return "OpenAI API credits exhausted (429). Add credits to your API billing account before recording again.".to_string();
        }
        Some("organization_spend_limit_exceeded") => {
            return "OpenAI organization API spend limit reached (429). Check your organization\u{2019}s API spend limits.".to_string();
        }
        Some("project_spend_limit_exceeded") => {
            return "OpenAI project API spend limit reached (429). Check your project\u{2019}s API spend limits.".to_string();
        }
        Some("api_key_spend_limit_exceeded") => {
            return "OpenAI API key spend limit reached (429). Check the key\u{2019}s API spend limit.".to_string();
        }
        Some("organization_usage_limit_exceeded") => {
            return "OpenAI organization API usage limit reached (429). Check your organization\u{2019}s approved API usage limit.".to_string();
        }
        _ => {}
    }
    const QUOTA: &str = "OpenAI API quota exhausted (429). Check API credits, billing and spend limits for the API project; ChatGPT subscription access alone does not guarantee API quota.";
    const RATE: &str = "OpenAI API rate limit reached (429). Wait before recording again and check your gpt-transcribe rate limits; the free API tier is not supported.";
    if code == Some("insufficient_quota") {
        return QUOTA.to_string();
    }
    if matches!(code, Some("rate_limit_exceeded") | Some("slow_down")) {
        return RATE.to_string();
    }
    if error_type == Some("insufficient_quota") {
        return QUOTA.to_string();
    }
    if matches!(
        error_type,
        Some("rate_limit_error") | Some("rate_limit_exceeded")
    ) {
        return RATE.to_string();
    }
    "OpenAI rejected transcription (429). Check API credits, billing, rate limits and project access to gpt-transcribe; the free API tier is not supported.".to_string()
}

// ─── Parakeet split + float conversion (pure) ───────────────────────────────

/// The worker's decode ceiling. TS: `splitAtQuietPoints(samples, sampleRate)`
/// default `maxSeconds = 30` (`src/server/local-stt/split.cjs:6`).
pub const LOCAL_STT_MAX_SECONDS: usize = 30;

/// TS: `MIN_SECONDS` (`src/server/local-stt/worker.cjs:9`): shorter ranges
/// are inaudible to the gate.
pub const LOCAL_STT_MIN_SECONDS: f32 = 0.3;
/// TS: `MIN_PEAK` (`worker.cjs:10`).
pub const LOCAL_STT_MIN_PEAK: f32 = 0.01;

/// s16le samples -> Float32 in [-1, 1). TS: `pcm16ToFloat32`
/// (`split.cjs:33-38`): each little-endian i16 divided by 32768 (exact in
/// both f32 and f64 for the i16 domain).
pub fn pcm16_to_f32(pcm16: &[i16]) -> Vec<f32> {
    pcm16.iter().map(|s| *s as f32 / 32768.0).collect()
}

/// Split decoded audio into ranges of at most 30 s, cutting at the quietest
/// 20 ms frame in the last third of each full window. Ranges are
/// `[start, end)` sample pairs with no gaps or overlap. TS:
/// `splitAtQuietPoints` (`src/server/local-stt/split.cjs:6-31`) at the
/// dictation sample rate, over the Float32 view of `pcm16`.
pub fn split_at_quiet_points(pcm16: &[i16]) -> Vec<(usize, usize)> {
    split_at_quiet_points_f32(
        &pcm16_to_f32(pcm16),
        DICTATION_SAMPLE_RATE as usize,
        LOCAL_STT_MAX_SECONDS,
    )
}

fn split_at_quiet_points_f32(
    samples: &[f32],
    sample_rate: usize,
    max_seconds: usize,
) -> Vec<(usize, usize)> {
    let total = samples.len();
    let max_len = max_seconds * sample_rate;
    if total <= max_len {
        return if total == 0 {
            Vec::new()
        } else {
            vec![(0, total)]
        };
    }
    let frame = (sample_rate / 50).max(1); // floor(0.02 * sample_rate)
    let mut ranges = Vec::new();
    let mut start = 0usize;
    while total - start > max_len {
        let search_from = start + (max_len * 2) / 3;
        let search_to = start + max_len - frame;
        let mut best = start + max_len;
        let mut best_energy = f64::INFINITY;
        let mut at = search_from;
        while at <= search_to {
            // JS accumulates in f64 over the Float32Array values.
            let energy: f64 = samples[at..at + frame]
                .iter()
                .map(|s| f64::from(*s) * f64::from(*s))
                .sum();
            if energy < best_energy {
                best_energy = energy;
                best = at + frame / 2;
            }
            at += frame;
        }
        ranges.push((start, best));
        start = best;
    }
    ranges.push((start, total));
    ranges
}

/// The worker's audibility gate for one split range. TS: `audible`
/// (`src/server/local-stt/worker.cjs:38-42`): a range shorter than 0.3 s is
/// inaudible; otherwise some sample must reach peak 0.01 (on the Float32
/// view, `|s| >= 0.01`).
pub fn audible_range(samples_f32: &[f32], start: usize, end: usize) -> bool {
    if (end - start) as f32 <= 0.0 {
        return false;
    }
    if ((end - start) as f32) < LOCAL_STT_MIN_SECONDS * DICTATION_SAMPLE_RATE as f32 {
        return false;
    }
    samples_f32[start..end]
        .iter()
        .any(|s| s.abs() >= LOCAL_STT_MIN_PEAK)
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
        assert!(hints
            .iter()
            .all(|l| l.code.len() == 2 && l.code.bytes().all(|b| b.is_ascii_lowercase())));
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

    // parity: components/dictation-engines.ts:121-122,92 (finals filter + join)
    #[test]
    fn finals_assembler_filters_and_joins_like_ts() {
        let mut a = FinalsAssembler::new();
        assert!(a.is_empty());
        let fin = |text: &str| {
            serde_json::json!({"type": "Results", "is_final": true,
                "channel": {"alternatives": [{"transcript": text}]}})
        };
        assert!(a.push(&fin("hello")));
        // Interim results never contribute.
        assert!(
            !a.push(&serde_json::json!({"type": "Results", "is_final": false,
            "channel": {"alternatives": [{"transcript": "interim"}]}}))
        );
        // Empty transcript is not a final (TS `&& text`).
        assert!(!a.push(&fin("")));
        // Wrong type / missing fields / non-string transcript.
        assert!(
            !a.push(&serde_json::json!({"type": "Metadata", "is_final": true,
            "channel": {"alternatives": [{"transcript": "x"}]}}))
        );
        assert!(!a.push(&serde_json::json!({"type": "Results", "is_final": true})));
        assert!(
            !a.push(&serde_json::json!({"type": "Results", "is_final": true,
            "channel": {"alternatives": [{"transcript": 7}]}}))
        );
        assert!(a.push(&fin("brave world")));
        assert_eq!(a.text(), "hello brave world");
        assert_eq!(
            a.finals,
            vec!["hello".to_string(), "brave world".to_string()]
        );
        assert_eq!(FinalsAssembler::new().text(), "");
    }

    // parity: components/dictation.tsx:86-88 joinDictation; :66-70 rmsToMeter
    #[test]
    fn join_dictation_and_rms_meter_match_ts() {
        assert_eq!(join_dictation("", "final"), "final");
        assert_eq!(join_dictation("hello", "world"), "hello world");
        assert_eq!(join_dictation("hello  \t\n", "world"), "hello world");
        // Whitespace-only current is truthy in JS: trim, one space, final.
        assert_eq!(join_dictation("   ", "world"), " world");

        assert_eq!(rms_to_meter(0.0), 0.0);
        assert_eq!(rms_to_meter(-1.0), 0.0);
        // -20 dB -> ( -20 + 50 ) / 40 = 0.75; -30 dB -> 0.5.
        assert!((rms_to_meter(0.1) - 0.75).abs() < 1e-12);
        assert!((rms_to_meter(10f64.powf(-1.5)) - 0.5).abs() < 1e-12);
        // Ceiling/floor clamps.
        assert_eq!(rms_to_meter(1.0), 1.0);
        assert_eq!(rms_to_meter(0.003), 0.0); // below -50 dB
    }

    // parity: components/dictation.tsx recorder semantics (start/ready/stop/
    // finishFor/cancel/generation guard), tests/dictation-flow.test.tsx:
    // fixed destination, main finish never waits for a side run, cancel
    // discards late text, generation invalidation.
    #[test]
    fn recorder_machine_transitions_and_generation_guard() {
        let mut m = RecorderMachine::new();
        assert_eq!(m.phase, RecorderPhase::Idle);
        assert!(!m.is_active());

        // Start: takes ownership, fixed destination, Connecting, gen bumps.
        let (gen, fx) = m.start("side:thread", DictationEngine::Deepgram).unwrap();
        assert_eq!(gen, 1);
        assert_eq!(m.phase, RecorderPhase::Connecting);
        assert!(m.owner);
        assert_eq!(
            fx,
            vec![RecorderEffect::OpenSession {
                engine: DictationEngine::Deepgram
            }]
        );
        // A second start while active is a no-op (TS phase guard).
        let (gen2, fx2) = m.start("main", DictationEngine::Openai).unwrap();
        assert_eq!(gen2, gen);
        assert!(fx2.is_empty());
        assert_eq!(m.destination.as_deref(), Some("side:thread"));

        // finishFor another destination never stops or waits (main finish
        // must not hijack a side recording).
        let f = m.finish_for(gen, "main");
        assert!(!f.waits && f.wrong_destination && f.effects.is_empty());
        assert_eq!(m.phase, RecorderPhase::Connecting);
        let f = m.finish_for(gen, "side:another");
        assert!(!f.waits && f.wrong_destination);

        // Stale ready is ignored; live ready moves to Recording.
        assert!(m.on_ready(gen + 9).is_empty());
        assert_eq!(m.phase, RecorderPhase::Connecting);
        assert!(m.on_ready(gen).is_empty());
        assert_eq!(m.phase, RecorderPhase::Recording);

        // Stale stop is a no-op; live stop enters Stopping with StopSession
        // and does NOT bump the generation.
        assert!(m.stop(gen + 1).is_empty());
        assert_eq!(m.phase, RecorderPhase::Recording);
        assert_eq!(m.stop(gen), vec![RecorderEffect::StopSession]);
        assert_eq!(m.phase, RecorderPhase::Stopping);
        assert_eq!(m.generation, gen);

        // finishFor own destination while stopping waits, no new effects.
        let f = m.finish_for(gen, "side:thread");
        assert!(f.waits && f.effects.is_empty() && !f.wrong_destination);

        // Settlement appends once to the fixed destination, releases
        // ownership, bumps the generation, and warms (Deepgram owner).
        let fx = m.on_session_result(gen, "Closing words");
        assert_eq!(
            fx,
            vec![
                RecorderEffect::AppendText {
                    dest: "side:thread".to_string(),
                    text: "Closing words".to_string()
                },
                RecorderEffect::WarmToken,
            ]
        );
        assert_eq!(m.phase, RecorderPhase::Idle);
        assert!(!m.owner);
        assert_eq!(m.generation, gen + 1);
        // Late completions for the retired generation are ignored.
        assert!(m.on_session_result(gen, "late").is_empty());
        assert_eq!(m.phase, RecorderPhase::Idle);
    }

    #[test]
    fn recorder_machine_cancel_discards_and_toggle_and_elsewhere() {
        // Active elsewhere: start refuses and records the TS error string.
        let mut m = RecorderMachine::new();
        m.owner_taken_by_other = true;
        let err = m.start("main", DictationEngine::Deepgram).unwrap_err();
        assert_eq!(err.to_string(), "Dictation is active elsewhere");
        assert_eq!(m.error.as_deref(), Some("Dictation is active elsewhere"));
        assert_eq!(m.phase, RecorderPhase::Idle);
        assert!(!m.owner);
        m.clear_error();
        assert_eq!(m.error, None);
        m.owner_taken_by_other = false;

        // Mod+D toggle helper: idle starts, recording stops, stopping no-ops.
        let fx = mod_d_toggle(&mut m, "main", DictationEngine::Parakeet).unwrap();
        assert_eq!(
            fx,
            vec![RecorderEffect::OpenSession {
                engine: DictationEngine::Parakeet
            }]
        );
        let gen = m.generation;
        m.on_ready(gen);
        let fx = mod_d_toggle(&mut m, "main", DictationEngine::Parakeet).unwrap();
        assert_eq!(fx, vec![RecorderEffect::StopSession]);
        assert!(mod_d_toggle(&mut m, "main", DictationEngine::Parakeet)
            .unwrap()
            .is_empty());

        // Transport failure appends finalized words, records the message,
        // and does NOT warm for a batch engine.
        let fx = m.on_session_error(gen, "already finalized", "Deepgram connection lost (1006)");
        assert_eq!(
            fx,
            vec![RecorderEffect::AppendText {
                dest: "main".to_string(),
                text: "already finalized".to_string()
            }]
        );
        assert_eq!(m.error.as_deref(), Some("Deepgram connection lost (1006)"));
        assert_eq!(m.phase, RecorderPhase::Idle);

        // Cancel discards: CancelSession + Discard, generation bumped, so a
        // late session result for the run is stale and appends nothing.
        let (gen, _) = m.start("main", DictationEngine::Openai).unwrap();
        m.on_ready(gen);
        let fx = m.cancel(gen);
        assert_eq!(
            fx,
            vec![RecorderEffect::CancelSession, RecorderEffect::Discard]
        );
        assert_eq!(m.phase, RecorderPhase::Idle);
        assert!(!m.owner);
        assert!(m.on_session_result(gen, "late text").is_empty());
        // Cancel while idle is a no-op.
        assert!(m.cancel(m.generation).is_empty());

        // Limit event stops a live run (and stale limits do nothing).
        let (gen, _) = m.start("main", DictationEngine::Groq).unwrap();
        assert!(m.on_limit(gen + 5).is_empty());
        assert_eq!(m.on_limit(gen), vec![RecorderEffect::StopSession]);
    }

    // parity: public/worklets/pcm-capture.js:53-55 conversion (clamp,
    // s<0 ? s*0x8000 : s*0x7fff, Int16Array trunc assignment) +
    // components/dictation-engines.ts:164-170 cap truncate/limit.
    #[test]
    fn pcm_accumulator_conversion_is_worklet_exact() {
        let mut acc = PcmAccumulator::new();
        assert!(!acc.push_frame(&[0.5, -1.0, 1.0, 0.0, -0.5]));
        let samples: Vec<i16> = acc
            .buf
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect();
        // 0.5*0x7fff truncates to 16383 (worklet test expectation).
        assert_eq!(samples, vec![16383, -32768, 32767, 0, -16384]);
        // Clamp edges and fractional truncation toward zero.
        let mut acc = PcmAccumulator::new();
        acc.push_frame(&[2.0, -2.0, 0.25, -0.25]);
        let samples: Vec<i16> = acc
            .buf
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(samples, vec![32767, -32768, 8191, -8192]);
        // NaN converts to 0 through the TypedArray assignment.
        let mut acc = PcmAccumulator::new();
        acc.push_frame(&[f32::NAN]);
        assert_eq!(acc.buf, vec![0, 0]);
    }

    #[test]
    fn pcm_accumulator_truncates_at_cap_and_reports_limit() {
        let mut acc = PcmAccumulator {
            buf: vec![0u8; DICTATION_MAX_PCM_BYTES - 2],
        };
        assert!(!acc.limit_hit());
        // Only one sample fits; the rest of the frame is sliced away.
        assert!(acc.push_frame(&[0.5, 0.5, 0.5]));
        assert_eq!(acc.len(), DICTATION_MAX_PCM_BYTES);
        assert_eq!(&acc.buf[acc.len() - 2..], &16383i16.to_le_bytes());
        // At the cap, further frames write nothing and keep reporting limit.
        assert!(acc.push_frame(&[1.0]));
        assert_eq!(acc.len(), DICTATION_MAX_PCM_BYTES);
    }

    // parity: src/server/batch-stt.ts:116-128 WAV header fields +
    // tests/batch-stt.test.ts:116-126 wire assertions.
    #[test]
    fn wav_header_bytes_match_hand_derived_ts_layout() {
        let header = wav_header(6);
        let expected: [u8; 44] = [
            b'R', b'I', b'F', b'F', 42, 0, 0, 0, // RIFF, 36 + 6
            b'W', b'A', b'V', b'E', b'f', b'm', b't', b' ', //
            16, 0, 0, 0, 1, 0, 1, 0, // fmt 16, PCM, mono
            0x80, 0x3E, 0x00, 0x00, // 16000
            0x00, 0x7D, 0x00, 0x00, // 32000
            2, 0, 16, 0, // block align, bits
            b'd', b'a', b't', b'a', 6, 0, 0, 0, // data, length
        ];
        assert_eq!(header, expected);
        assert_eq!(wav_header(0)[40..], [0, 0, 0, 0]);
        let wav = wav_bytes(&[0, 0, 1, 128, 255, 127]);
        assert_eq!(wav.len(), 50);
        assert_eq!(&wav[44..], &[0, 0, 1, 128, 255, 127]);
    }

    // parity: src/server/batch-stt.ts:95-110 classifier +
    // tests/batch-stt.test.ts:222-248 exact guidance table.
    #[test]
    fn openai_error_guidance_table_matches_ts() {
        let cases: [(u16, Option<&str>, Option<&str>, &str); 13] = [
            (429, Some("credit_balance_exhausted"), Some("insufficient_quota"),
             "OpenAI API credits exhausted (429). Add credits to your API billing account before recording again."),
            (429, Some("organization_spend_limit_exceeded"), Some("insufficient_quota"),
             "OpenAI organization API spend limit reached (429). Check your organization\u{2019}s API spend limits."),
            (429, Some("project_spend_limit_exceeded"), Some("insufficient_quota"),
             "OpenAI project API spend limit reached (429). Check your project\u{2019}s API spend limits."),
            (429, Some("api_key_spend_limit_exceeded"), Some("insufficient_quota"),
             "OpenAI API key spend limit reached (429). Check the key\u{2019}s API spend limit."),
            (429, Some("organization_usage_limit_exceeded"), Some("insufficient_quota"),
             "OpenAI organization API usage limit reached (429). Check your organization\u{2019}s approved API usage limit."),
            (429, Some("insufficient_quota"), None,
             "OpenAI API quota exhausted (429). Check API credits, billing and spend limits for the API project; ChatGPT subscription access alone does not guarantee API quota."),
            (429, None, Some("insufficient_quota"),
             "OpenAI API quota exhausted (429). Check API credits, billing and spend limits for the API project; ChatGPT subscription access alone does not guarantee API quota."),
            (429, Some("rate_limit_exceeded"), None,
             "OpenAI API rate limit reached (429). Wait before recording again and check your gpt-transcribe rate limits; the free API tier is not supported."),
            (429, Some("slow_down"), Some("rate_limit_error"),
             "OpenAI API rate limit reached (429). Wait before recording again and check your gpt-transcribe rate limits; the free API tier is not supported."),
            (429, None, Some("rate_limit_error"),
             "OpenAI API rate limit reached (429). Wait before recording again and check your gpt-transcribe rate limits; the free API tier is not supported."),
            (404, Some("model_not_found"), None,
             "OpenAI transcription model is unavailable (404). Check that your API project has access to gpt-transcribe; the free API tier is not supported."),
            (403, None, None, "OpenAI transcription failed (403)."),
            (429, Some("private unknown code"), Some("unknown"),
             "OpenAI rejected transcription (429). Check API credits, billing, rate limits and project access to gpt-transcribe; the free API tier is not supported."),
        ];
        for (status, code, ty, expected) in cases {
            assert_eq!(
                openai_error_guidance(status, code, ty),
                expected,
                "status={status} code={code:?} type={ty:?}"
            );
        }
        // model_not_found wins at any status the route classifies (403/404/429).
        assert!(openai_error_guidance(403, Some("model_not_found"), None).contains("(403)"));
    }

    // parity: src/server/local-stt/split.cjs:6-38 + worker.cjs:38-51 gate.
    #[test]
    fn split_at_quiet_points_and_audible_gate_match_ts() {
        // Empty and short inputs.
        assert_eq!(split_at_quiet_points(&[]), Vec::<(usize, usize)>::new());
        assert_eq!(split_at_quiet_points(&[100; 10]), vec![(0, 10)]);

        // >30 s: the only quiet region in the search window is at its start,
        // so the first zero-energy 20 ms frame wins (strict `<` in TS).
        let sr = DICTATION_SAMPLE_RATE as usize;
        let total = 31 * sr;
        let mut samples = vec![0i16; total];
        // Loud only inside [330_000, 340_000); silence elsewhere in the
        // search window [320_000, 479_680].
        samples[330_000..340_000].fill(10_000);
        let ranges = split_at_quiet_points(&samples);
        assert_eq!(ranges, vec![(0, 320_160), (320_160, total)]);

        // Float conversion is /32768 exactly.
        assert_eq!(
            pcm16_to_f32(&[-32768, 0, 32767]),
            vec![-1.0, 0.0, 32767.0 / 32768.0]
        );

        // Audible gate: <0.3 s never audible (worker.cjs:39), silence under
        // the peak never audible; the peak threshold sits between i16 327
        // (0.00998) and 328 (0.01001).
        let loud_short = pcm16_to_f32(&[20_000i16; 100]);
        assert!(!audible_range(&loud_short, 0, 100));
        let quiet_long = pcm16_to_f32(&vec![327i16; 4800]);
        assert!(!audible_range(&quiet_long, 0, 4800));
        let audible_long = pcm16_to_f32(&vec![328i16; 4800]);
        assert!(audible_range(&audible_long, 0, 4800));
        // Exactly 0.3 s is long enough (TS `<`, not `<=`).
        let mut mixed = pcm16_to_f32(&vec![0i16; 4800]);
        mixed[4799] = 0.5;
        assert!(audible_range(&mixed, 0, 4800));
    }
}
