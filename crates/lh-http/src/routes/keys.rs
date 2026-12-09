//! Auth-key routes: the masked status list and the shape-gated
//! save/delete. parity: `app/api/keys/route.ts`,
//! `app/api/keys/[id]/route.ts` — spec 03 Appendix A. Plaintext never
//! leaves the store through this API.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use lh_server::AppError;
use serde_json::{json, Value};

use crate::body::parse_json_body_strict;
use crate::error::err;
use crate::HttpState;

const STORAGE_ERROR: &str = "Authorization storage is unavailable. No changes were saved.";

fn ok(value: Value) -> Response {
    (StatusCode::OK, Json(value)).into_response()
}

/// `GET /api/keys` — `{keys, providers}`.
pub async fn get_keys(State(state): State<HttpState>) -> Response {
    let keys: Vec<Value> = state
        .app
        .key_statuses()
        .iter()
        .map(|r| serde_json::to_value(r).unwrap_or(Value::Null))
        .collect();
    let providers: Vec<Value> = state
        .app
        .provider_key_list()
        .iter()
        .map(|p| serde_json::to_value(p).unwrap_or(Value::Null))
        .collect();
    ok(json!({ "keys": keys, "providers": providers }))
}

fn status_error(e: AppError) -> Response {
    match e {
        AppError::Invalid(message) => err(StatusCode::BAD_REQUEST, &message),
        AppError::Store(_) => err(StatusCode::INTERNAL_SERVER_ERROR, STORAGE_ERROR),
        other => err(StatusCode::INTERNAL_SERVER_ERROR, &other.to_string()),
    }
}

/// `PUT /api/keys/{id}` — shape-gated save. parity:
/// `app/api/keys/[id]/route.ts:29-51` (unknown id 404 precedes the
/// body laws; a corrupt auth file is the storage 500).
pub async fn put_key(
    State(state): State<HttpState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if !state.app.is_writable_auth_key(&id) {
        return err(StatusCode::NOT_FOUND, &format!("unknown key \"{id}\""));
    }
    let Some(value) = parse_json_body_strict(&body) else {
        return err(StatusCode::BAD_REQUEST, "body must be JSON");
    };
    let Some(text) = value
        .as_object()
        .and_then(|obj| obj.get("value"))
        .and_then(Value::as_str)
    else {
        return err(StatusCode::BAD_REQUEST, "body must be {value: string}");
    };
    let text = text.to_string();
    match state.app.save_key(&id, &text).await {
        Ok(row) => ok(json!({ "status": serde_json::to_value(&row).unwrap_or(Value::Null) })),
        Err(e) => status_error(e),
    }
}

/// `DELETE /api/keys/{id}` — idempotent removal. parity:
/// `app/api/keys/[id]/route.ts:53-64`.
pub async fn delete_key(State(state): State<HttpState>, Path(id): Path<String>) -> Response {
    if !state.app.is_writable_auth_key(&id) {
        return err(StatusCode::NOT_FOUND, &format!("unknown key \"{id}\""));
    }
    match state.app.delete_key(&id).await {
        Ok(row) => ok(json!({ "status": serde_json::to_value(&row).unwrap_or(Value::Null) })),
        Err(e) => status_error(e),
    }
}
