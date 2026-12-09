//! Settings routes: the whole-record GET, section writes, prompt
//! segment listing/override IO, and the search-engine status.
//! parity: `app/api/settings/route.ts`, `app/api/settings/[section]/route.ts`,
//! `app/api/settings/prompts/route.ts`,
//! `app/api/settings/prompts/[...segment]/route.ts`, `app/api/search/route.ts`
//! — spec 03 Appendix A. All strict validation lives in `lh-server`
//! (`App::write_settings_section` and friends); these handlers only map
//! envelopes and headers.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use lh_server::{App, PromptOverrideError, SectionWriteError};
use serde_json::{json, Map, Value};

use crate::body::parse_json_body;
use crate::error::{err, from_app_error};
use crate::HttpState;

fn ok(value: Value) -> Response {
    (StatusCode::OK, Json(value)).into_response()
}

fn ok_no_store(value: Value) -> Response {
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(value),
    )
        .into_response()
}

/// `GET /api/settings` — parity: `app/api/settings/route.ts:24-33`.
/// `settings` is null on first boot/corrupt; `dictationEngine` is
/// present (possibly null) only when the saved dictation routing is
/// valid, and absent otherwise (TS `undefined` drops the key);
/// `fileAccessError` rides only when the stored policy is unreadable.
pub async fn get_settings(State(state): State<HttpState>) -> Response {
    let settings = state.app.settings_record().unwrap_or(Value::Null);
    let mut obj = Map::new();
    obj.insert("settings".into(), settings);
    if state.app.dictation_routing_valid() {
        let engine = state
            .app
            .dictation_engine()
            .map(|e| Value::String(e.id().to_string()))
            .unwrap_or(Value::Null);
        obj.insert("dictationEngine".into(), engine);
    }
    if let Some(error) = state.app.file_access_error() {
        obj.insert("fileAccessError".into(), Value::String(error));
    }
    ok_no_store(Value::Object(obj))
}

/// `PUT /api/settings/{section}` — parity:
/// `app/api/settings/[section]/route.ts:57-163`.
pub async fn put_settings_section(
    State(state): State<HttpState>,
    Path(section): Path<String>,
    body: Bytes,
) -> Response {
    let value = parse_json_body(&body);
    match state.app.write_settings_section(&section, &value).await {
        Ok(settings) => {
            let mut obj = Map::new();
            obj.insert("settings".into(), settings);
            if let Some(error) = state.app.file_access_error() {
                obj.insert("fileAccessError".into(), Value::String(error));
            }
            ok(Value::Object(obj))
        }
        Err(SectionWriteError::UnknownSection { section, supported }) => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": format!("unknown settings section \"{section}\""),
                "supported": supported,
            })),
        )
            .into_response(),
        Err(SectionWriteError::Invalid { error, supported }) => {
            let mut obj = Map::new();
            obj.insert("error".into(), Value::String(error));
            if let Some(supported) = supported {
                obj.insert(
                    "supported".into(),
                    Value::Array(supported.into_iter().map(Value::String).collect()),
                );
            }
            (StatusCode::BAD_REQUEST, Json(Value::Object(obj))).into_response()
        }
        Err(SectionWriteError::Stt(e)) => {
            let status =
                StatusCode::from_u16(e.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            err(status, e.message())
        }
        Err(SectionWriteError::App(e)) => from_app_error(&e, "Not found"),
    }
}

// ─── prompt segments ────────────────────────────────────────────────────────

/// `GET /api/settings/prompts` — parity:
/// `app/api/settings/prompts/route.ts:23-29`.
pub async fn get_prompts(State(state): State<HttpState>) -> Response {
    let view = |kind: &str| -> Value {
        Value::Array(
            state
                .app
                .prompt_segments(kind)
                .iter()
                .map(|s| serde_json::to_value(s).unwrap_or(Value::Null))
                .collect(),
        )
    };
    ok(json!({
        "prober": view("prober"),
        "teacher": view("teacher"),
        "practice": view("practice"),
    }))
}

/// Percent-decode one path segment (before the mirror-layout grammar
/// runs, as TS `decodeURIComponent` per segment). Malformed escapes or
/// non-UTF8 results decode lossily and then fail the grammar.
fn percent_decode(part: &str) -> String {
    let bytes = part.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && (bytes[i + 1] as char).is_ascii_hexdigit()
            && (bytes[i + 2] as char).is_ascii_hexdigit()
        {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("0");
            out.push(u8::from_str_radix(hex, 16).unwrap_or(b'%'));
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Re-join the catch-all segments and validate the mirror grammar
/// (TS `segmentPathFrom`).
fn segment_path(app: &App, raw: &str) -> Option<String> {
    let joined = raw
        .split('/')
        .map(percent_decode)
        .collect::<Vec<_>>()
        .join("/");
    if app.prompt_segment_path_valid(&joined) {
        Some(joined)
    } else {
        None
    }
}

/// `PUT /api/settings/prompts/{*segment}` — parity:
/// `app/api/settings/prompts/[...segment]/route.ts:45-61` (invalid
/// path, then body shape, then the current-segment law).
pub async fn put_prompt(
    State(state): State<HttpState>,
    Path(raw): Path<String>,
    body: Bytes,
) -> Response {
    let Some(path) = segment_path(&state.app, &raw) else {
        return err(StatusCode::BAD_REQUEST, "invalid segment path");
    };
    let value = parse_json_body(&body);
    let Some(text) = value.get("text").and_then(Value::as_str) else {
        return err(StatusCode::BAD_REQUEST, "body must be {text: string}");
    };
    let text = text.to_string();
    match state.app.write_prompt_override(&path, &text) {
        Ok(()) => ok(json!({ "path": path, "text": text })),
        Err(PromptOverrideError::InvalidPath) => {
            err(StatusCode::BAD_REQUEST, "invalid segment path")
        }
        Err(PromptOverrideError::NotCurrent { supported, .. }) => (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": format!("\"{path}\" is not a current source segment"),
                "supported": supported,
            })),
        )
            .into_response(),
        Err(PromptOverrideError::Io(message)) => err(StatusCode::INTERNAL_SERVER_ERROR, &message),
    }
}

/// `DELETE /api/settings/prompts/{*segment}` — parity:
/// `app/api/settings/prompts/[...segment]/route.ts:63-80` (switch
/// cleared first, then unlink; `deleted` is TS's literal `true`).
pub async fn delete_prompt(State(state): State<HttpState>, Path(raw): Path<String>) -> Response {
    let Some(path) = segment_path(&state.app, &raw) else {
        return err(StatusCode::BAD_REQUEST, "invalid segment path");
    };
    match state.app.delete_prompt_override(&path) {
        Ok(outcome) => ok(json!({
            "path": path,
            "deleted": outcome.deleted,
            "switchCleared": outcome.switch_cleared,
        })),
        Err(PromptOverrideError::InvalidPath) => {
            err(StatusCode::BAD_REQUEST, "invalid segment path")
        }
        Err(PromptOverrideError::Io(message)) => err(StatusCode::INTERNAL_SERVER_ERROR, &message),
        Err(PromptOverrideError::NotCurrent { supported, .. }) => (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": format!("\"{path}\" is not a current source segment"),
                "supported": supported,
            })),
        )
            .into_response(),
    }
}

// ─── search status ──────────────────────────────────────────────────────────

/// `GET /api/search` — parity: `app/api/search/route.ts:16-18`
/// (`{available, engine, reason}`, never a key).
pub async fn get_search(State(state): State<HttpState>) -> Response {
    ok(state.app.search_status())
}
