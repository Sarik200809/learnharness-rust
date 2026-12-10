//! Speech-to-text server services: the Deepgram token mint, the
//! endpoint-bound custom-STT credential, and the dictation settings
//! section write. TS: `app/api/stt/token/route.ts` (mint + grant-error
//! wording), `src/server/custom-stt-key.ts` (bound credential),
//! `src/server/settings-body.ts:480-489` (`parseDictationSettingsBody`),
//! `app/api/settings/[section]/route.ts:148-156` (clear-on-rebind),
//! `app/api/settings/route.ts:26-33` (engine selection snapshot).
//!
//! Http adapters (`lh-http`, later) map [`SttError`] to the TS status
//! codes via [`SttError::status`] and the JSON `{message}` / `{error}`
//! bodies via [`SttError::message`].

use std::collections::VecDeque;
use std::fs;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde_json::{Map, Value};
use tokio::sync::{mpsc, oneshot};

use lh_core::custom_provider_auth::{js_trim, normalize_base_url};
use lh_core::dictation::{
    batch_dictation_language_hint, deepgram_listen_url, is_dictation_engine_id,
    is_dictation_language, is_groq_dictation_model, openai_error_guidance, wav_bytes,
    DictationEngine, DictationTransportError, FinalsAssembler, WarmMinter, DICTATION_MAX_PCM_BYTES,
};
use lh_core::settings::DictationSettings;
use lh_store::auth::{is_valid_custom_stt_key, CustomSttAuth};

use crate::app::App;

/// Deepgram token-grant endpoint. TS: `app/api/stt/token/route.ts:39`.
pub const DEEPGRAM_GRANT_URL: &str = "https://api.deepgram.com/v1/auth/grant";

/// The mint TTL (seconds). TS: `{ ttl_seconds: 300 }` (route.ts:42).
pub const DEEPGRAM_TOKEN_TTL_SECONDS: u64 = 300;

/// A failure of a dictation service face, carrying the status the TS
/// route would answer with and its exact message string.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SttError {
    /// No Deepgram key anywhere (TS 503, token route).
    #[error("No DEEPGRAM_API_KEY — add it to auth.json (desktop) or .env.local (dev).")]
    NoDeepgramKey,
    /// The grant endpoint answered non-OK; `message` is the formatted
    /// guidance (TS 502, token route).
    #[error("{message}")]
    GrantRejected { message: String },
    /// A 200 grant body carried no `access_token` (TS 502).
    #[error("Deepgram grant returned no token")]
    GrantNoToken,
    /// The grant call itself failed, or its 200 body was not JSON
    /// (TS's catch-all 502).
    #[error("Deepgram unreachable")]
    GrantUnreachable,
    /// The credential's URL is not the saved dictation URL (TS 409,
    /// `custom-stt-key.ts:40`).
    #[error("Save the custom transcription URL first, then enter its key.")]
    CustomKeyConflict,
    /// A validation refusal carrying the TS parser's exact string (400).
    #[error("{0}")]
    Invalid(String),
    /// Clearing the previous credential failed, so a rebind write is
    /// aborted (TS 500, settings section route).
    #[error("Unable to clear the previous custom transcription credential.")]
    ClearCustomKeyFailed,
    /// Saving the bound credential failed (TS 500, custom-stt-key).
    #[error("Unable to save the custom transcription credential.")]
    SaveCustomKeyFailed,
    /// Persisting the settings record failed (500).
    #[error("Unable to save dictation settings.")]
    SaveSettingsFailed,
    /// A batch-transcription route failure carrying the TS route's exact
    /// status + `{message}` string (`src/server/batch-stt.ts` `failure()`).
    #[error("{message}")]
    Http { status: u16, message: String },
}

impl SttError {
    /// The HTTP status the TS surface answers with.
    pub fn status(&self) -> u16 {
        match self {
            SttError::NoDeepgramKey => 503,
            SttError::GrantRejected { .. }
            | SttError::GrantNoToken
            | SttError::GrantUnreachable => 502,
            SttError::CustomKeyConflict => 409,
            SttError::Invalid(_) => 400,
            SttError::ClearCustomKeyFailed | SttError::SaveCustomKeyFailed => 500,
            SttError::SaveSettingsFailed => 500,
            SttError::Http { status, .. } => *status,
        }
    }

    /// The exact TS message string.
    pub fn message(&self) -> &str {
        match self {
            SttError::NoDeepgramKey => {
                "No DEEPGRAM_API_KEY — add it to auth.json (desktop) or .env.local (dev)."
            }
            SttError::GrantRejected { message } => message,
            SttError::GrantNoToken => "Deepgram grant returned no token",
            SttError::GrantUnreachable => "Deepgram unreachable",
            SttError::CustomKeyConflict => {
                "Save the custom transcription URL first, then enter its key."
            }
            SttError::Invalid(message) => message,
            SttError::ClearCustomKeyFailed => {
                "Unable to clear the previous custom transcription credential."
            }
            SttError::SaveCustomKeyFailed => "Unable to save the custom transcription credential.",
            SttError::SaveSettingsFailed => "Unable to save dictation settings.",
            SttError::Http { message, .. } => message,
        }
    }

    /// A route failure with an explicit TS status + exact message.
    pub fn http(status: u16, message: impl Into<String>) -> Self {
        SttError::Http {
            status,
            message: message.into(),
        }
    }

    /// A 400 validation refusal with the TS parser's exact wording.
    pub fn invalid(message: impl Into<String>) -> Self {
        SttError::Invalid(message.into())
    }
}

/// Map an upstream Deepgram `/auth/grant` non-OK response to an
/// actionable client message. TS: `formatTokenGrantError`
/// (`app/api/stt/token/route.ts:19-27`); the generic arm slices the
/// detail to 200 characters (TS `detail.slice(0, 200)` — counted in
/// chars here; identical for ASCII details).
pub fn format_token_grant_error(status: u16, detail: &str) -> String {
    match status {
        403 => "Deepgram rejected token minting (403 Forbidden): check that your API key has the Member role (or higher) in the Deepgram console, as required to mint temporary dictation tokens.".to_string(),
        401 => "Deepgram rejected authentication (401): check your Deepgram API key in Settings → Providers → Dictation and replace it if invalid or revoked.".to_string(),
        _ => format!(
            "Deepgram token grant failed ({status}): {}",
            detail.chars().take(200).collect::<String>()
        ),
    }
}

/// The Deepgram token-grant wire seam. `Ok((status, body))` is any HTTP
/// response (status + raw body text, TS `res.text()`); `Err` is a
/// transport failure. `ttl_seconds` is the requested token lifetime.
#[async_trait]
pub trait DeepgramGrant: Send + Sync {
    async fn grant(&self, key: &str, ttl_seconds: u64) -> Result<(u16, String), String>;
}

/// Production grant: POSTs to Deepgram with `Authorization: Token <key>`.
/// TS: `app/api/stt/token/route.ts:38-43`.
#[derive(Debug, Default)]
pub struct ReqwestDeepgramGrant {
    client: Option<reqwest::Client>,
}

impl ReqwestDeepgramGrant {
    pub fn new() -> Self {
        Self::default()
    }

    fn client(&self) -> reqwest::Client {
        self.client.clone().unwrap_or_default()
    }
}

#[async_trait]
impl DeepgramGrant for ReqwestDeepgramGrant {
    async fn grant(&self, key: &str, ttl_seconds: u64) -> Result<(u16, String), String> {
        let authorization = reqwest::header::HeaderValue::from_str(&format!("Token {key}"))
            .map_err(|e| e.to_string())?;
        let resp = self
            .client()
            .post(DEEPGRAM_GRANT_URL)
            .header(reqwest::header::AUTHORIZATION, authorization)
            .json(&serde_json::json!({ "ttl_seconds": ttl_seconds }))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let body = resp.text().await.map_err(|e| e.to_string())?;
        Ok((status, body))
    }
}

