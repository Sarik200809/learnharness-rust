//! Speech-to-text routes: the Deepgram token mint, the endpoint-bound
//! custom-STT credential, the on-device (Parakeet) model status /
//! download / removal faces, and batch transcription. parity:
//! `app/api/stt/token/route.ts`, `app/api/stt/custom-key/route.ts` +
//! `src/server/custom-stt-key.ts`, `app/api/stt/local/route.ts`,
//! `app/api/stt/local/model/route.ts` +
//! `src/server/local-stt/http.ts` + `model.ts`,
//! `app/api/stt/transcribe/[engine]/route.ts` + `src/server/batch-stt.ts`
//! — spec 03 Appendix A (STT rows). All service logic lives in
//! `lh-server` (`App::mint_deepgram_token`, `App::set_custom_stt_key`,
//! `App::parakeet_model_status` / `parakeet_model_download` /
//! `parakeet_model_remove`,
//! `App::transcribe_batch`); these handlers only map envelopes, headers,
//! the bounded bodies, and the in-handler `apiRequestRefusal` law the TS
//! credential/batch routes re-check (the router-level guard has already
//! run in production; the token and local routes check nothing in TS).
//!
//! Modulation notes (deviations to record in `spec/parity-deviations.md`):
//! - The local faces delegate to the real `LocalSttService` (STT4c,
//!   discharging D81): GET is status-only, POST starts the download
//!   fire-and-forget (409 `{"error":"Model removal is in progress"}`
//!   while a removal runs, `http.ts:32`), DELETE awaits removal (500
//!   `{"error":"Could not remove the on-device speech model"}` on
//!   filesystem failure, `http.ts:48`). Parakeet *transcription* runs
//!   through the STT4b worker supervisor (D62 discharged).
//! - Client-abort 499s (`Credential request cancelled.` / `Dictation
//!   cancelled.`) are not shaped: axum/hyper expose no TS-equivalent
//!   `request.signal` at those seams. A batch body that cannot be read
//!   under the cap answers the TS 413 cap message after the service's
//!   pre-read stale/custom checks (TS answers 400 "Could not read
//!   dictation audio." for a non-abort read failure; a dropped client
//!   cannot receive either answer).

