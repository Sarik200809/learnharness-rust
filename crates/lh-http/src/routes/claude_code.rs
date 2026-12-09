//! Claude Code installation status. parity:
//! `app/api/claude-code/route.ts` → `claudeCodeInstallationResponse`
//! (`src/server/claude-code.ts:14-30`): same-origin intent headers
//! first (403), then the explicit opt-in (403), then the
//! installation/version probe in `lh-server`.

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderValue, Request, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use serde_json::json;

use crate::HttpState;

const REFUSAL: &str = "Claude Code checks require a same-origin LearnHarness request.";

fn with_headers(status: StatusCode, value: serde_json::Value) -> Response {
    (
        status,
        [
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (
                header::HeaderName::from_static("x-content-type-options"),
                HeaderValue::from_static("nosniff"),
            ),
        ],
        Json(value),
    )
        .into_response()
}

/// TS `subscriptionRequestOrigin` (desktop-access.ts:30-38): the
/// scheme + addressed host origin (Host header first).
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

/// `GET /api/claude-code`.
pub async fn get_claude_code(State(state): State<HttpState>, req: Request<Body>) -> Response {
    let derived = subscription_origin(&req);
    let supplied = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok());
    let intent = req
        .headers()
        .get("x-learnharness-claude-code")
        .and_then(|v| v.to_str().ok());
    let cross_site = req
        .headers()
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        == Some("cross-site");
    let same_origin_bad = match (derived.as_deref(), supplied) {
        (Some(derived), Some(supplied)) => supplied != derived,
        (Some(_), None) => false,
        (None, _) => true,
    };
    if derived.is_none() || intent != Some("1") || cross_site || same_origin_bad {
        return with_headers(StatusCode::FORBIDDEN, json!({ "error": REFUSAL }));
    }
    if !state.app.claude_code_enabled() {
        return with_headers(
            StatusCode::FORBIDDEN,
            json!({ "error": "Claude Code is disabled." }),
        );
    }
    let status = state.app.claude_code_status().await;
    with_headers(StatusCode::OK, status)
}