/// The live value for one var, env-first (the env-wins rule). TS:
/// `keyValue` (`src/server/keys.ts:184-191`): under
/// `LH_IGNORE_ENV_KEYS=1` only the auth file counts; otherwise a set
/// env var wins — including a set-but-empty one, which reads as missing
/// (TS's falsy check) — else the auth file. Mirrors the canonical Rust
/// twin in `crate::search::engine_key`.
pub(crate) fn key_value(app: &App, id: &str) -> Option<String> {
    if id == lh_store::auth_keys::CUSTOM_AUTH_BINDING {
        return None;
    }
    let ignored = std::env::var_os("LH_IGNORE_ENV_KEYS").is_some_and(|v| v == "1");
    if !ignored {
        if let Some(v) = std::env::var_os(id) {
            let s = v.to_string_lossy().into_owned();
            return if s.is_empty() { None } else { Some(s) };
        }
    }
    app.inner
        .auth
        .load()
        .get(id)
        .filter(|s| !s.is_empty())
        .cloned()
}

/// Whether a usable Deepgram key is present (whitespace-only counts as
/// absent). TS: `Boolean(keyValue("DEEPGRAM_API_KEY")?.trim())`
/// (`app/api/settings/route.ts:31`).
pub(crate) fn deepgram_key_present(app: &App) -> bool {
    key_value(app, "DEEPGRAM_API_KEY").is_some_and(|k| !js_trim(&k).is_empty())
}

/// Mint a short-lived Deepgram dictation token with the injected grant
/// seam. TS: `GET /api/stt/token` (`app/api/stt/token/route.ts:29-59`):
/// no key → 503; non-OK grant → 502 with `formatTokenGrantError`; a 200
/// without `access_token` → 502; any thrown error (transport, or the
/// success body not being JSON) → 502 "Deepgram unreachable".
pub async fn mint_deepgram_token(app: &App, grant: &dyn DeepgramGrant) -> Result<String, SttError> {
    let Some(key) = key_value(app, "DEEPGRAM_API_KEY") else {
        return Err(SttError::NoDeepgramKey);
    };
    let (status, body) = grant
        .grant(&key, DEEPGRAM_TOKEN_TTL_SECONDS)
        .await
        .map_err(|_| SttError::GrantUnreachable)?;
    if !(200..300).contains(&status) {
        return Err(SttError::GrantRejected {
            message: format_token_grant_error(status, &body),
        });
    }
    // TS awaits res.json() inside the same try: unparseable success
    // bodies land in the catch ("Deepgram unreachable").
    let data: Value = serde_json::from_str(&body).map_err(|_| SttError::GrantUnreachable)?;
    match data
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
    {
        Some(token) => Ok(token.to_string()),
        None => Err(SttError::GrantNoToken),
    }
}

// ─── engine selection snapshot ──────────────────────────────────────────────

