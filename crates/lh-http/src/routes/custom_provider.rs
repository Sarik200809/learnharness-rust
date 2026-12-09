//! The single custom endpoint route: discover/manual connect,
//! offline pins, disconnect — with TS's host boundaries (trusted
//! same-origin authorization, JSON content-type, the 64 KiB body
//! bound, the If-Match revision gate) in front of the `lh-server`
//! mutation. parity: `app/api/custom-provider/route.ts` →
//! `src/server/custom-provider-http.ts` — spec 03 Appendix A.

use axum::body::{to_bytes, Body};
use axum::extract::State;
use axum::http::{header, HeaderValue, Request, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use serde_json::{json, Value};

use crate::error::err;
use crate::HttpState;

/// TS `64 * 1024` (custom-provider-http.ts:90).
const BODY_LIMIT: usize = 64 * 1024;

fn json_response(status: StatusCode, value: Value, etag: Option<&str>) -> Response {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Some(etag) = etag {
        if let Ok(value) = HeaderValue::from_str(etag) {
            headers.insert(header::ETAG, value);
        }
    }
    (status, headers, Json(value)).into_response()
}

/// Whether a [`to_bytes`] failure is axum/http-body-util's
/// length-limit error (`"length limit exceeded"`, wherever it sits
/// in the error chain) — as opposed to a genuine body/stream error,
/// which keeps the `400 Invalid JSON body.` envelope.
fn is_length_limit_error(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(error) = current {
        if error.to_string().contains("length limit exceeded") {
            return true;
        }
        current = error.source();
    }
    false
}

/// TS `subscriptionRequestOrigin` (desktop-access.ts:30-38).
fn subscription_origin(req: &Request<Body>) -> Option<String> {
    let scheme = req.uri().scheme_str().unwrap_or("http");
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .or_else(|| req.uri().authority().map(|a| a.as_str().to_string()))?;
    if host.is_empty() || host.contains(['/', '?', '#', '@', ' ', '\t']) {
        return None;
    }
    Some(format!("{scheme}://{host}"))
}

/// TS `authorized` (custom-provider-http.ts:50-62): desktop mode
/// (per-launch secret / desktop server env) requires the desktop
/// capability; browser mode requires a same-origin `Origin` (the
/// global guard already ran the looser cross-site law).
fn authorized(state: &HttpState, req: &Request<Body>) -> bool {
    let desktop = state.guard.desktop_server || state.guard.desktop_secret.is_some();
    if desktop {
        return crate::guard::desktop_authorized(req.headers(), &state.guard);
    }
    let Some(origin) = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    if origin == "null" {
        return false;
    }
    match subscription_origin(req) {
        Some(derived) => {
            origin == derived
                && match req.headers().get("sec-fetch-site") {
                    None => true,
                    Some(v) => v.to_str().ok() == Some("same-origin"),
                }
        }
        None => false,
    }
}

/// `GET /api/custom-provider` — parity: `customProviderGet`
/// (custom-provider-http.ts:38-48). `?authMode=apiKey` asks for the
/// key inspection; otherwise the saved mode decides.
pub async fn get_custom_provider(State(state): State<HttpState>, req: Request<Body>) -> Response {
    let inspect = req
        .uri()
        .query()
        .unwrap_or_default()
        .split('&')
        .any(|pair| pair == "authMode=apiKey");
    let view = state.app.custom_provider_get(inspect);
    let etag = state.app.custom_provider_etag();
    json_response(StatusCode::OK, view, Some(&etag))
}

async fn mutate(state: &HttpState, req: Request<Body>, method: &str) -> Response {
    if !authorized(state, &req) {
        return err(
            StatusCode::FORBIDDEN,
            "Custom configuration requires a trusted same-origin request.",
        );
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
        return err(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "JSON content-type is required.",
        );
    }
    let declared_len = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<usize>().ok());
    if declared_len.is_some_and(|n| n > BODY_LIMIT) {
        return err(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Configuration body exceeds 64 KiB.",
        );
    }
    let if_match = req
        .headers()
        .get(header::IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let (parts, body) = req.into_parts();
    let _ = parts;
    // Bound the collection itself (not just the declared length
    // above): a chunked/no-`Content-Length` body must not buffer
    // unboundedly in memory. `BODY_LIMIT + 1` still distinguishes
    // "exactly at the limit" (accepted here, parsed below) from
    // "over the limit" (413, via the length-limit error or the
    // length check after it).
    let bytes = match to_bytes(body, BODY_LIMIT + 1).await {
        Ok(bytes) => bytes,
        Err(error) if is_length_limit_error(&error) => {
            return err(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Configuration body exceeds 64 KiB.",
            );
        }
        Err(_) => return err(StatusCode::BAD_REQUEST, "Invalid JSON body."),
    };
    if bytes.len() > BODY_LIMIT {
        return err(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Configuration body exceeds 64 KiB.",
        );
    }
    let value: Value = if bytes.is_empty() && method == "DELETE" {
        json!({})
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(_) => return err(StatusCode::BAD_REQUEST, "Invalid JSON body."),
        }
    };
    if !value.is_object() {
        return err(StatusCode::BAD_REQUEST, "Invalid JSON body");
    }
    match state
        .app
        .custom_provider_mutate(method, &value, if_match.as_deref())
        .await
    {
        Ok(body) => {
            let etag = state.app.custom_provider_etag();
            json_response(StatusCode::OK, body, Some(&etag))
        }
        Err(failure) => {
            let status =
                StatusCode::from_u16(failure.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            err(status, &failure.error)
        }
    }
}

/// `POST /api/custom-provider` — discover/manual connect.
pub async fn post_custom_provider(State(state): State<HttpState>, req: Request<Body>) -> Response {
    mutate(&state, req, "POST").await
}

/// `PATCH /api/custom-provider` — offline model pins (replace-whole).
pub async fn patch_custom_provider(State(state): State<HttpState>, req: Request<Body>) -> Response {
    mutate(&state, req, "PATCH").await
}

/// `DELETE /api/custom-provider` — disconnect (clears config + key).
pub async fn delete_custom_provider(
    State(state): State<HttpState>,
    req: Request<Body>,
) -> Response {
    mutate(&state, req, "DELETE").await
}