use axum::body::{to_bytes, Body};
use axum::extract::{Path, State};
use axum::http::{header, HeaderValue, Request, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use lh_core::custom_provider_auth::normalize_base_url;
use lh_core::dictation::{DictationEngine, DICTATION_MAX_PCM_BYTES};
use lh_server::local_stt::LocalSttStatus;
use lh_server::stt::SttError;
use serde_json::{json, Value};

use crate::guard;
use crate::HttpState;

/// TS `32 * 1024` bounded-JSON limit for the credential mutation
/// (`custom-stt-key.ts:34` over `readBoundedJson`,
/// `custom-provider-body.ts:4-31`).
const CUSTOM_KEY_BODY_LIMIT: usize = 32 * 1024;
const CUSTOM_KEY_TOO_LARGE: &str = "Credential request is too large.";

fn json_response(status: StatusCode, value: Value, no_store: bool) -> Response {
    if no_store {
        (
            status,
            [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
            Json(value),
        )
            .into_response()
    } else {
        (status, Json(value)).into_response()
    }
}

/// The STT `{message}` failure envelope (`failure()` /
/// `custom-stt-key.ts` `response()`), at `status`.
fn message_response(status: StatusCode, message: &str, no_store: bool) -> Response {
    json_response(status, json!({ "message": message }), no_store)
}

/// Map an [`SttError`] onto its TS status + `{message}` envelope.
fn stt_error_response(error: &SttError, no_store: bool) -> Response {
    let status = StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    message_response(status, error.message(), no_store)
}

/// The in-handler `apiRequestRefusal` re-check (`custom-stt-key.ts:24,30`,
/// `batch-stt.ts:133`): `{message: refusal}` at 403, `no-store`.
fn refusal_response(state: &HttpState, req: &Request<Body>) -> Option<Response> {
    guard::api_request_refusal(req, &state.guard)
        .map(|message| message_response(StatusCode::FORBIDDEN, message, true))
}

// ─── GET /api/stt/token ─────────────────────────────────────────────────────

/// `GET /api/stt/token` — parity: `app/api/stt/token/route.ts:29-59`
/// (`{token}` at 200; `{message}` 503 with no key, 502 on any grant
/// failure — the grant-error formatting lives in
/// `lh_server::stt::format_token_grant_error`, D54). No in-handler guard
/// and no `Cache-Control` in TS.
pub async fn get_token(State(state): State<HttpState>) -> Response {
    match state.app.mint_deepgram_token().await {
        Ok(token) => json_response(StatusCode::OK, json!({ "token": token }), false),
        Err(error) => stt_error_response(&error, false),
    }
}

// ─── /api/stt/custom-key ────────────────────────────────────────────────────

fn key_present_response(present: bool) -> Response {
    json_response(StatusCode::OK, json!({ "keyPresent": present }), true)
}

/// `GET /api/stt/custom-key` — parity: `customSttKeyGet`
/// (`custom-stt-key.ts:23-27`): refusal first, then `{keyPresent}` for
/// the credential bound to the currently saved dictation URL.
pub async fn get_custom_key(State(state): State<HttpState>, req: Request<Body>) -> Response {
    if let Some(refusal) = refusal_response(&state, &req) {
        return refusal;
    }
    key_present_response(state.app.custom_stt_key_present())
}

/// Shared PUT/DELETE mutation — parity: `customSttKeyMutation`
/// (`custom-stt-key.ts:29-55`): refusal, `application/json` only (415),
/// 32 KiB bounded JSON (413 / `Invalid JSON.` 400 / non-object 400),
/// then the service's binding law (409 URL not saved, 400 bad key, 500
/// save failure) and a `{keyPresent}` re-read against the normalized
/// URL the body named (TS `:49`, `customSttKey(normalized)`).
async fn custom_key_mutation(state: &HttpState, req: Request<Body>, is_put: bool) -> Response {
    if let Some(refusal) = refusal_response(state, &req) {
        return refusal;
    }
    let content_type_ok = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/json")
        });
    if !content_type_ok {
        return message_response(StatusCode::UNSUPPORTED_MEDIA_TYPE, "Expected JSON.", true);
    }
    // `readBoundedJson` (custom-provider-body.ts:5-8,21-27): an announced
    // length over the cap refuses before the body is read; streamed bytes
    // over the cap refuse mid-read. Here the streamed read is capped at
    // limit+1 so an over-cap body never buffers whole.
    let declared_len = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<usize>().ok());
    if declared_len.is_some_and(|n| n > CUSTOM_KEY_BODY_LIMIT) {
        return message_response(StatusCode::PAYLOAD_TOO_LARGE, CUSTOM_KEY_TOO_LARGE, true);
    }
    let (_parts, body) = req.into_parts();
    let bytes = match to_bytes(body, CUSTOM_KEY_BODY_LIMIT + 1).await {
        Ok(bytes) if bytes.len() <= CUSTOM_KEY_BODY_LIMIT => bytes,
        // Over the streamed cap (or an unreadable body — the client is
        // gone either way; TS's aborted arm is the unshaped 499).
        _ => return message_response(StatusCode::PAYLOAD_TOO_LARGE, CUSTOM_KEY_TOO_LARGE, true),
    };
    let value: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => {
            return message_response(StatusCode::BAD_REQUEST, "Invalid JSON.", true);
        }
    };
    let Some(obj) = value.as_object() else {
        return message_response(StatusCode::BAD_REQUEST, "Invalid credential request.", true);
    };
    let base_url = obj.get("baseUrl").and_then(Value::as_str).unwrap_or("");
    let normalized = normalize_base_url(base_url);
    let key = if is_put {
        Some(obj.get("key").and_then(Value::as_str).unwrap_or(""))
    } else {
        None
    };
    match state.app.set_custom_stt_key(base_url, key) {
        Ok(()) => {
            let present = lh_server::stt::custom_stt_key(&state.app, &normalized).is_some();
            key_present_response(present)
        }
        Err(error) => stt_error_response(&error, true),
    }
}

/// `PUT /api/stt/custom-key` — parity: `customSttKeyMutation` PUT arm
/// (`custom-stt-key.ts:42-45`).
pub async fn put_custom_key(State(state): State<HttpState>, req: Request<Body>) -> Response {
    custom_key_mutation(&state, req, true).await
}

/// `DELETE /api/stt/custom-key` — parity: `customSttKeyMutation` DELETE
/// arm (`custom-stt-key.ts:46-47`); the JSON body naming the bound URL
/// is required exactly as in TS.
pub async fn delete_custom_key(State(state): State<HttpState>, req: Request<Body>) -> Response {
    custom_key_mutation(&state, req, false).await
}

// ─── /api/stt/local + /api/stt/local/model ──────────────────────────────────

/// A `200 {"model": …}` status echo at `no-store` — parity:
/// `localSttStatusResponse` (`http.ts:25-28`). The typed serializer owns
/// the key order (state, receivedBytes while downloading, totalBytes,
/// error for a failed missing model, id, label — `model.ts:160-164`
/// spread with id/label at `http.ts:26`).
fn local_model_response(status: &LocalSttStatus) -> Response {
    json_response(StatusCode::OK, status.to_json_value(), true)
}