/// Whether the raw settings file's dictation routing is trustworthy
/// (TS `readSettingsSnapshot` + `dictationRoutingValid`,
/// `src/store/settings.ts:88-122`): a genuinely absent file is eligible;
/// a corrupt/unreadable one, a non-object record, a malformed
/// `dictation` section, or a malformed saved engine is not.
fn dictation_routing_valid_file(app: &App) -> bool {
    let file = app.inner.config.data_dir.join("settings.json");
    match fs::read(&file) {
        Ok(bytes) => match serde_json::from_str::<Value>(&String::from_utf8_lossy(&bytes)) {
            Ok(raw) => lh_core::dictation::dictation_routing_valid(&raw),
            Err(_) => false,
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => settings_are_absent(&file),
        Err(_) => false,
    }
}

/// TS `settingsAreAbsent` (`src/store/settings.ts`): the file is absent
/// when the nearest existing ancestor is a usable directory. Approximated
/// as: some ancestor exists and is a directory (permission bits are not
/// probed). A dangling symlink at the file itself is not absent.
fn settings_are_absent(file: &Path) -> bool {
    let mut candidate = file.to_path_buf();
    loop {
        if fs::symlink_metadata(&candidate).is_ok() {
            return candidate != file
                && fs::metadata(&candidate)
                    .map(|m| m.is_dir())
                    .unwrap_or(false);
        }
        match candidate.parent() {
            Some(parent) => candidate = parent.to_path_buf(),
            None => return false,
        }
    }
}

/// The runtime dictation engine for the settings summary (TS
/// `app/api/settings/route.ts:26-33`): `None` when the snapshot routing
/// is invalid (TS `undefined`), otherwise the saved selection with the
/// legacy Deepgram fallback — never persisted, never inferred from
/// other keys.
pub fn dictation_engine(app: &App) -> Option<DictationEngine> {
    if !dictation_routing_valid_file(app) {
        return None;
    }
    let settings = app.inner.settings.load().unwrap_or_default();
    settings.dictation_engine_selected(deepgram_key_present(app))
}

// ─── custom-STT credential service ──────────────────────────────────────────

/// The saved dictation custom base URL (normalized, `""` = none). TS:
/// `currentBaseUrl` (`src/server/custom-stt-key.ts:8`).
fn current_custom_base_url(app: &App) -> String {
    app.inner
        .settings
        .load()
        .unwrap_or_default()
        .dictation()
        .custom_base_url
}

/// The bound custom-STT key for one normalized base URL. Custom STT
/// never uses an env key or another provider's key; the full normalized
/// base (including any path prefix) must match. TS: `customSttKey`
/// (`custom-stt-key.ts:12-15`).
pub fn custom_stt_key(app: &App, base_url: &str) -> Option<String> {
    if base_url.is_empty() {
        return None;
    }
    let credential = app.inner.auth.read_custom_stt_auth()?;
    (credential.base_url == base_url).then_some(credential.key)
}

/// Whether a credential is bound to the currently saved custom URL.
/// TS: the `keyPresent` of `customSttKeyGet` (`custom-stt-key.ts:23-27`).
pub fn custom_stt_key_present(app: &App) -> bool {
    custom_stt_key(app, &current_custom_base_url(app)).is_some()
}

/// Set (`Some(key)`) or clear (`None`) the bound credential (TS
/// `customSttKeyMutation` PUT/DELETE, `custom-stt-key.ts:29-55`, minus
/// the HTTP envelope): the supplied base URL is normalized and must
/// equal the saved dictation URL *at call time*, else the TS 409 —
/// checked before any key validation, as in TS. The key is JS-trimmed,
/// then must match `/^[!-~]{1,8192}$/`, else the TS 400.
pub fn set_custom_stt_key(app: &App, base_url: &str, key: Option<&str>) -> Result<(), SttError> {
    let normalized = normalize_base_url(base_url);
    if normalized.is_empty() || normalized != current_custom_base_url(app) {
        return Err(SttError::CustomKeyConflict);
    }
    match key {
        Some(raw_key) => {
            let trimmed = js_trim(raw_key);
            if !is_valid_custom_stt_key(trimmed) {
                return Err(SttError::invalid("Enter a valid non-empty API key."));
            }
            app.inner
                .auth
                .write_custom_stt_auth(Some(&CustomSttAuth {
                    base_url: normalized,
                    key: trimmed.to_string(),
                }))
                .map_err(|_| SttError::SaveCustomKeyFailed)
        }
        None => app
            .inner
            .auth
            .write_custom_stt_auth(None)
            .map_err(|_| SttError::SaveCustomKeyFailed),
    }
}

// ─── dictation settings section write ───────────────────────────────────────

/// JS string length (UTF-16 code units) for the length guards. TS:
/// `settings-body.ts:486-487` / `settings.ts:362-363` `.length`.
fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Parse + sanitize a dictation section body, replace-whole. TS:
/// `parseDictationSettingsBody` (`src/server/settings-body.ts:480-489`)
/// over `sanitizeDictationSettings` (`src/core/settings.ts:358-366`) —
/// strict rejection order and exact error strings preserved; unknown
/// keys drop.
fn parse_dictation_settings_body(body: &Value) -> Result<Map<String, Value>, SttError> {
    let Some(raw) = body.as_object() else {
        return Err(SttError::invalid("Invalid JSON body"));
    };
    if let Some(language) = raw.get("language") {
        if !language.as_str().is_some_and(is_dictation_language) {
            return Err(SttError::invalid("Unsupported dictation language"));
        }
    }
    if let Some(engine) = raw.get("engine") {
        if !engine.as_str().is_some_and(is_dictation_engine_id) {
            return Err(SttError::invalid("Unsupported dictation engine"));
        }
    }
    if let Some(model) = raw.get("groqModel") {
        if !model.as_str().is_some_and(is_groq_dictation_model) {
            return Err(SttError::invalid("Unsupported Groq dictation model"));
        }
    }
    if let Some(url) = raw.get("customBaseUrl") {
        let ok = url.as_str().is_some_and(|s| {
            js_len(s) <= 2048 && (js_trim(s).is_empty() || !normalize_base_url(s).is_empty())
        });
        if !ok {
            return Err(SttError::invalid("Invalid transcription server base URL"));
        }
    }
    if let Some(model) = raw.get("customModel") {
        let ok = model.as_str().is_some_and(|s| js_len(s) <= 256);
        if !ok {
            return Err(SttError::invalid("Invalid transcription model name"));
        }
    }
    // sanitizeDictationSettings, in TS emission order.
    let mut out = Map::new();
    if let Some(engine) = raw.get("engine").and_then(Value::as_str) {
        out.insert("engine".into(), Value::from(engine));
    }
    if let Some(language) = raw.get("language").and_then(Value::as_str) {
        out.insert("language".into(), Value::from(language));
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
        out.insert("groqModel".into(), Value::from(model));
    }
    Ok(out)
}

/// Replace the dictation settings section from a JSON body (TS
/// `PUT /api/settings/dictation`, `app/api/settings/[section]/route.ts`):
/// strict parse first; when the sanitized `customBaseUrl` differs from
/// the saved one, clear the bound credential BEFORE writing settings —
/// a failed clear aborts the write with the TS 500, so a credential can
/// never move to another server even if the old URL is later restored
/// (`route.ts:148-156`). Returns the re-resolved dictation preference.
pub fn set_dictation_settings(app: &App, body: &Value) -> Result<DictationSettings, SttError> {
    let section = parse_dictation_settings_body(body)?;
    let mut record = app
        .inner
        .settings
        .load()
        .map_err(|_| SttError::SaveSettingsFailed)?;
    let saved_url = record.dictation().custom_base_url;
    let new_url = section
        .get("customBaseUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if saved_url != new_url {
        app.inner
            .auth
            .write_custom_stt_auth(None)
            .map_err(|_| SttError::ClearCustomKeyFailed)?;
    }
    record.0.insert("dictation".into(), Value::Object(section));
    app.inner
        .settings
        .save(&record)
        .map_err(|_| SttError::SaveSettingsFailed)?;
    Ok(app.inner.settings.load().unwrap_or_default().dictation())
}

// ─── batch transcription service ────────────────────────────────────────────
//
// TS: `batchTranscriptionPost` (`src/server/batch-stt.ts:132-194`) over the
// route helpers at :20-39 (recording-config header, still-current), :81-111
// (OpenAI error classifier — pure half in `lh_core::dictation`), and
// :116-128 (server-generated WAV header). The HTTP envelope (auth refusal,
// content-type) belongs to the future `lh-http` adapter; this service is
// the route function itself: typed engine + recording snapshot + PCM bytes.

/// TS: `RESPONSE_LIMIT` (`batch-stt.ts:14`): successful upstream bodies are
/// capped at 1 MiB, streamed.
pub const BATCH_RESPONSE_LIMIT: usize = 1024 * 1024;
/// TS: `OPENAI_ERROR_LIMIT` (`batch-stt.ts:15`): the OpenAI diagnostic body
/// is capped at 16 KiB.
pub const OPENAI_ERROR_LIMIT: usize = 16 * 1024;
/// TS: `AbortSignal.timeout(300_000)` (`batch-stt.ts:154`).
pub const BATCH_TIMEOUT: Duration = Duration::from_secs(300);
/// The honest on-device unavailable message until STT4 lands the sherpa
/// worker. TS: `transcribeParakeet` (`src/server/local-stt/http.ts:56`).
pub const PARAKEET_UNAVAILABLE_MESSAGE: &str = "The on-device speech model is not downloaded";

const STALE_MESSAGE: &str =
    "Dictation settings changed during recording. Record again with the current settings.";
pub(crate) const GENERIC_TRANSCRIPTION_FAILURE: &str =
    "Transcription could not be completed. Check your dictation provider settings and try again.";

/// The immutable per-recording dictation configuration, captured when the
/// recording started. TS: `recordingConfig` (`batch-stt.ts:20-31`) — the
/// parsed/validated `x-dictation-config` header, here as a typed value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchConfigSnapshot {
    pub engine: DictationEngine,
    pub language: String,
    pub custom_base_url: String,
    pub custom_model: String,
    pub groq_model: String,
}

impl BatchConfigSnapshot {
    /// The wire shape of the TS header JSON, for callers holding the raw
    /// snapshot value to validate.
    pub fn to_json_value(&self) -> Value {
        serde_json::json!({
            "engine": self.engine.id(),
            "language": self.language,
            "customBaseUrl": self.custom_base_url,
            "customModel": self.custom_model,
            "groqModel": self.groq_model,
        })
    }
}

/// Validate a raw recording-config snapshot exactly as TS `recordingConfig`
/// (`batch-stt.ts:20-31`): header length ≤ 8192 (here, its
/// `encodeURIComponent(JSON)` length), engine/language/Groq-model in their
/// catalogs, `customBaseUrl` a string ≤ 2048 JS chars already in canonical
/// `normalizeBaseUrl` form, `customModel` ≤ 256 with no surrounding
/// whitespace. Unknown keys are ignored, as TS destructuring does.
pub fn parse_batch_config_snapshot(raw: &Value) -> Option<BatchConfigSnapshot> {
    let record = raw.as_object()?;
    let json = serde_json::to_string(raw).ok()?;
    const UNRESERVED: &[u8] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_.!~*'()";
    let encoded_len: usize = json
        .bytes()
        .map(|b| if UNRESERVED.contains(&b) { 1 } else { 3 })
        .sum();
    if encoded_len > 8192 {
        return None;
    }
    let engine = DictationEngine::from_id(record.get("engine")?.as_str()?)?;
    let language = record.get("language")?.as_str()?;
    if !is_dictation_language(language) {
        return None;
    }
    let groq_model = record.get("groqModel")?.as_str()?;
    if !is_groq_dictation_model(groq_model) {
        return None;
    }
    let custom_base_url = record.get("customBaseUrl")?.as_str()?;
    if js_len(custom_base_url) > 2048 || normalize_base_url(custom_base_url) != custom_base_url {
        return None;
    }
    let custom_model = record.get("customModel")?.as_str()?;
    if js_len(custom_model) > 256 || js_trim(custom_model) != custom_model {
        return None;
    }
    Some(BatchConfigSnapshot {
        engine,
        language: language.to_string(),
        custom_base_url: custom_base_url.to_string(),
        custom_model: custom_model.to_string(),
        groq_model: groq_model.to_string(),
    })
}

