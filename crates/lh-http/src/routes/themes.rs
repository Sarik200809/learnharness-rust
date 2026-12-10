//! Theme catalog routes: list presets + imported customs, import a
//! theme file, delete a custom theme. parity:
//! `app/api/themes/route.ts`, `app/api/themes/[id]/route.ts` — spec 03
//! Appendix A, spec 05 §2.7. Validation, slug/collision laws, file IO
//! and the active-theme reset on delete live in `lh-server`
//! (`App::list_themes` / `create_theme` / `delete_theme`); these
//! handlers only parse the body and map envelopes. `Theme` has no
//! `Serialize` impl in `lh-core`, so the JSON shape is built here in
//! TS field order (`{id, name, mode, colors, builtin}` — TS
//! `builtin()` at `src/core/themes.ts:128-130`, colors in
//! `THEME_COLOR_KEYS` grid order).

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use lh_core::themes::{Theme, ThemeMode, THEME_COLOR_KEYS};
use serde_json::{json, Map, Value};

use crate::body::parse_json_body_strict;
use crate::error::err;
use crate::HttpState;

fn ok(value: Value) -> Response {
    (StatusCode::OK, Json(value)).into_response()
}

/// One theme as the TS `Theme` JSON: colors keyed in
/// `THEME_COLOR_KEYS` order, `mode` as `"dark"`/`"light"`.
fn theme_value(theme: &Theme) -> Value {
    let color = |key: &str| match key {
        "background" => &theme.colors.background,
        "accent" => &theme.colors.accent,
        "surface" => &theme.colors.surface,
        "bold" => &theme.colors.bold,
        "border" => &theme.colors.border,
        "italic" => &theme.colors.italic,
        "text" => &theme.colors.text,
        "code" => &theme.colors.code,
        "textMuted" => &theme.colors.text_muted,
        "error" => &theme.colors.error,
        "success" => &theme.colors.success,
        _ => &theme.colors.warning,
    };
    let mut colors = Map::new();
    for key in THEME_COLOR_KEYS {
        colors.insert(key.to_string(), Value::String(color(key).clone()));
    }
    json!({
        "id": theme.id,
        "name": theme.name,
        "mode": match theme.mode {
            ThemeMode::Dark => "dark",
            ThemeMode::Light => "light",
        },
        "colors": Value::Object(colors),
        "builtin": theme.builtin,
    })
}

/// `GET /api/themes` — `{themes: [...builtins, ...customs]}`.
/// parity: `app/api/themes/route.ts:17-19`.
pub async fn get_themes(State(state): State<HttpState>) -> Response {
    let themes: Vec<Value> = state.app.list_themes().iter().map(theme_value).collect();
    ok(json!({ "themes": themes }))
}

