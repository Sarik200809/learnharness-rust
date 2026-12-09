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

use std::fs;
use std::path::Path;

use async_trait::async_trait;
use serde_json::{Map, Value};

use lh_core::custom_provider_auth::{js_trim, normalize_base_url};
use lh_core::dictation::{
    DictationEngine, is_dictation_engine_id, is_dictation_language, is_groq_dictation_model,
};
use lh_core::settings::DictationSettings;
use lh_store::auth::{CustomSttAuth, is_valid_custom_stt_key};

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