/// TS `stillCurrent` (`batch-stt.ts:33-39`): the snapshot still matches the
/// live resolved settings on every field the engine reads — engine always,
/// language unless parakeet, the Groq model only for groq, the custom
/// URL+model only for custom. The current engine is the *resolved* one:
/// factory `deepgram` when no valid engine is saved (TS
/// `FACTORY_SETTINGS.dictation`, settings.ts:607).
fn still_current(app: &App, config: &BatchConfigSnapshot) -> bool {
    let current = app.inner.settings.load().unwrap_or_default().dictation();
    let current_engine = current.engine.unwrap_or(DictationEngine::Deepgram);
    config.engine == current_engine
        && (config.engine == DictationEngine::Parakeet || config.language == current.language)
        && (config.engine != DictationEngine::Groq || config.groq_model == current.groq_model)
        && (config.engine != DictationEngine::Custom
            || (config.custom_base_url == current.custom_base_url
                && config.custom_model == current.custom_model))
}

/// One multipart transcription upload. Production is
/// [`ReqwestBatchFetch`]; tests stub [`BatchFetch`] and inspect this value.
#[derive(Debug, Clone, PartialEq)]
pub struct BatchUpload {
    pub url: String,
    /// Full `Authorization` header value (`Bearer <key>`), when a key rides.
    pub authorization: Option<String>,
    /// The complete `audio/wav` payload (server-generated header + PCM).
    pub wav: Vec<u8>,
    pub model: String,
    /// ISO language hint, present only when the saved language has one.
    pub language: Option<String>,
}

/// One upstream HTTP outcome: status + raw body bytes (already capped by
/// the production transport; the service re-checks the caps).
#[derive(Debug, Clone, PartialEq)]
pub struct BatchFetchResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Transport-level failure of the upload itself (no HTTP response).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchFetchError {
    /// The 300 s request timeout elapsed (TS signal timeout -> 504).
    Timeout,
    /// A successful body exceeded the 1 MiB response cap mid-stream.
    BodyTooLarge,
    /// Any other transport failure (TS's catch-all -> generic 502).
    Transport(String),
}

impl std::fmt::Display for BatchFetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BatchFetchError::Timeout => f.write_str("transcription timed out"),
            BatchFetchError::BodyTooLarge => f.write_str("transcription response too large"),
            BatchFetchError::Transport(e) => f.write_str(e),
        }
    }
}

impl std::error::Error for BatchFetchError {}

/// The multipart POST seam (same shape as `crate::search::WebFetch`).
/// TS: the route's injected `deps.fetchFn` (`batch-stt.ts:132,174-178`):
/// POST with `redirect: "error"`, no caching, the dictation signal +
/// 300 s timeout.
#[async_trait]
pub trait BatchFetch: Send + Sync {
    async fn post_transcription(
        &self,
        upload: BatchUpload,
    ) -> Result<BatchFetchResponse, BatchFetchError>;
}

/// Production upload: reqwest multipart POST, redirects never followed
/// (a 3xx surfaces as a non-ok status), 300 s timeout, and the response
/// body streamed under the TS caps — success bodies abort past 1 MiB;
/// error bodies are truncated at the 16 KiB diagnostic cap.
#[derive(Debug, Default)]
pub struct ReqwestBatchFetch {
    client: Option<reqwest::Client>,
}

impl ReqwestBatchFetch {
    pub fn new() -> Self {
        Self::default()
    }

    fn client(&self) -> reqwest::Client {
        self.client.clone().unwrap_or_else(|| {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(BATCH_TIMEOUT)
                .build()
                .unwrap_or_default()
        })
    }
}

#[async_trait]
impl BatchFetch for ReqwestBatchFetch {
    async fn post_transcription(
        &self,
        upload: BatchUpload,
    ) -> Result<BatchFetchResponse, BatchFetchError> {
        let file = reqwest::multipart::Part::bytes(upload.wav)
            .file_name("dictation.wav")
            .mime_str("audio/wav")
            .map_err(|e| BatchFetchError::Transport(e.to_string()))?;
        let mut form = reqwest::multipart::Form::new()
            .part("file", file)
            .text("model", upload.model.clone())
            .text("response_format", "json");
        if let Some(language) = &upload.language {
            form = form.text("language", language.clone());
        }
        let mut request = self.client().post(&upload.url).multipart(form);
        if let Some(authorization) = &upload.authorization {
            let value = reqwest::header::HeaderValue::from_str(authorization)
                .map_err(|e| BatchFetchError::Transport(e.to_string()))?;
            request = request.header(reqwest::header::AUTHORIZATION, value);
        }
        let mut resp = request.send().await.map_err(|e| {
            if e.is_timeout() {
                BatchFetchError::Timeout
            } else {
                BatchFetchError::Transport(e.to_string())
            }
        })?;
        let status = resp.status().as_u16();
        let ok = (200..300).contains(&status);
        let mut body: Vec<u8> = Vec::new();
        loop {
            let Some(chunk) = resp.chunk().await.map_err(|e| {
                if e.is_timeout() {
                    BatchFetchError::Timeout
                } else {
                    BatchFetchError::Transport(e.to_string())
                }
            })?
            else {
                break;
            };
            body.extend_from_slice(&chunk);
            if ok && body.len() > BATCH_RESPONSE_LIMIT {
                return Err(BatchFetchError::BodyTooLarge);
            }
            if !ok && body.len() > OPENAI_ERROR_LIMIT {
                body.truncate(OPENAI_ERROR_LIMIT);
                break;
            }
        }
        Ok(BatchFetchResponse { status, body })
    }
}

/// On-device (Parakeet) transcription seam. TS: `deps.local`
/// (`batch-stt.ts:132,158`), the worker-backed `transcribeParakeet`.
/// Receives the decoded s16 samples (the worker's `pcm16ToFloat32` domain
/// starts from these exact values).
#[async_trait]
pub trait LocalTranscriber: Send + Sync {
    async fn transcribe(&self, pcm: &[i16]) -> Result<String, SttError>;
}

/// Honestly-unavailable local transcriber with the TS model-missing
/// message — never a silent cloud substitution. Retained for tests;
/// production uses the App-owned `LocalSttService` (STT4b).
#[derive(Debug, Default)]
pub struct UnavailableLocalTranscriber;

#[async_trait]
impl LocalTranscriber for UnavailableLocalTranscriber {
    async fn transcribe(&self, _pcm: &[i16]) -> Result<String, SttError> {
        Err(SttError::http(502, PARAKEET_UNAVAILABLE_MESSAGE))
    }
}

/// Injected dependencies for [`transcribe_batch`]. Production:
/// [`BatchDeps::production`]; tests stub both seams.
pub struct BatchDeps {
    pub fetch: Arc<dyn BatchFetch>,
    pub local: Arc<dyn LocalTranscriber>,
}

impl BatchDeps {
    pub fn new(fetch: Arc<dyn BatchFetch>, local: Arc<dyn LocalTranscriber>) -> Self {
        Self { fetch, local }
    }

    /// Production deps: reqwest upload + the caller's on-device
    /// `LocalTranscriber` (the App-owned `LocalSttService`, STT4b —
    /// one production call site, `App::transcribe_batch`).
    pub fn production(local: Arc<dyn LocalTranscriber>) -> Self {
        Self {
            fetch: Arc::new(ReqwestBatchFetch::new()),
            local,
        }
    }
}

fn generic_batch_failure() -> SttError {
    SttError::http(502, GENERIC_TRANSCRIPTION_FAILURE)
}

/// Extract `error.code` / `error.type` from an OpenAI diagnostic body.
/// Malformed bodies yield `(None, None)` (TS's try/catch in
/// `openAITranscriptionError`, batch-stt.ts:85-94).
fn openai_error_codes(body: &[u8]) -> (Option<String>, Option<String>) {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return (None, None);
    };
    let code = value
        .pointer("/error/code")
        .and_then(Value::as_str)
        .map(str::to_string);
    let ty = value
        .pointer("/error/type")
        .and_then(Value::as_str)
        .map(str::to_string);
    (code, ty)
}