/// The local faces' `{error}` envelope (key literally `error`, not the
/// `{message}` envelope used elsewhere in this file) — parity:
/// `http.ts:32` (409) and `http.ts:48` (500). The status and message
/// come from the service's [`SttError`], which carries the TS strings.
fn local_stt_error_response(error: &SttError) -> Response {
    let status = StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    json_response(status, json!({ "error": error.message() }), true)
}

/// `GET /api/stt/local` — parity: `localSttStatusResponse`
/// (`local-stt/http.ts:25-28`): the managed-model status, `no-store`.
/// Status only — GET never starts I/O (`http.ts:30`, "Only the explicit
/// model-download action starts network I/O").
pub async fn get_local(State(state): State<HttpState>) -> Response {
    local_model_response(&state.app.parakeet_model_status())
}

/// `POST /api/stt/local/model` — parity: `localSttDownloadResponse`
/// (`http.ts:31-36`): while a removal runs, `409
/// {"error":"Model removal is in progress"}` (`http.ts:32`); otherwise
/// the download starts fire-and-forget inside the service (errors and
/// progress surface only in later status polls, `http.ts:33-34`) and
/// the immediate status echoes at 200. Already installed is a no-op
/// echo. `no-store` on both arms.
pub async fn post_local_model(State(state): State<HttpState>) -> Response {
    match state.app.parakeet_model_download() {
        Ok(status) => local_model_response(&status),
        Err(error) => local_stt_error_response(&error),
    }
}

/// `DELETE /api/stt/local/model` — parity: `localSttRemoveResponse`
/// (`http.ts:39-50`): shared single-flight removal (absent = success,
/// `model.ts:169-177`), then the missing-status echo at 200; a
/// filesystem failure answers `500
/// {"error":"Could not remove the on-device speech model"}`
/// (`http.ts:48`). `no-store` on both arms.
pub async fn delete_local_model(State(state): State<HttpState>) -> Response {
    match state.app.parakeet_model_remove().await {
        Ok(status) => local_model_response(&status),
        Err(error) => local_stt_error_response(&error),
    }
}

// ─── POST /api/stt/transcribe/{engine} ──────────────────────────────────────

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// `decodeURIComponent` (strict: malformed escapes and invalid UTF-8 are
/// errors, `+` stays literal) for the recording-config header
/// (`batch-stt.ts:24`).
fn percent_decode_uri_component(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hi = hex_value(*bytes.get(i + 1)?)?;
                let lo = hex_value(*bytes.get(i + 2)?)?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// The raw `x-dictation-config` snapshot value (`batch-stt.ts:20-31`):
/// header present, ≤ 8192 (the percent-encoded form is ASCII, so byte
/// and char counts agree), `decodeURIComponent` + JSON parse. Field
/// validation is `lh_server::stt::parse_batch_config_snapshot`'s.
fn recording_config_value(req: &Request<Body>) -> Option<Value> {
    let header = req.headers().get("x-dictation-config")?.to_str().ok()?;
    if header.is_empty() || header.len() > 8192 {
        return None;
    }
    let decoded = percent_decode_uri_component(header)?;
    serde_json::from_str(&decoded).ok()
}

/// `POST /api/stt/transcribe/{engine}` — parity: `batchTranscriptionPost`
/// (`src/server/batch-stt.ts:132-194`) over `App::transcribe_batch`.
/// Envelope order mirrors TS: refusal 403 → unknown/deepgram engine 404
/// → non-PCM content-type 415 → invalid/mismatched recording-config
/// snapshot 400 → the service (stale 409, custom-unconfigured 503,
/// ten-minute cap 413, invalid PCM 400, per-engine taxonomy). The body
/// read is capped at limit+1; on overflow the service's pre-read checks
/// are surfaced with an empty-body probe before the 413 (TS checks
/// currency/configuration before the read, `:139-147`).
pub async fn post_transcribe(
    State(state): State<HttpState>,
    Path(engine): Path<String>,
    req: Request<Body>,
) -> Response {
    if let Some(refusal) = refusal_response(&state, &req) {
        return refusal;
    }
    let route_engine =
        match DictationEngine::from_id(&engine).filter(|e| *e != DictationEngine::Deepgram) {
            Some(engine) => engine,
            None => {
                return message_response(
                    StatusCode::NOT_FOUND,
                    "Unknown batch dictation engine.",
                    true,
                )
            }
        };
    if req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        != Some("application/octet-stream")
    {
        return message_response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Expected PCM audio.",
            true,
        );
    }
    let Some(config_value) = recording_config_value(&req) else {
        return message_response(StatusCode::BAD_REQUEST, "Invalid recording settings.", true);
    };
    match lh_server::stt::parse_batch_config_snapshot(&config_value) {
        Some(snapshot) if snapshot.engine == route_engine => {}
        _ => return message_response(StatusCode::BAD_REQUEST, "Invalid recording settings.", true),
    }
    let (_parts, body) = req.into_parts();
    let pcm = match to_bytes(body, DICTATION_MAX_PCM_BYTES + 1).await {
        Ok(bytes) => bytes.to_vec(),
        Err(_) => {
            // Streamed past the cap (or unreadable): TS's admission
            // checks (still-current 409, custom-unconfigured 503) precede
            // the read cap, so surface them from an empty-body service
            // call — its pre-read checks run before its size checks —
            // then answer the cap.
            if let Err(error) = state
                .app
                .transcribe_batch(&engine, &config_value, Vec::new())
                .await
            {
                if matches!(error.status(), 409 | 503) {
                    return stt_error_response(&error, true);
                }
            }
            return message_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Recording exceeds the ten-minute limit.",
                true,
            );
        }
    };
    match state
        .app
        .transcribe_batch(&engine, &config_value, pcm)
        .await
    {
        Ok(text) => json_response(StatusCode::OK, json!({ "text": text }), true),
        Err(error) => stt_error_response(&error, true),
    }
}

