//! Model catalog routes: the picker payload and the explicit refresh
//! action. parity: `app/api/models/route.ts:12-24` — spec 03 Appendix A.

use axum::extract::State;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use serde_json::{json, Value};

use crate::error::from_app_error;
use crate::HttpState;

fn no_store(status: StatusCode, value: Value) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(value),
    )
        .into_response()
}

/// `GET /api/models` — the picker DTO (TS `modelCatalogHttp()`).
pub async fn get_models(State(state): State<HttpState>) -> Response {
    match state.app.model_catalog_http().await {
        Ok(catalog) => no_store(StatusCode::OK, catalog),
        Err(e) => from_app_error(&e, "Not found"),
    }
}

/// `POST /api/models` — the only explicit catalog refresh. parity:
/// `app/api/models/route.ts:20-24` (`{outcome, catalog}`, 502 on
/// failure).
pub async fn post_models(State(state): State<HttpState>) -> Response {
    let outcome = match state.app.refresh_model_catalog().await {
        Ok(outcome) => outcome,
        Err(_) => {
            return no_store(
                StatusCode::BAD_GATEWAY,
                json!({ "error": "Model catalog refresh failed" }),
            )
        }
    };
    match state.app.model_catalog_http().await {
        Ok(catalog) => no_store(
            StatusCode::OK,
            json!({ "outcome": outcome, "catalog": catalog }),
        ),
        Err(_) => no_store(
            StatusCode::BAD_GATEWAY,
            json!({ "error": "Model catalog refresh failed" }),
        ),
    }
}