/// The batch transcription service. TS: `batchTranscriptionPost`
/// (`batch-stt.ts:132-194`) minus the HTTP envelope (guard/content-type
/// are adapter concerns): unknown/deepgram route engine -> 404; snapshot
/// mismatch -> 400 "Invalid recording settings."; stale snapshot -> 409
/// (checked at admission *and* again immediately before routing, as TS
/// rechecks after the upload yields); unconfigured custom -> 503; body
/// over the ten-minute cap -> 413; empty/odd -> 400 "Invalid PCM audio.";
/// then per-engine routing with the TS error taxonomy.
pub async fn transcribe_batch(
    app: &App,
    route_engine: DictationEngine,
    config: &BatchConfigSnapshot,
    pcm: Vec<u8>,
    deps: &BatchDeps,
) -> Result<String, SttError> {
    if route_engine == DictationEngine::Deepgram {
        return Err(SttError::http(404, "Unknown batch dictation engine."));
    }
    if config.engine != route_engine {
        return Err(SttError::invalid("Invalid recording settings."));
    }
    if !still_current(app, config) {
        return Err(SttError::http(409, STALE_MESSAGE));
    }
    if route_engine == DictationEngine::Custom
        && (config.custom_base_url.is_empty() || config.custom_model.is_empty())
    {
        return Err(SttError::http(
            503,
            "Configure the custom transcription server and model in Settings first.",
        ));
    }
    if pcm.len() > DICTATION_MAX_PCM_BYTES {
        return Err(SttError::http(
            413,
            "Recording exceeds the ten-minute limit.",
        ));
    }
    if pcm.is_empty() || !pcm.len().is_multiple_of(2) {
        return Err(SttError::invalid("Invalid PCM audio."));
    }
    // Reconfirm immediately before routing/credentials (TS :151-153).
    if !still_current(app, config) {
        return Err(SttError::http(409, STALE_MESSAGE));
    }

    if route_engine == DictationEngine::Parakeet {
        let samples: Vec<i16> = pcm
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect();
        return deps.local.transcribe(&samples).await;
    }

    let label = match route_engine {
        DictationEngine::Openai => "OpenAI",
        DictationEngine::Groq => "Groq",
        _ => "Custom transcription server",
    };
    let key = match route_engine {
        DictationEngine::Custom => custom_stt_key(app, &config.custom_base_url),
        DictationEngine::Openai => key_value(app, "OPENAI_API_KEY"),
        DictationEngine::Groq => key_value(app, "GROQ_API_KEY"),
        _ => unreachable!("parakeet returned above; deepgram refused at entry"),
    };
    if route_engine != DictationEngine::Custom
        && key.as_deref().is_none_or(|k| js_trim(k).is_empty())
    {
        return Err(SttError::http(
            503,
            format!("{label} dictation needs an API key in Settings."),
        ));
    }
    let endpoint = match route_engine {
        DictationEngine::Openai => "https://api.openai.com/v1/audio/transcriptions".to_string(),
        DictationEngine::Groq => "https://api.groq.com/openai/v1/audio/transcriptions".to_string(),
        _ => format!("{}/audio/transcriptions", config.custom_base_url),
    };
    let model = match route_engine {
        DictationEngine::Openai => "gpt-transcribe".to_string(),
        DictationEngine::Groq => config.groq_model.clone(),
        _ => config.custom_model.clone(),
    };
    let upload = BatchUpload {
        url: endpoint,
        authorization: key
            .filter(|k| !k.is_empty())
            .map(|k| format!("Bearer {}", js_trim(&k))),
        wav: wav_bytes(&pcm),
        model,
        language: batch_dictation_language_hint(&config.language).map(|(hint, _)| hint),
    };
    let upstream = deps
        .fetch
        .post_transcription(upload)
        .await
        .map_err(|e| match e {
            BatchFetchError::Timeout => SttError::http(504, "Transcription timed out."),
            BatchFetchError::BodyTooLarge | BatchFetchError::Transport(_) => {
                generic_batch_failure()
            }
        })?;
    if !(200..300).contains(&upstream.status) {
        if route_engine == DictationEngine::Openai && matches!(upstream.status, 403 | 404 | 429) {
            let (code, ty) = if upstream.body.len() > OPENAI_ERROR_LIMIT {
                (None, None)
            } else {
                openai_error_codes(&upstream.body)
            };
            return Err(SttError::http(
                502,
                openai_error_guidance(upstream.status, code.as_deref(), ty.as_deref()),
            ));
        }
        return Err(SttError::http(
            502,
            format!("{label} transcription failed ({}).", upstream.status),
        ));
    }
    if upstream.body.len() > BATCH_RESPONSE_LIMIT {
        return Err(generic_batch_failure());
    }
    // TS: JSON.parse throws into the catch-all (generic 502); a parsed body
    // whose `text` is not a string gets the labelled invalid message.
    let result: Value =
        serde_json::from_slice(&upstream.body).map_err(|_| generic_batch_failure())?;
    match result.get("text").and_then(Value::as_str) {
        Some(text) => Ok(text.to_string()),
        None => Err(SttError::http(
            502,
            format!("{label} returned an invalid transcription."),
        )),
    }
}

/// The `App::transcribe_batch` body: route-engine id + raw snapshot value
/// in, service out. Validation order mirrors `batchTranscriptionPost`:
/// unknown/deepgram engine -> 404; unparseable snapshot -> 400
/// "Invalid recording settings."; then the service re-checks the
/// snapshot-vs-route match (also 400) before the stale checks.
pub async fn transcribe_batch_app(
    app: &App,
    engine_id: &str,
    config_snapshot: &Value,
    pcm: Vec<u8>,
    deps: &BatchDeps,
) -> Result<String, SttError> {
    let Some(route_engine) =
        DictationEngine::from_id(engine_id).filter(|e| *e != DictationEngine::Deepgram)
    else {
        return Err(SttError::http(404, "Unknown batch dictation engine."));
    };
    let Some(config) = parse_batch_config_snapshot(config_snapshot) else {
        return Err(SttError::invalid("Invalid recording settings."));
    };
    transcribe_batch(app, route_engine, &config, pcm, deps).await
}

// ─── Deepgram streaming driver ──────────────────────────────────────────────
//
// TS: `deepgramSession` (`components/dictation-engines.ts:72-152`) hosted
// here because the socket, the token mint and the warm cache are server
// concerns in Rust (the GPUI recorder in STT3 is the client). One driver
// task owns the socket, the finals assembler and the command channel:
// frames queue (256, drop-oldest) until the socket opens after the
// mic-live `start()`, finals assemble on the way, `finish()` sends
// CloseStream with the 3 s safety settle, an abnormal close reconnects
// exactly once on a fresh token, and cancel resolves "" discarding text.

/// TS: the pre-open queue cap (`dictation-engines.ts:141`): pending frames
/// beyond 256 drop the oldest.
pub const DEEPGRAM_QUEUE_CAP: usize = 256;
/// TS: the 3000 ms safety settle after CloseStream (`:101`).
pub const DEEPGRAM_CLOSE_SETTLE: Duration = Duration::from_millis(3000);
/// TS: the 10 s finish-before-open timeout (`:148`).
pub const DEEPGRAM_OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// TS: `DICTATION_KEYLESS` (`dictation-engines.ts:6`): the setup message
/// when no Deepgram key exists (surfaced instead of the mint's 503 text).
pub const DICTATION_KEYLESS: &str = "Dictation needs a Deepgram key";

/// One socket read. `Closed(code)` carries the WS close code (1000 is the
/// normal settle; anything else is abnormal and may reconnect) — TS's
/// `close` event code (`dictation-engines.ts:125-132`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeepgramRecv {
    Message(String),
    Closed(u16),
}

/// One Deepgram listen socket. Production: [`TungsteniteDeepgramSocket`];
/// tests inject a scripted fake.
#[async_trait]
pub trait DeepgramConn: Send {
    async fn send_text(&mut self, text: &str) -> Result<(), String>;
    async fn send_binary(&mut self, data: &[u8]) -> Result<(), String>;
    async fn recv(&mut self) -> Option<Result<DeepgramRecv, String>>;
    async fn close(&mut self);
}