#[cfg(test)]
mod tests {
    //! In-file route tests over a dedicated test Router (the production
    //! guard middleware is not mounted here, so the in-handler refusal
    //! law is what the guard tests pin). parity:
    //! learnharness/tests/stt-token-route.test.ts,
    //! learnharness/tests/batch-stt.test.ts, tests/local-stt-http.test.ts.

    use std::collections::{HashMap, VecDeque};
    use std::io::{Read, Write};
    use std::path::PathBuf;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex, Once};
    use std::time::Duration;

    use axum::body::{to_bytes, Body};
    use axum::http::{HeaderMap, Request, StatusCode};
    use axum::routing::{get, post};
    use axum::Router;
    use lh_pi_client::SidecarConfig;
    use lh_pi_protocol::FauxScript;
    use lh_server::stt::DeepgramGrant;
    use lh_server::{App, AppConfig};
    use serde_json::{json, Value};
    use tower::ServiceExt;

    use crate::{GuardConfig, HttpState};

    static ENV_ONCE: Once = Once::new();

    /// Isolate from the developer's real env keys: only the temp auth
    /// file counts (the `LH_IGNORE_ENV_KEYS=1` parity of
    /// `crates/lh-server/tests/stt_token.rs`).
    fn ignore_env_keys() {
        ENV_ONCE.call_once(|| {
            std::env::set_var("LH_IGNORE_ENV_KEYS", "1");
        });
    }

    async fn make_app() -> (App, tempfile::TempDir, PathBuf, PathBuf) {
        ignore_env_keys();
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let auth_file = dir.path().join("auth.json");
        std::fs::write(&auth_file, "{}").unwrap();
        let config = AppConfig {
            data_dir: data_dir.clone(),
            auth_file: auth_file.clone(),
            sidecar: SidecarConfig::discover(),
            faux_scripts: Some(Arc::new(Mutex::new(VecDeque::<FauxScript>::new()))),
            job_faux_scripts: Some(Arc::new(Mutex::new(HashMap::new()))),
            enable_compaction: true,
            enable_extraction: true,
            prepare_stages: None,
        };
        (
            App::start(config).await.expect("app start"),
            dir,
            data_dir,
            auth_file,
        )
    }

    fn test_router(app: &App) -> Router {
        let state = HttpState::new(app.clone()).with_guard(GuardConfig::browser());
        Router::new()
            .route("/stt/token", get(super::get_token))
            .route(
                "/stt/custom-key",
                get(super::get_custom_key)
                    .put(super::put_custom_key)
                    .delete(super::delete_custom_key),
            )
            .route("/stt/local", get(super::get_local))
            .route(
                "/stt/local/model",
                post(super::post_local_model).delete(super::delete_local_model),
            )
            .route("/stt/transcribe/{engine}", post(super::post_transcribe))
            .with_state(state)
    }

    fn raw_request(
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Vec<u8>,
    ) -> Request<Body> {
        let mut builder = Request::builder()
            .method(method)
            .uri(format!("http://localhost{path}"))
            .header("host", "localhost");
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(Body::from(body)).unwrap()
    }

    fn json_request(method: &str, path: &str, value: &Value) -> Request<Body> {
        raw_request(
            method,
            path,
            &[("content-type", "application/json")],
            serde_json::to_vec(value).unwrap(),
        )
    }

    async fn call_json(router: Router, req: Request<Body>) -> (StatusCode, HeaderMap, Value) {
        let response = router.oneshot(req).await.unwrap();
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, 1 << 20).await.unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            panic!(
                "response is not JSON ({e}): {}",
                String::from_utf8_lossy(&bytes)
            )
        });
        (parts.status, parts.headers, value)
    }

    const BASE: &str = "http://localhost:8000/v1";
    const NO_KEY_MSG: &str =
        "No DEEPGRAM_API_KEY — add it to auth.json (desktop) or .env.local (dev).";

    // The DeepgramGrant seam is an #[async_trait] trait; lh-http has no
    // async-trait dependency, so the test double spells the expanded
    // signature by hand (owned captures keep the future 'static-shaped).
    struct StubGrant {
        result: Mutex<Result<(u16, String), String>>,
        calls: Arc<Mutex<Vec<(String, u64)>>>,
    }

    impl StubGrant {
        fn new(result: Result<(u16, String), String>) -> Arc<Self> {
            Arc::new(Self {
                result: Mutex::new(result),
                calls: Arc::new(Mutex::new(Vec::new())),
            })
        }

        fn calls(&self) -> Vec<(String, u64)> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl DeepgramGrant for StubGrant {
        fn grant<'a, 'b, 'async_trait>(
            &'a self,
            key: &'b str,
            ttl_seconds: u64,
        ) -> Pin<
            Box<
                dyn std::future::Future<Output = Result<(u16, String), String>>
                    + Send
                    + 'async_trait,
            >,
        >
        where
            'a: 'async_trait,
            'b: 'async_trait,
            Self: 'async_trait,
        {
            let key = key.to_string();
            let result = self.result.lock().unwrap().clone();
            let calls = self.calls.clone();
            Box::pin(async move {
                calls.lock().unwrap().push((key, ttl_seconds));
                result
            })
        }
    }

    fn set_file_key(auth_file: &std::path::Path, id: &str, value: &str) {
        lh_store::AuthStore::new(auth_file)
            .set(id, Some(value.to_string()))
            .unwrap();
    }

    // parity: tests/stt-token-route.test.ts:46-59
    #[tokio::test]
    async fn token_no_key_is_503_and_grant_is_never_called() {
        let (app, _dir, _data, _auth) = make_app().await;
        let stub = StubGrant::new(Ok((200, "{\"access_token\":\"unexpected\"}".into())));
        app.set_deepgram_grant(Some(stub.clone()));
        let router = test_router(&app);

        let (status, _, value) =
            call_json(router, raw_request("GET", "/stt/token", &[], Vec::new())).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(value, json!({ "message": NO_KEY_MSG }));
        assert!(stub.calls().is_empty(), "grant must not be called");
    }

    // parity: tests/stt-token-route.test.ts:61-79,174-193
    #[tokio::test]
    async fn token_success_and_grant_403_guidance() {
        let (app, _dir, _data, auth) = make_app().await;
        set_file_key(&auth, "DEEPGRAM_API_KEY", "dg-test-key");
        let router = test_router(&app);

        let stub = StubGrant::new(Ok((200, "{\"access_token\":\"short-lived-token\"}".into())));
        app.set_deepgram_grant(Some(stub.clone()));
        let (status, _, value) = call_json(
            router.clone(),
            raw_request("GET", "/stt/token", &[], Vec::new()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value, json!({ "token": "short-lived-token" }));
        assert_eq!(stub.calls(), vec![("dg-test-key".to_string(), 300)]);

        let stub = StubGrant::new(Ok((
            403,
            "{\"err_code\":\"FORBIDDEN\",\"err_msg\":\"Insufficient permissions.\"}".into(),
        )));
        app.set_deepgram_grant(Some(stub));
        let (status, _, value) =
            call_json(router, raw_request("GET", "/stt/token", &[], Vec::new())).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(
            value,
            json!({
                "message": "Deepgram rejected token minting (403 Forbidden): check that your API key has the Member role (or higher) in the Deepgram console, as required to mint temporary dictation tokens."
            })
        );
    }

    /// An App whose saved dictation section is the custom engine at
    /// [`BASE`]; the TempDir rides along so the data files stay live.
    async fn app_with_custom_settings() -> (App, tempfile::TempDir) {
        let (app, dir, _data, _auth) = make_app().await;
        app.set_dictation_settings(&json!({
            "engine": "custom", "language": "en",
            "customBaseUrl": BASE, "customModel": "whisper"
        }))
        .unwrap();
        (app, dir)
    }

    // parity: src/server/custom-stt-key.ts:32 (415 before any body law)
    #[tokio::test]
    async fn custom_key_put_bad_content_type_is_415() {
        let (app, _dir) = app_with_custom_settings().await;
        let router = test_router(&app);
        let (status, headers, value) = call_json(
            router,
            raw_request(
                "PUT",
                "/stt/custom-key",
                &[("content-type", "text/plain")],
                serde_json::to_vec(&json!({ "baseUrl": BASE, "key": "secret" })).unwrap(),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert_eq!(value, json!({ "message": "Expected JSON." }));
        assert_eq!(headers["cache-control"], "no-store");
    }

    // parity: tests/batch-stt.test.ts:303-321 (bad key precedes write)
    #[tokio::test]
    async fn custom_key_put_bad_key_is_400() {
        let (app, _dir) = app_with_custom_settings().await;
        let router = test_router(&app);
        let (status, _, value) = call_json(
            router,
            json_request(
                "PUT",
                "/stt/custom-key",
                &json!({ "baseUrl": BASE, "key": "has space" }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            value,
            json!({ "message": "Enter a valid non-empty API key." })
        );
        assert!(!app.custom_stt_key_present());
    }

    // parity: tests/batch-stt.test.ts:305 (URL not saved first)
    #[tokio::test]
    async fn custom_key_put_url_not_saved_is_409() {
        let (app, _dir) = app_with_custom_settings().await;
        let router = test_router(&app);
        let (status, _, value) = call_json(
            router,
            json_request(
                "PUT",
                "/stt/custom-key",
                &json!({ "baseUrl": format!("{BASE}/wrong"), "key": "secret" }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            value,
            json!({
                "message": "Save the custom transcription URL first, then enter its key."
            })
        );
    }

    // parity: src/server/custom-stt-key.ts:52 (SyntaxError arm)
    #[tokio::test]
    async fn custom_key_put_invalid_json_is_400() {
        let (app, _dir) = app_with_custom_settings().await;
        let router = test_router(&app);
        let (status, _, value) = call_json(
            router,
            raw_request(
                "PUT",
                "/stt/custom-key",
                &[("content-type", "application/json")],
                b"{malformed".to_vec(),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(value, json!({ "message": "Invalid JSON." }));
    }

    // parity: tests/batch-stt.test.ts:310-321 (set → present → delete)
    #[tokio::test]
    async fn custom_key_happy_set_present_delete() {
        let (app, _dir) = app_with_custom_settings().await;
        let router = test_router(&app);

        let (status, headers, value) = call_json(
            router.clone(),
            json_request(
                "PUT",
                "/stt/custom-key",
                &json!({ "baseUrl": format!("{BASE}/"), "key": " secret " }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value, json!({ "keyPresent": true }));
        assert_eq!(headers["cache-control"], "no-store");

        let (status, _, value) = call_json(
            router.clone(),
            raw_request("GET", "/stt/custom-key", &[], Vec::new()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value, json!({ "keyPresent": true }));

        let (status, _, value) = call_json(
            router.clone(),
            json_request("DELETE", "/stt/custom-key", &json!({ "baseUrl": BASE })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value, json!({ "keyPresent": false }));

        let (status, _, value) = call_json(
            router,
            raw_request("GET", "/stt/custom-key", &[], Vec::new()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value, json!({ "keyPresent": false }));
    }

    // parity: tests/batch-stt.test.ts:323-329 (in-handler refusal law;
    // this test Router carries no guard middleware)
    #[tokio::test]
    async fn custom_key_refusal_is_in_handler_403_message() {
        let (app, _dir) = app_with_custom_settings().await;
        let router = test_router(&app);
        let (status, _, value) = call_json(
            router,
            raw_request(
                "PUT",
                "/stt/custom-key",
                &[
                    ("content-type", "application/json"),
                    ("origin", "http://evil.example"),
                ],
                serde_json::to_vec(&json!({ "baseUrl": BASE, "key": "secret" })).unwrap(),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            value,
            json!({
                "message": "Cross-site requests to the LearnHarness API are not allowed."
            })
        );
        assert!(!app.custom_stt_key_present());
    }

    /// Raw-bytes call so the exact wire key order is pinned (the parsed
    /// `Value` comparison in `call_json` is order-insensitive).
    async fn call_raw(router: Router, req: Request<Body>) -> (StatusCode, HeaderMap, String) {
        let response = router.oneshot(req).await.unwrap();
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, 1 << 20).await.unwrap();
        (
            parts.status,
            parts.headers,
            String::from_utf8(bytes.to_vec()).unwrap(),
        )
    }

    /// The managed model dir under a data dir (TS
    /// `DICTATION_MODELS_DIR` + spec id, `http.ts:18`).
    fn parakeet_model_dir(data_dir: &std::path::Path) -> PathBuf {
        data_dir
            .join("dictation")
            .join("models")
            .join("parakeet-tdt-0.6b-v3-int8")
    }

    /// The `` `${dir}.partial` `` staging sibling (`model.ts:65`).
    fn parakeet_partial_dir(data_dir: &std::path::Path) -> PathBuf {
        let mut os = parakeet_model_dir(data_dir).into_os_string();
        os.push(".partial");
        PathBuf::from(os)
    }

    /// Seed sparse files at the exact TS spec sizes (`model.ts:29-34`):
    /// size-only recognition (`model.ts:73-83`) — the TS-downloaded
    /// case; content is never read.
    fn seed_sparse_ready_model(data_dir: &std::path::Path) {
        let dir = parakeet_model_dir(data_dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (name, size) in [
            ("tokens.txt", 93_939_u64),
            ("decoder.int8.onnx", 11_845_274),
            ("joiner.int8.onnx", 6_355_277),
            ("encoder.int8.onnx", 652_282_294),
        ] {
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(dir.join(name))
                .unwrap();
            file.set_len(size).unwrap();
        }
    }

    // parity: src/server/local-stt/http.ts:25-50 (GET status-only at
    // :25-30, POST fire-and-forget echo at :31-36, DELETE echo at
    // :39-50) + model.ts:160-177, exact key order state, receivedBytes
    // (downloading only), totalBytes, error (failed missing only), id,
    // label. The 409 removal-fence arm and the POST downloading flow
    // are not reachable in this harness: no stub `ModelFetch` or
    // service-state seam is exposed on `App`/`AppConfig`, and a POST on
    // a missing model here would start the production download
    // (network) — POST is therefore exercised only on the installed
    // (no-op) fixture. Both arms are pinned at the service seam in
    // lh-server's `local_stt` tests (`removal_fences_download_...` for
    // the 409 status/message, the stub-fetch download tests for the
    // downloading transitions).
    #[tokio::test]
    async fn local_faces_delegate_to_real_service() {
        let (app, _dir, data_dir, _auth) = make_app().await;
        let router = test_router(&app);
        let missing = r#"{"model":{"state":"missing","totalBytes":670576784,"id":"parakeet-tdt-0.6b-v3-int8","label":"Parakeet v3"}}"#;

        // GET on an empty data dir: missing, exact key order, and GET
        // starts no I/O — no `.partial` staging dir appears.
        let (status, headers, body) = call_raw(
            router.clone(),
            raw_request("GET", "/stt/local", &[], Vec::new()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(body, missing);
        assert!(!parakeet_partial_dir(&data_dir).exists());

        // DELETE on missing is success (absent = success,
        // `model.ts:169-177`) and echoes missing.
        let (status, headers, body) = call_raw(
            router.clone(),
            raw_request("DELETE", "/stt/local/model", &[], Vec::new()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(body, missing);
        assert!(!parakeet_model_dir(&data_dir).exists());

        // Sparse-ready fixture: GET echoes ready in exact key order.
        seed_sparse_ready_model(&data_dir);
        let ready = r#"{"model":{"state":"ready","totalBytes":670576784,"id":"parakeet-tdt-0.6b-v3-int8","label":"Parakeet v3"}}"#;
        let (status, headers, body) = call_raw(
            router.clone(),
            raw_request("GET", "/stt/local", &[], Vec::new()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(body, ready);

        // POST on installed is a no-op echo: no fetch is attempted (the
        // service returns before spawning), so no `.partial` appears
        // and this stays offline.
        let (status, headers, body) = call_raw(
            router.clone(),
            raw_request("POST", "/stt/local/model", &[], Vec::new()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(body, ready);
        assert!(!parakeet_partial_dir(&data_dir).exists());

        // DELETE on the ready fixture removes the dir and echoes missing.
        let (status, headers, body) = call_raw(
            router,
            raw_request("DELETE", "/stt/local/model", &[], Vec::new()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(body, missing);
        assert!(!parakeet_model_dir(&data_dir).exists());
    }

    /// `encodeURIComponent(JSON.stringify(config))` — the client header
    /// encoding (`batch-stt.ts:24` decodes it).
    fn encode_config(value: &Value) -> String {
        const UNRESERVED: &[u8] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_.!~*'()";
        let json = serde_json::to_string(value).unwrap();
        let mut out = String::new();
        for &byte in json.as_bytes() {
            if UNRESERVED.contains(&byte) {
                out.push(byte as char);
            } else {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
        out
    }

    fn pcm_request(path: &str, config: &Value, body: Vec<u8>) -> Request<Body> {
        raw_request(
            "POST",
            path,
            &[
                ("content-type", "application/octet-stream"),
                ("x-dictation-config", &encode_config(config)),
            ],
            body,
        )
    }

    fn openai_snapshot() -> Value {
        json!({
            "engine": "openai", "language": "en",
            "customBaseUrl": "", "customModel": "",
            "groqModel": "whisper-large-v3-turbo"
        })
    }

    // parity: tests/batch-stt.test.ts:199 (415 after the engine law)
    #[tokio::test]
    async fn transcribe_wrong_content_type_is_415() {
        let (app, _dir, _data, _auth) = make_app().await;
        app.set_dictation_settings(&json!({ "engine": "openai", "language": "en" }))
            .unwrap();
        let router = test_router(&app);
        let (status, _, value) = call_json(
            router,
            raw_request(
                "POST",
                "/stt/transcribe/openai",
                &[
                    ("content-type", "audio/wav"),
                    ("x-dictation-config", &encode_config(&openai_snapshot())),
                ],
                vec![0, 0, 1, 128],
            ),
        )
        .await;
        assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert_eq!(value, json!({ "message": "Expected PCM audio." }));
    }

    // parity: tests/batch-stt.test.ts:175 (deepgram is not a batch engine)
    #[tokio::test]
    async fn transcribe_unknown_engine_is_404() {
        let (app, _dir, _data, _auth) = make_app().await;
        let router = test_router(&app);
        for engine in ["deepgram", "bogus"] {
            let (status, _, value) = call_json(
                router.clone(),
                pcm_request(
                    &format!("/stt/transcribe/{engine}"),
                    &openai_snapshot(),
                    vec![0, 0],
                ),
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{engine}");
            assert_eq!(
                value,
                json!({ "message": "Unknown batch dictation engine." }),
                "{engine}"
            );
        }
    }

    // parity: tests/batch-stt.test.ts:200 (announced/streamed cap)
    #[tokio::test]
    async fn transcribe_oversized_is_413() {
        let (app, _dir, _data, _auth) = make_app().await;
        app.set_dictation_settings(&json!({ "engine": "openai", "language": "en" }))
            .unwrap();
        let router = test_router(&app);
        let (status, headers, value) = call_json(
            router,
            pcm_request(
                "/stt/transcribe/openai",
                &openai_snapshot(),
                vec![0u8; lh_core::dictation::DICTATION_MAX_PCM_BYTES + 2],
            ),
        )
        .await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(
            value,
            json!({ "message": "Recording exceeds the ten-minute limit." })
        );
    }

    // parity: batch-stt.ts:137-138 (absent snapshot header)
    #[tokio::test]
    async fn transcribe_missing_config_is_400() {
        let (app, _dir, _data, _auth) = make_app().await;
        let router = test_router(&app);
        let (status, _, value) = call_json(
            router,
            raw_request(
                "POST",
                "/stt/transcribe/openai",
                &[("content-type", "application/octet-stream")],
                vec![0, 0],
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(value, json!({ "message": "Invalid recording settings." }));
    }

    fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack.windows(needle.len()).position(|w| w == needle)
    }

    /// A faux OpenAI-compatible transcription endpoint on a std thread
    /// (the `stub_models_server` shape in tests/conformance.rs): records
    /// (path, body) and answers `{"text":"hello faux"}`. The production
    /// reqwest batch upload runs against it end to end.
    #[allow(clippy::type_complexity)]
    fn stub_transcription_server() -> (u16, Arc<Mutex<Vec<(String, String)>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let recorded_loop = recorded.clone();
        std::thread::spawn(move || loop {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let recorded = recorded_loop.clone();
            std::thread::spawn(move || {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut buf: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 8192];
                let header_end = loop {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
                                break pos + 4;
                            }
                        }
                    }
                };
                let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let content_length: usize = head
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .and_then(|v| v.trim().parse().ok())
                    })
                    .unwrap_or(0);
                while buf.len() < header_end + content_length {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                let path = head
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_string();
                let end = (header_end + content_length).min(buf.len());
                let body = String::from_utf8_lossy(&buf[header_end..end]).into_owned();
                recorded.lock().unwrap().push((path, body));
                let payload = "{\"text\":\"hello faux\"}";
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            });
        });
        (port, recorded)
    }

    // parity: tests/batch-stt.test.ts:98-132 (custom engine multipart
    // upload to `{base}/audio/transcriptions`, `{text}` response)
    #[tokio::test]
    async fn transcribe_happy_faux_custom_batch_returns_text() {
        let (port, recorded) = stub_transcription_server();
        let base = format!("http://127.0.0.1:{port}/v1");
        let (app, _dir, _data, _auth) = make_app().await;
        app.set_dictation_settings(&json!({
            "engine": "custom", "language": "en",
            "customBaseUrl": base, "customModel": "whisper"
        }))
        .unwrap();
        let snapshot = json!({
            "engine": "custom", "language": "en",
            "customBaseUrl": base, "customModel": "whisper",
            "groqModel": "whisper-large-v3-turbo"
        });
        let router = test_router(&app);
        let (status, headers, value) = call_json(
            router,
            pcm_request(
                "/stt/transcribe/custom",
                &snapshot,
                vec![0, 0, 1, 128, 255, 127],
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(value, json!({ "text": "hello faux" }));
        let recorded = recorded.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, "/v1/audio/transcriptions");
        assert!(recorded[0].1.contains("dictation.wav"), "{}", recorded[0].1);
        assert!(recorded[0].1.contains("whisper"), "{}", recorded[0].1);
    }
}