/// `POST /api/themes` — import a theme file body `{name, mode,
/// colors}`. Invalid JSON body → 400 `"body must be JSON"`; invalid
/// theme → 400 naming the first bad field, nothing written; valid →
/// 201 `{theme}` under a fresh slug id (collisions get `-2`, `-3`…).
/// parity: `app/api/themes/route.ts:21-36`.
pub async fn create_theme(State(state): State<HttpState>, body: Bytes) -> Response {
    let Some(value) = parse_json_body_strict(&body) else {
        return err(StatusCode::BAD_REQUEST, "body must be JSON");
    };
    match state.app.create_theme(&value) {
        Ok(theme) => (
            StatusCode::CREATED,
            Json(json!({ "theme": theme_value(&theme) })),
        )
            .into_response(),
        Err(e) => {
            let status =
                StatusCode::from_u16(e.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            err(status, e.message())
        }
    }
}

/// `DELETE /api/themes/{id}` — presets refuse 400, unknown ids 404;
/// success returns the removed `{theme}`. When the removed theme was
/// active, `App::delete_theme` has already reset `appearance.theme`
/// to `"default"` keeping every override (TS `[id]/route.ts:19-22`).
/// parity: `app/api/themes/[id]/route.ts:13-23`.
pub async fn delete_theme(State(state): State<HttpState>, Path(id): Path<String>) -> Response {
    match state.app.delete_theme(&id) {
        Ok(theme) => ok(json!({ "theme": theme_value(&theme) })),
        Err(e) => {
            let status =
                StatusCode::from_u16(e.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            err(status, e.message())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use axum::body::{to_bytes, Body};
    use axum::http::{HeaderMap, Request, StatusCode};
    use axum::routing::{delete, get};
    use axum::Router;
    use lh_pi_client::SidecarConfig;
    use lh_pi_protocol::FauxScript;
    use lh_server::{App, AppConfig};
    use serde_json::{json, Value};
    use tower::ServiceExt;

    use super::*;
    use crate::HttpState;

    async fn test_app() -> (App, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let config = AppConfig {
            data_dir: dir.path().join("data"),
            auth_file: dir.path().join("auth.json"),
            sidecar: SidecarConfig::discover(),
            faux_scripts: Some(Arc::new(Mutex::new(VecDeque::<FauxScript>::new()))),
            job_faux_scripts: None,
            enable_compaction: true,
            enable_extraction: true,
            prepare_stages: None,
        };
        (App::start(config).await.expect("start"), dir)
    }

    fn router(app: &App) -> Router {
        Router::new()
            .route("/themes", get(get_themes).post(create_theme))
            .route("/themes/{id}", delete(delete_theme))
            .with_state(HttpState::new(app.clone()))
    }

    fn request(method: &str, path: &str, body: Option<Value>) -> Request<Body> {
        let mut builder = Request::builder()
            .method(method)
            .uri(format!("http://localhost{path}"));
        let body = match body {
            Some(value) => {
                builder = builder.header("content-type", "application/json");
                Body::from(serde_json::to_vec(&value).unwrap())
            }
            None => Body::empty(),
        };
        builder.body(body).unwrap()
    }

    fn raw_request(method: &str, path: &str, bytes: Vec<u8>) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(format!("http://localhost{path}"))
            .body(Body::from(bytes))
            .unwrap()
    }

    async fn call_json(router: Router, req: Request<Body>) -> (StatusCode, HeaderMap, Value) {
        let response = router.oneshot(req).await.unwrap();
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, 1 << 20).await.unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (parts.status, parts.headers, value)
    }

    /// TS tests/themes-api.test.tsx:64-72 `ayu`.
    fn ayu(name: &str) -> Value {
        json!({
            "name": name,
            "mode": "dark",
            "colors": {
                "background": "#0f1419", "surface": "#14191f", "border": "#253340",
                "text": "#e6e1cf", "textMuted": "#5c6773", "accent": "#ffb454",
                "bold": "#ffb454", "italic": "#95e6cb", "code": "#e6b673",
                "error": "#f07178", "success": "#aad94c", "warning": "#ffb454",
            },
        })
    }

    // parity: app/api/themes/route.ts:17-19 — presets first, TS shape.
    #[tokio::test]
    async fn list_includes_builtins_in_ts_shape() {
        let (app, _dir) = test_app().await;
        let r = router(&app);
        let (status, _, value) = call_json(r, request("GET", "/themes", None)).await;
        assert_eq!(status, StatusCode::OK);
        let themes = value["themes"].as_array().unwrap();
        assert_eq!(themes.len(), 11);
        assert_eq!(themes[0]["id"], "default");
        assert_eq!(themes[0]["name"], "Default");
        assert_eq!(themes[0]["mode"], "dark");
        assert_eq!(themes[0]["builtin"], true);
        assert_eq!(themes[0]["colors"]["background"], "#141414");
        assert_eq!(themes[0]["colors"]["warning"], "#f59e0b");
        assert_eq!(themes[10]["id"], "nvchad-onedark");
    }

    // parity: app/api/themes/route.ts:22-35 — invalid JSON 400, valid
    // 201 with slug + -2 dedupe, appended after the presets.
    #[tokio::test]
    async fn post_invalid_json_400_valid_201_slug_dedupe() {
        let (app, _dir) = test_app().await;
        let r = router(&app);

        let (status, _, value) = call_json(
            r.clone(),
            raw_request("POST", "/themes", b"not json".to_vec()),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(value, json!({ "error": "body must be JSON" }));

        // 400 naming the first bad field (colors.error missing).
        let mut bad = ayu("My Ayu");
        bad["colors"].as_object_mut().unwrap().remove("error");
        let (status, _, value) = call_json(r.clone(), request("POST", "/themes", Some(bad))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(value["error"], "colors.error must be a #hex color");

        let (status, _, value) =
            call_json(r.clone(), request("POST", "/themes", Some(ayu("My Ayu")))).await;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        assert_eq!(value["theme"]["id"], "my-ayu");
        assert_eq!(value["theme"]["name"], "My Ayu");
        assert_eq!(value["theme"]["builtin"], false);
        assert_eq!(value["theme"]["colors"]["accent"], "#ffb454");

        let (status, _, value) =
            call_json(r.clone(), request("POST", "/themes", Some(ayu("My Ayu")))).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(value["theme"]["id"], "my-ayu-2");

        let (_, _, value) = call_json(r, request("GET", "/themes", None)).await;
        let themes = value["themes"].as_array().unwrap();
        assert_eq!(themes.len(), 13);
        assert_eq!(themes[11]["id"], "my-ayu");
        assert_eq!(themes[12]["id"], "my-ayu-2");
    }

    // parity: app/api/themes/[id]/route.ts:15-23 — builtin 400,
    // unknown 404, custom delete returns the removed theme.
    #[tokio::test]
    async fn delete_builtin_400_unknown_404_custom_ok() {
        let (app, _dir) = test_app().await;
        let r = router(&app);

        let (status, _, value) =
            call_json(r.clone(), request("DELETE", "/themes/default", None)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(value, json!({ "error": "\"default\" is a built-in theme" }));

        let (status, _, value) =
            call_json(r.clone(), request("DELETE", "/themes/nope", None)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(value, json!({ "error": "unknown theme \"nope\"" }));

        let (status, _, created) =
            call_json(r.clone(), request("POST", "/themes", Some(ayu("My Ayu")))).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");

        let (status, _, value) =
            call_json(r.clone(), request("DELETE", "/themes/my-ayu", None)).await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value["theme"]["id"], "my-ayu");
        assert_eq!(value["theme"]["builtin"], false);

        let (_, _, value) = call_json(r, request("GET", "/themes", None)).await;
        assert_eq!(value["themes"].as_array().unwrap().len(), 11);
    }
}