/// Connects listen sockets with a short-lived bearer token. TS: `new
/// WebSocket(deepgramListenUrl(language), ["bearer", jwt])`
/// (`dictation-engines.ts:106`).
#[async_trait]
pub trait DeepgramSocket: Send + Sync {
    async fn connect(&self, url: &str, token: &str) -> Result<Box<dyn DeepgramConn>, String>;
}

/// Production socket factory: tokio-tungstenite with the subprotocol list
/// `["bearer", token]` (the handshake sends
/// `Sec-WebSocket-Protocol: bearer, <token>`, exactly as the browser
/// `WebSocket` constructor does).
#[derive(Debug, Default)]
pub struct TungsteniteDeepgramSocket;

impl TungsteniteDeepgramSocket {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl DeepgramSocket for TungsteniteDeepgramSocket {
    async fn connect(&self, url: &str, token: &str) -> Result<Box<dyn DeepgramConn>, String> {
        use tokio_tungstenite::tungstenite::client::ClientRequestBuilder;
        use tokio_tungstenite::tungstenite::http::Uri;

        let uri: Uri = url
            .parse()
            .map_err(|e: tokio_tungstenite::tungstenite::http::uri::InvalidUri| e.to_string())?;
        let request = ClientRequestBuilder::new(uri)
            .with_sub_protocol("bearer")
            .with_sub_protocol(token);
        let (ws, _response) = tokio_tungstenite::connect_async(request)
            .await
            .map_err(|e| e.to_string())?;
        Ok(Box::new(TungsteniteDeepgramConn { ws }))
    }
}

struct TungsteniteDeepgramConn {
    ws: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
}

#[async_trait]
impl DeepgramConn for TungsteniteDeepgramConn {
    async fn send_text(&mut self, text: &str) -> Result<(), String> {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message;

        self.ws
            .send(Message::Text(text.to_string().into()))
            .await
            .map_err(|e| e.to_string())
    }

    async fn send_binary(&mut self, data: &[u8]) -> Result<(), String> {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message;

        self.ws
            .send(Message::Binary(data.to_vec().into()))
            .await
            .map_err(|e| e.to_string())
    }

