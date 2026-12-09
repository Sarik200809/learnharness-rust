//! HTTP error envelopes. parity: TS route `Response.json({error}, …)`
//! bodies and the `models_not_configured` / `provider_key_missing`
//! envelopes (`src/core/settings.ts:112-180`). Strings are the TS
//! strings — never `AppError`'s `Display`, whose wording is the
//! in-process surface (the one exception is `ProviderKeyMissing`,
//! whose `Display` is built from the TS envelope line by `lh-server`).

use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use lh_server::AppError;
use serde_json::json;

/// `{error}` at `status`.
pub fn err(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg }))).into_response()
}

/// `{error, code}` at `status`.
pub fn err_code(status: StatusCode, msg: &str, code: &str) -> Response {
    (status, Json(json!({ "error": msg, "code": code }))).into_response()
}

/// TS `modelsNotConfigured` envelope at 503 (`core/settings.ts:121-127`).
pub fn models_not_configured(missing: &[&str]) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({
            "error": "No model configured — set up your models first",
            "code": "models_not_configured",
            "missing": missing,
        })),
    )
        .into_response()
}

/// TS `providerKeyMissing` envelope at 503 (`core/settings.ts:172-180`).
pub fn provider_key_missing(provider: &str, slots: &[String], error: &str) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({
            "error": error,
            "code": "provider_key_missing",
            "provider": provider,
            "slots": slots,
        })),
    )
        .into_response()
}

/// Map an [`AppError`] to its route envelope. `not_found_msg` is the
/// per-route 404 string (`"Unknown chat"` on the chat routes,
/// `"Not found"` on the record routes — the TS routes differ).
pub fn from_app_error(e: &AppError, not_found_msg: &str) -> Response {
    match e {
        AppError::Busy => err(
            StatusCode::CONFLICT,
            "A turn is already running for this session",
        ),
        AppError::NotFound => err(StatusCode::NOT_FOUND, not_found_msg),
        AppError::ModelsNotConfigured => models_not_configured(&["strong"]),
        AppError::ProviderKeyMissing { provider, slots } => {
            provider_key_missing(provider, slots, &e.to_string())
        }
        AppError::SideBusy => err(StatusCode::CONFLICT, &e.to_string()),
        AppError::SideThreadNotFound => err(StatusCode::NOT_FOUND, &e.to_string()),
        AppError::Invalid(msg) => err(StatusCode::BAD_REQUEST, msg),
        AppError::Store(_) | AppError::Pi(_) => {
            err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string())
        }
    }
}