    async fn recv(&mut self) -> Option<Result<DeepgramRecv, String>> {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;

        loop {
            match self.ws.next().await {
                Some(Ok(Message::Text(text))) => {
                    return Some(Ok(DeepgramRecv::Message(text.to_string())));
                }
                Some(Ok(Message::Ping(data))) => {
                    let _ = self.ws.send(Message::Pong(data)).await;
                }
                Some(Ok(Message::Binary(_))) => {}
                Some(Ok(Message::Close(frame))) => {
                    let code = frame.map(|f| u16::from(f.code)).unwrap_or(1005);
                    return Some(Ok(DeepgramRecv::Closed(code)));
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => return Some(Err(e.to_string())),
                None => return Some(Ok(DeepgramRecv::Closed(1006))),
            }
        }
    }

    async fn close(&mut self) {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message;

        let _ = self.ws.send(Message::Close(None)).await;
        let _ = self.ws.close(None).await;
    }
}

/// Token source for the driver. `fresh = false` is the warm path (the
/// session-creation mint, TS `warmTokens.mint()`); `fresh = true` bypasses
/// the warm cache (the reconnect mint, TS `mintFreshToken()`).
#[async_trait]
pub trait DeepgramMint: Send + Sync {
    async fn mint(&self, fresh: bool) -> Result<String, String>;
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The App-backed mint: the STT1 token route (`App::mint_deepgram_token`,
/// grant seam included) behind the lh-core `WarmMinter` single-flight +
/// TTL cache. A missing key surfaces the TS client setup message.
pub struct AppDeepgramMint {
    app: App,
    warm: Arc<Mutex<WarmMinter>>,
}

impl AppDeepgramMint {
    pub fn new(app: App) -> Self {
        Self::with_warm(app, Arc::new(Mutex::new(WarmMinter::new())))
    }

    /// A mint sharing an existing warm-token cache. Production sessions
    /// share the `App`-level cache (`Inner::deepgram_warm`, STT3b/D64) so
    /// the token survives across recordings within its 3 min TTL (TS:
    /// module-level `warmTokens`, `dictation-engines.ts:41`); the
    /// per-session [`Self::new`] cache died with each session.
    pub fn with_warm(app: App, warm: Arc<Mutex<WarmMinter>>) -> Self {
        Self { app, warm }
    }

    /// The `App`-persistent mint: shares this app's warm cache slot.
    fn for_app(app: &App) -> Self {
        Self::with_warm(app.clone(), app.inner.deepgram_warm.clone())
    }

    async fn mint_remote(&self) -> Result<String, String> {
        self.app.mint_deepgram_token().await.map_err(|e| {
            if matches!(e, SttError::NoDeepgramKey) {
                DICTATION_KEYLESS.to_string()
            } else {
                e.message().to_string()
            }
        })
    }
}

#[async_trait]
impl DeepgramMint for AppDeepgramMint {
    async fn mint(&self, fresh: bool) -> Result<String, String> {
        if fresh {
            return self.mint_remote().await;
        }
        loop {
            let started = now_ms();
            let claimed = {
                let mut warm = self.warm.lock().unwrap();
                if let Some(token) = warm.cached_token(started) {
                    return Ok(token.to_string());
                }
                warm.take_single_flight()
            };
            if !claimed {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
            return match self.mint_remote().await {
                Ok(token) => {
                    self.warm.lock().unwrap().on_mint_ok(token.clone(), started);
                    Ok(token)
                }
                Err(e) => {
                    self.warm.lock().unwrap().on_mint_err();
                    Err(e)
                }
            };
        }
    }
}

/// Everything one Deepgram session needs, injected for tests.
pub struct DeepgramSessionConfig {
    pub language: String,
    pub socket: Arc<dyn DeepgramSocket>,
    pub mint: Arc<dyn DeepgramMint>,
    /// Pre-open queue cap in frames (TS 256).
    pub queue_cap: usize,
    /// Safety settle after CloseStream (TS 3000 ms).
    pub close_settle: Duration,
    /// Finish-before-open timeout (TS 10 s).
    pub open_timeout: Duration,
    /// Fired once per successful open when not stopping (TS `events.ready`).
    pub on_ready: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl DeepgramSessionConfig {
    pub fn new(
        language: impl Into<String>,
        socket: Arc<dyn DeepgramSocket>,
        mint: Arc<dyn DeepgramMint>,
    ) -> Self {
        Self {
            language: language.into(),
            socket,
            mint,
            queue_cap: DEEPGRAM_QUEUE_CAP,
            close_settle: DEEPGRAM_CLOSE_SETTLE,
            open_timeout: DEEPGRAM_OPEN_TIMEOUT,
            on_ready: None,
        }
    }
}

enum DeepgramCmd {
    Start,
    Push(Vec<u8>),
    Finish,
    Cancel,
}

/// The recorder-facing handle for one Deepgram run. `start()` is the
/// mic-live signal (the socket connects only then); `finish()` awaits the
/// settlement — finalized text, or a [`DictationTransportError`] carrying
/// the finalized words with the failure message; `cancel()` discards.
pub struct DeepgramSessionHandle {
    cmd_tx: mpsc::UnboundedSender<DeepgramCmd>,
    result: Arc<Mutex<Option<Result<String, DictationTransportError>>>>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

type ConnectFut = Pin<Box<dyn Future<Output = Result<Box<dyn DeepgramConn>, String>> + Send>>;
type MintFut = Pin<Box<dyn Future<Output = Result<String, String>> + Send>>;

struct DeepgramDriver {
    assembler: FinalsAssembler,
    pending: VecDeque<Vec<u8>>,
    conn: Option<Box<dyn DeepgramConn>>,
    stopping: bool,
    ended: bool,
    want_connect: bool,
    reconnects: u32,
    safety_deadline: Option<Instant>,
    open_deadline: Option<Instant>,
    language: String,
    socket: Arc<dyn DeepgramSocket>,
    mint: Arc<dyn DeepgramMint>,
    queue_cap: usize,
    close_settle: Duration,
    open_timeout: Duration,
    on_ready: Option<Arc<dyn Fn() + Send + Sync>>,
    result: Arc<Mutex<Option<Result<String, DictationTransportError>>>>,
}

impl DeepgramDriver {
    fn url(&self) -> String {
        deepgram_listen_url(&self.language)
    }

    async fn finish_with(&mut self, value: Result<String, DictationTransportError>) {
        if self.ended {
            return;
        }
        self.ended = true;
        *self.result.lock().unwrap() = Some(value);
        if let Some(mut conn) = self.conn.take() {
            let _ = tokio::time::timeout(Duration::from_secs(1), conn.close()).await;
        }
    }

    async fn settle_ok(&mut self) {
        let text = self.assembler.text();
        self.finish_with(Ok(text)).await;
    }

    async fn settle_err(&mut self, message: &str) {
        let error = DictationTransportError::new(self.assembler.text(), message.to_string());
        self.finish_with(Err(error)).await;
    }

    async fn settle_cancelled(&mut self) {
        self.finish_with(Ok(String::new())).await;
    }

    async fn close_stream(&mut self) {
        let sent = match self.conn.as_mut() {
            Some(conn) => conn.send_text("{\"type\":\"CloseStream\"}").await,
            None => return,
        };
        if sent.is_err() {
            self.settle_err("Deepgram connection lost").await;
            return;
        }
        self.safety_deadline = Some(Instant::now() + self.close_settle);
        self.open_deadline = None;
    }

    /// Flush queued frames in order. `false` = settled with an error.
    async fn flush_pending(&mut self) -> bool {
        while let Some(frame) = self.pending.pop_front() {
            let sent = match self.conn.as_mut() {
                Some(conn) => conn.send_binary(&frame).await,
                None => Ok(()),
            };
            if sent.is_err() {
                self.settle_err("Deepgram connection lost").await;
                return false;
            }
        }
        true
    }

    async fn handle_cmd(&mut self, cmd: DeepgramCmd) {
        match cmd {
            DeepgramCmd::Start => {
                self.want_connect = true;
            }
            DeepgramCmd::Push(frame) => {
                if self.ended || self.stopping {
                    return;
                }
                if self.conn.is_some() {
                    let sent = self.conn.as_mut().unwrap().send_binary(&frame).await;
                    if sent.is_err() {
                        self.settle_err("Deepgram connection lost").await;
                    }
                } else {
                    self.pending.push_back(frame);
                    if self.pending.len() > self.queue_cap {
                        self.pending.pop_front();
                    }
                }
            }
            DeepgramCmd::Finish => {
                if self.ended || self.stopping {
                    return;
                }
                self.stopping = true;
                if self.conn.is_some() {
                    self.close_stream().await;
                } else if self.pending.is_empty() {
                    self.settle_ok().await;
                } else {
                    self.open_deadline = Some(Instant::now() + self.open_timeout);
                }
            }
            DeepgramCmd::Cancel => {
                self.settle_cancelled().await;
            }
        }
    }
}

async fn run_deepgram_driver(
    mut st: DeepgramDriver,
    mut cmd_rx: mpsc::UnboundedReceiver<DeepgramCmd>,
    token_rx: oneshot::Receiver<Result<String, String>>,
) {
    let mut token_rx = Some(token_rx);
    let mut token_result: Option<Result<String, String>> = None;
    let mut connect_fut: Option<ConnectFut> = None;
    let mut remint_fut: Option<MintFut> = None;

    loop {
        if st.ended {
            break;
        }
        let now = Instant::now();
        if st.safety_deadline.is_some_and(|d| now >= d) {
            st.settle_ok().await;
            break;
        }
        if st.open_deadline.is_some_and(|d| now >= d) {
            st.settle_err("Deepgram connection timed out").await;
            break;
        }
        if st.want_connect && st.conn.is_none() && connect_fut.is_none() && remint_fut.is_none() {
            if let Some(result) = token_result.take() {
                match result {
                    Ok(token) => {
                        let socket = st.socket.clone();
                        let url = st.url();
                        connect_fut =
                            Some(Box::pin(async move { socket.connect(&url, &token).await }));
                    }
                    Err(message) => {
                        st.settle_err(&message).await;
                        break;
                    }
                }
            }
        }
        let deadline = [st.safety_deadline, st.open_deadline]
            .into_iter()
            .flatten()
            .min();
        let sleep_dur = deadline.map(|d| d.saturating_duration_since(Instant::now()));

        tokio::select! {
            biased;
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(cmd) => st.handle_cmd(cmd).await,
                    None => st.settle_cancelled().await,
                }
            }
            tok = async {
                match token_rx.as_mut() {
                    Some(rx) => rx.await,
                    None => std::future::pending().await,
                }
            }, if token_rx.is_some() => {
                token_result = Some(tok.unwrap_or_else(|_| Err("Deepgram token mint failed".to_string())));
                token_rx = None;
            }
            res = async {
                match connect_fut.as_mut() {
                    Some(fut) => fut.await,
                    None => std::future::pending().await,
                }
            }, if connect_fut.is_some() => {
                connect_fut = None;
                match res {
                    Ok(conn) => {
                        st.conn = Some(conn);
                        st.open_deadline = None;
                        if st.flush_pending().await {
                            if st.stopping {
                                st.close_stream().await;
                            } else if let Some(ready) = &st.on_ready {
                                ready();
                            }
                        }
                    }
                    Err(_) => st.settle_err("Could not connect to Deepgram").await,
                }
            }
            res = async {
                match remint_fut.as_mut() {
                    Some(fut) => fut.await,
                    None => std::future::pending().await,
                }
            }, if remint_fut.is_some() => {
                remint_fut = None;
                match res {
                    Ok(token) => {
                        let socket = st.socket.clone();
                        let url = st.url();
                        connect_fut = Some(Box::pin(async move { socket.connect(&url, &token).await }));
                    }
                    Err(_) => st.settle_err("Deepgram reconnect failed").await,
                }
            }
            recv = async {
                match st.conn.as_mut() {
                    Some(conn) => conn.recv().await,
                    None => std::future::pending().await,
                }
            }, if st.conn.is_some() => {
                match recv {
                    Some(Ok(DeepgramRecv::Message(text))) => {
                        if let Ok(msg) = serde_json::from_str::<Value>(&text) {
                            st.assembler.push(&msg);
                        }
                    }
                    Some(Ok(DeepgramRecv::Closed(code))) => {
                        st.conn = None;
                        if code == 1000 {
                            st.settle_ok().await;
                        } else if !st.stopping && st.reconnects < 1 {
                            st.reconnects += 1;
                            let mint = st.mint.clone();
                            remint_fut = Some(Box::pin(async move { mint.mint(true).await }));
                        } else {
                            let message = format!("Deepgram connection lost ({code})");
                            st.settle_err(&message).await;
                        }
                    }
                    Some(Err(_)) | None => {
                        st.conn = None;
                        if !st.stopping && st.reconnects < 1 {
                            st.reconnects += 1;
                            let mint = st.mint.clone();
                            remint_fut = Some(Box::pin(async move { mint.mint(true).await }));
                        } else {
                            st.settle_err("Deepgram connection lost (1006)").await;
                        }
                    }
                }
            }
            _ = tokio::time::sleep(sleep_dur.unwrap_or(Duration::from_secs(3600))), if sleep_dur.is_some() => {}
        }
    }
}

impl DeepgramSessionHandle {
    /// Spawn the driver (and kick the warm token mint concurrently, as TS
    /// mints at session creation `dictation-engines.ts:202` — the socket
    /// itself opens only on [`Self::start`]). Requires a Tokio runtime.
    pub fn spawn(config: DeepgramSessionConfig) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let result: Arc<Mutex<Option<Result<String, DictationTransportError>>>> =
            Arc::new(Mutex::new(None));
        let (token_tx, token_rx) = oneshot::channel();
        let mint = config.mint.clone();
        tokio::spawn(async move {
            let minted = mint.mint(false).await;
            let _ = token_tx.send(minted);
        });
        let driver = DeepgramDriver {
            assembler: FinalsAssembler::new(),
            pending: VecDeque::new(),
            conn: None,
            stopping: false,
            ended: false,
            want_connect: false,
            reconnects: 0,
            safety_deadline: None,
            open_deadline: None,
            language: config.language,
            socket: config.socket,
            mint: config.mint,
            queue_cap: config.queue_cap,
            close_settle: config.close_settle,
            open_timeout: config.open_timeout,
            on_ready: config.on_ready,
            result: result.clone(),
        };
        let task = tokio::spawn(run_deepgram_driver(driver, cmd_rx, token_rx));
        Self {
            cmd_tx,
            result,
            task: Mutex::new(Some(task)),
        }
    }

    /// The mic-live signal: connect the socket (TS `session.connect()`).
    pub async fn start(&self) {
        let _ = self.cmd_tx.send(DeepgramCmd::Start);
    }

    /// Queue/send one PCM frame (TS `session.push`): pre-open frames queue
    /// (256, drop-oldest); frames after finish/cancel are ignored.
    pub fn push_pcm(&self, frame: Vec<u8>) {
        let _ = self.cmd_tx.send(DeepgramCmd::Push(frame));
    }

    /// Discard the run: the settlement is `Ok("")` and no text is delivered
    /// (TS `session.cancel()` resolving `""`).
    pub fn cancel(&self) {
        let _ = self.cmd_tx.send(DeepgramCmd::Cancel);
    }

    /// Stop and await the settlement. Idempotent: a second call returns
    /// the same settled value. A transport failure arrives as
    /// [`DictationTransportError`] with the finalized transcript attached.
    pub async fn finish(&mut self) -> Result<String, DictationTransportError> {
        if let Some(settled) = self.result.lock().unwrap().clone() {
            return settled;
        }
        let _ = self.cmd_tx.send(DeepgramCmd::Finish);
        let task = self.task.lock().unwrap().take();
        if let Some(task) = task {
            let _ = task.await;
        }
        self.result
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| Err(DictationTransportError::new("", "Deepgram connection lost")))
    }
}

/// Open a Deepgram streaming session for the saved dictation language with
/// production socket + App mint. TS: `startDictationSession`'s deepgram
/// arm (`dictation-engines.ts:200-205`), server-hosted.
pub fn start_deepgram_session(app: &App) -> Result<DeepgramSessionHandle, SttError> {
    let language = app
        .inner
        .settings
        .load()
        .unwrap_or_default()
        .dictation()
        .language;
    let config = DeepgramSessionConfig::new(
        language,
        Arc::new(TungsteniteDeepgramSocket::new()),
        Arc::new(AppDeepgramMint::for_app(app)),
    );
    Ok(DeepgramSessionHandle::spawn(config))
}

/// Refresh the shared warm Deepgram token in the background (TS
/// `warmDeepgram()`, `dictation-engines.ts:42`: drop the cache and mint
/// again, swallowing failure). The recorder calls this after a Deepgram
/// run settles (`dictation.tsx:212`) so the next recording's spawn mint
/// hits the cache; it is also safe to call any time — a mint already in
/// flight is single-flighted by the shared `WarmMinter`.
pub async fn warm_deepgram_token(app: &App) {
    let mint = AppDeepgramMint::for_app(app);
    mint.warm.lock().unwrap().refresh();
    let _ = mint.mint(false).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, VecDeque};
    use std::sync::Once;

    static ENV_ONCE: Once = Once::new();
    fn ignore_env_keys() {
        ENV_ONCE.call_once(|| {
            std::env::set_var("LH_IGNORE_ENV_KEYS", "1");
        });
    }

    /// Counting grant stub: each remote mint returns a distinct token.
    struct CountingGrant {
        calls: Arc<Mutex<Vec<(String, u64)>>>,
    }

    #[async_trait]
    impl DeepgramGrant for CountingGrant {
        async fn grant(&self, key: &str, ttl_seconds: u64) -> Result<(u16, String), String> {
            let mut calls = self.calls.lock().unwrap();
            calls.push((key.to_string(), ttl_seconds));
            let n = calls.len();
            Ok((200, format!("{{\"access_token\":\"tok{n}\"}}")))
        }
    }

    async fn test_app(grant_calls: Arc<Mutex<Vec<(String, u64)>>>) -> (App, tempfile::TempDir) {
        ignore_env_keys();
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let auth_file = dir.path().join("auth.json");
        std::fs::write(&auth_file, "{}").unwrap();
        let app = App::start(crate::app::AppConfig {
            data_dir,
            auth_file: auth_file.clone(),
            sidecar: lh_pi_client::SidecarConfig::discover(),
            faux_scripts: Some(Arc::new(std::sync::Mutex::new(VecDeque::<
                lh_pi_protocol::FauxScript,
            >::new()))),
            job_faux_scripts: Some(Arc::new(std::sync::Mutex::new(HashMap::new()))),
            enable_compaction: true,
            enable_extraction: true,
            prepare_stages: None,
        })
        .await
        .expect("app start");
        lh_store::AuthStore::new(&auth_file)
            .set("DEEPGRAM_API_KEY", Some("dg-key".to_string()))
            .unwrap();
        app.set_deepgram_grant(Some(Arc::new(CountingGrant { calls: grant_calls })));
        (app, dir)
    }

    // parity: learnharness/components/dictation-engines.ts:7,41-42 — the
    // warm token (3 min TTL) is module/App-level, so a second dictation
    // within the TTL reuses it and an expired entry refetches (STT3b/D64).
    #[tokio::test]
    async fn shared_warm_mint_reuses_within_ttl_and_refetches_after_expiry() {
        let grant_calls = Arc::new(Mutex::new(Vec::new()));
        let (app, _dir) = test_app(grant_calls.clone()).await;
        let warm = app.inner.deepgram_warm.clone();

        let first = AppDeepgramMint::with_warm(app.clone(), warm.clone());
        assert_eq!(first.mint(false).await.unwrap(), "tok1");
        assert_eq!(grant_calls.lock().unwrap().len(), 1);

        // A fresh per-session mint over the shared cache (the next
        // recording) reuses the token without a remote call.
        let second = AppDeepgramMint::with_warm(app.clone(), warm.clone());
        assert_eq!(second.mint(false).await.unwrap(), "tok1");
        assert_eq!(grant_calls.lock().unwrap().len(), 1);

        // Past the TTL the cached entry is stale and the next mint refetches.
        warm.lock().unwrap().token = Some(("tok1".to_string(), now_ms() - 1));
        assert_eq!(second.mint(false).await.unwrap(), "tok2");
        assert_eq!(grant_calls.lock().unwrap().len(), 2);

        // The production session entry point shares the same cache: its
        // spawn-time warm mint reuses tok2 (no third grant call), and a
        // never-started session still settles Ok("").
        let mut handle = start_deepgram_session(&app).expect("session");
        assert_eq!(handle.finish().await, Ok(String::new()));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(grant_calls.lock().unwrap().len(), 2);

        // warm_deepgram_token refreshes (drops + remints) like TS.
        warm_deepgram_token(&app).await;
        assert_eq!(grant_calls.lock().unwrap().len(), 3);
        assert_eq!(
            warm.lock().unwrap().token.as_ref().map(|(t, _)| t.as_str()),
            Some("tok3")
        );
    }
}
