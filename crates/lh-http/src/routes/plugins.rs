//! Plugin transport routes: the catalog list, refresh, community-mode
//! and per-plugin enable toggles, backend operation calls, and
//! allowlisted asset serving. parity: `app/api/plugins/route.ts`,
//! `app/api/plugins/[id]/route.ts`, `app/api/plugins/[id]/call/
//! route.ts`, `app/api/plugins/[id]/assets/[...file]/route.ts` →
//! `src/server/plugin-transport.ts:27-72` — spec 03 Appendix A,
//! spec 05 §2.2. The host lives in `lh-server` (`App` plugin surface
//! in `app.rs` plus the H5p wrappers in `app_h5p.rs`); these handlers
//! own only the transport envelopes: `Cache-Control: no-store` on
//! every JSON response, input-shape 400s before any host work, and
//! `HostError` passthrough (status + message).
//!
//! Deviation (recorded in the wave report): TS `list()` is the
//! cached host list and startup discovery happens at TS boot
//! (`plugins.ts:102`); GET here likewise reads the cached list, but
//! Rust `App::start` never discovers, so a bare GET before any
//! refresh/mutation returns `[]` where TS (post-boot) returns the
//! discovered packages. POST refresh rescans exactly like TS.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{header, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use lh_core::plugins::PluginInfo;
use lh_server::HostError;
use serde_json::{json, Map, Value};

use crate::body::parse_json_body_strict;
use crate::HttpState;

/// TS transport `json()` (`plugin-transport.ts:20`): `no-store` on
/// every JSON response, errors included.
fn json_response(status: StatusCode, value: Value) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(value),
    )
        .into_response()
}

fn ok(value: Value) -> Response {
    json_response(StatusCode::OK, value)
}

/// Transport input refusal (`InputError`, `plugin-transport.ts:19`):
/// 400 `{error}` before any host invocation.
fn input_error(message: &str) -> Response {
    json_response(StatusCode::BAD_REQUEST, json!({ "error": message }))
}

/// Host failure passthrough (`isPluginHostError` arm,
/// `plugin-transport.ts:31-32`): the host's own status and message.
fn host_error(e: &HostError) -> Response {
    let status = StatusCode::from_u16(e.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    json_response(status, json!({ "error": e.message }))
}

/// TS `objectBody` (`plugin-transport.ts:21-26`): invalid JSON or a
/// non-object body is one input error.
fn object_body(body: &[u8]) -> Result<Value, Response> {
    match parse_json_body_strict(body) {
        Some(value) if value.is_object() => Ok(value),
        _ => Err(input_error("Expected a JSON object")),
    }
}

fn enabled_field(body: &Value) -> Result<bool, Response> {
    match body.get("enabled").and_then(Value::as_bool) {
        Some(enabled) => Ok(enabled),
        None => Err(input_error("enabled must be a boolean")),
    }
}

/// The transport catalog envelope (`plugin-transport.ts:35`):
/// `{plugins, directory, conflicts, communityEnabled,
/// communityModeError?, catalogUninstallableIds}` — the mode-error
/// key drops when unset, exactly like TS `undefined`.
fn catalog(state: &HttpState, plugins: &[PluginInfo]) -> Value {
    let mut obj = Map::new();
    obj.insert(
        "plugins".into(),
        Value::Array(
            plugins
                .iter()
                .map(|p| serde_json::to_value(p).unwrap_or(Value::Null))
                .collect(),
        ),
    );
    obj.insert(
        "directory".into(),
        Value::String(state.app.plugin_directory().to_string_lossy().into_owned()),
    );
    obj.insert(
        "conflicts".into(),
        serde_json::to_value(state.app.plugin_conflicts()).unwrap_or_else(|_| json!([])),
    );
    obj.insert(
        "communityEnabled".into(),
        Value::Bool(state.app.plugin_community_enabled()),
    );
    if let Some(error) = state.app.plugin_community_mode_error() {
        obj.insert("communityModeError".into(), Value::String(error));
    }
    obj.insert(
        "catalogUninstallableIds".into(),
        serde_json::to_value(state.app.plugin_catalog_uninstallable_ids())
            .unwrap_or_else(|_| json!([])),
    );
    Value::Object(obj)
}

/// `GET /api/plugins` — the cached catalog. parity:
/// `pluginTransport.list` (`plugin-transport.ts:37`).
pub async fn get_plugins(State(state): State<HttpState>) -> Response {
    ok(catalog(&state, &state.app.plugin_list_cached()))
}

/// `POST /api/plugins` — `{action:"refresh"}` rescans, then returns
/// the catalog. Anything else is a 400 input error. parity:
/// `pluginTransport.refresh` (`plugin-transport.ts:38-44`).
pub async fn post_plugins(State(state): State<HttpState>, body: Bytes) -> Response {
    let body = match object_body(&body) {
        Ok(body) => body,
        Err(response) => return response,
    };
    if body.get("action").and_then(Value::as_str) != Some("refresh") {
        return input_error("Expected action: refresh");
    }
    match state.app.refresh_plugins().await {
        Ok(plugins) => ok(catalog(&state, &plugins)),
        Err(e) => host_error(&e),
    }
}

/// `PUT /api/plugins` — `{enabled: bool}` toggles Community mode,
/// then returns the catalog. parity: `setCommunityEnabled`
/// (`plugin-transport.ts:45-52`); the Rust host always implements
/// the toggle, so the TS 503 unavailable arm is unreachable.
pub async fn put_plugins(State(state): State<HttpState>, body: Bytes) -> Response {
    let body = match object_body(&body) {
        Ok(body) => body,
        Err(response) => return response,
    };
    let enabled = match enabled_field(&body) {
        Ok(enabled) => enabled,
        Err(response) => return response,
    };
    match state.app.set_community_plugins_enabled(enabled).await {
        Ok(()) => ok(catalog(&state, &state.app.plugin_list_cached())),
        Err(e) => host_error(&e),
    }
}

/// `PUT /api/plugins/{id}` — `{enabled: bool}` enable/disable one
/// package, then the catalog. parity: `setEnabled`
/// (`plugin-transport.ts:53-59`).
pub async fn put_plugin(
    State(state): State<HttpState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let body = match object_body(&body) {
        Ok(body) => body,
        Err(response) => return response,
    };
    let enabled = match enabled_field(&body) {
        Ok(enabled) => enabled,
        Err(response) => return response,
    };
    match state.app.set_plugin_enabled(&id, enabled).await {
        Ok(_) => ok(catalog(&state, &state.app.plugin_list_cached())),
        Err(e) => host_error(&e),
    }
}

/// `POST /api/plugins/{id}/call` — `{operation, input?}` →
/// `{result}` (`undefined` becomes `null` in the host). parity:
/// `call` (`plugin-transport.ts:60-65`).
pub async fn post_plugin_call(
    State(state): State<HttpState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let body = match object_body(&body) {
        Ok(body) => body,
        Err(response) => return response,
    };
    let Some(operation) = body
        .get("operation")
        .and_then(Value::as_str)
        .filter(|op| !op.trim().is_empty())
    else {
        return input_error("operation must be a nonempty string");
    };
    let operation = operation.to_string();
    let input = body.get("input").cloned();
    match state.app.call_plugin(&id, &operation, input).await {
        Ok(result) => ok(json!({ "result": result })),
        Err(e) => host_error(&e),
    }
}

/// `GET /api/plugins/{id}/assets/{*file}` — allowlisted package
/// files only (manifest entries + `assets/`; never `backend`, never
/// `data/`). Success carries the host's content type plus
/// `Cache-Control: no-store` and `X-Content-Type-Options: nosniff`;
/// failures are the guarded JSON envelope (`no-store` only).
/// parity: `asset` (`plugin-transport.ts:67-70`).
pub async fn get_plugin_asset(
    State(state): State<HttpState>,
    Path((id, file)): Path<(String, String)>,
) -> Response {
    let segments: Vec<String> = file.split('/').map(str::to_string).collect();
    match state.app.plugin_asset(&id, &segments) {
        Ok(asset) => {
            let content_type = HeaderValue::from_str(&asset.content_type)
                .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
            (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, content_type),
                    (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
                    (
                        HeaderName::from_static("x-content-type-options"),
                        HeaderValue::from_static("nosniff"),
                    ),
                ],
                axum::body::Bytes::from(asset.bytes),
            )
                .into_response()
        }
        Err(e) => host_error(&e),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use axum::body::{to_bytes, Body};
    use axum::http::{HeaderMap, Request, StatusCode};
    use axum::routing::{get, post, put};
    use axum::Router;
    use lh_pi_client::SidecarConfig;
    use lh_pi_protocol::FauxScript;
    use lh_server::{App, AppConfig, HostRoots, PluginHost};
    use serde_json::{json, Value};
    use tower::ServiceExt;

    use super::*;
    use crate::HttpState;

    struct Fixture {
        app: App,
        #[allow(dead_code)]
        dir: tempfile::TempDir,
        data_dir: PathBuf,
    }

    /// App + host with no core ids and empty roots (the TS transport
    /// fixture shape: `plugins: [], conflicts: []`).
    async fn test_app() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let config = AppConfig {
            data_dir: data_dir.clone(),
            auth_file: dir.path().join("auth.json"),
            sidecar: SidecarConfig::discover(),
            faux_scripts: Some(Arc::new(Mutex::new(VecDeque::<FauxScript>::new()))),
            job_faux_scripts: None,
            enable_compaction: true,
            enable_extraction: true,
            prepare_stages: None,
        };
        let app = App::start(config).await.expect("start");
        let roots = HostRoots {
            core_dir: dir.path().join("core-plugins"),
            community_dir: data_dir.join("plugins"),
            data_dir: data_dir.clone(),
            core_data_dir: data_dir.join("core-plugin-data"),
            app_version: "1.0.0".to_string(),
            core_ids: Vec::new(),
        };
        app.install_plugin_host(Arc::new(PluginHost::new(app.clone(), roots)));
        Fixture { app, dir, data_dir }
    }

    fn router(app: &App) -> Router {
        Router::new()
            .route(
                "/plugins",
                get(get_plugins).post(post_plugins).put(put_plugins),
            )
            .route("/plugins/{id}", put(put_plugin))
            .route("/plugins/{id}/call", post(post_plugin_call))
            .route("/plugins/{id}/assets/{*file}", get(get_plugin_asset))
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

    async fn call_raw(router: Router, req: Request<Body>) -> (StatusCode, HeaderMap, Vec<u8>) {
        let response = router.oneshot(req).await.unwrap();
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, 1 << 20).await.unwrap();
        (parts.status, parts.headers, bytes.to_vec())
    }

    async fn call_json(router: Router, req: Request<Body>) -> (StatusCode, HeaderMap, Value) {
        let (status, headers, bytes) = call_raw(router, req).await;
        let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, headers, value)
    }

    fn write_community_package(data_dir: &Path, id: &str) {
        let dist = data_dir.join("plugins").join(id).join("dist");
        std::fs::create_dir_all(&dist).unwrap();
        let manifest = json!({
            "apiVersion": 1, "id": id, "name": format!("Plugin {id}"),
            "version": "1.0.0", "minAppVersion": "1.0.0",
            "main": "main.js", "backend": "backend.cjs",
        });
        std::fs::write(
            dist.join("manifest.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(dist.join("main.js"), "// faux frontend\n").unwrap();
        std::fs::write(dist.join("backend.cjs"), "// faux backend\n").unwrap();
    }

    // parity: plugin-transport.ts:37 + plugin-transport.test.ts:20 —
    // empty catalog shape; list is cached until refresh rescans.
    #[tokio::test]
    async fn list_empty_then_refresh_discovers() {
        let fx = test_app().await;
        let r = router(&fx.app);
        let directory = fx.data_dir.join("plugins").to_string_lossy().into_owned();

        let (status, headers, value) = call_json(r.clone(), request("GET", "/plugins", None)).await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(
            value,
            json!({
                "plugins": [],
                "directory": directory,
                "conflicts": [],
                "communityEnabled": false,
                "catalogUninstallableIds": [],
            })
        );

        // A new folder is invisible to the cached list (TS law)...
        write_community_package(&fx.data_dir, "cool-plugin");
        let (_, _, value) = call_json(r.clone(), request("GET", "/plugins", None)).await;
        assert_eq!(value["plugins"], json!([]));

        // ...until POST {action:"refresh"} rescans.
        let (status, _, value) = call_json(
            r.clone(),
            request("POST", "/plugins", Some(json!({ "action": "refresh" }))),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        let plugins = value["plugins"].as_array().unwrap();
        assert_eq!(plugins.len(), 1);
        assert_eq!(plugins[0]["id"], "cool-plugin");
        assert_eq!(plugins[0]["origin"], "community");
        assert_eq!(plugins[0]["status"], "disabled");
        assert_eq!(plugins[0]["enabled"], false);
        assert_eq!(plugins[0]["manifest"]["name"], "Plugin cool-plugin");
    }

    // parity: plugin-transport.ts:21-26,40,47 — input shapes refuse
    // before any host work.
    #[tokio::test]
    async fn transport_input_shape_refusals() {
        let fx = test_app().await;
        let r = router(&fx.app);

        for (method, path, body) in [
            ("POST", "/plugins", json!({ "action": "install" })),
            ("POST", "/plugins", json!({})),
            ("PUT", "/plugins", json!({ "enabled": "yes" })),
            ("PUT", "/plugins", json!({ "enabled": 1 })),
            ("PUT", "/plugins/nope", json!({})),
            ("POST", "/plugins/nope/call", json!({ "operation": 1 })),
            ("POST", "/plugins/nope/call", json!({ "operation": "  " })),
            ("POST", "/plugins/nope/call", json!({})),
        ] {
            let (status, headers, value) =
                call_json(r.clone(), request(method, path, Some(body.clone()))).await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "{method} {path} {body}: {value}"
            );
            assert_eq!(headers["cache-control"], "no-store");
        }

        let (_status, _, value) = call_json(
            r.clone(),
            request("POST", "/plugins", Some(json!({ "action": "install" }))),
        )
        .await;
        assert_eq!(value, json!({ "error": "Expected action: refresh" }));

        // Non-JSON and non-object bodies are the one object error.
        for bytes in [
            b"not json".to_vec(),
            b"[1]".to_vec(),
            b"null".to_vec(),
            b"\"x\"".to_vec(),
        ] {
            let (status, _, value) =
                call_json(r.clone(), raw_request("POST", "/plugins", bytes.clone())).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bytes:?}: {value}");
            assert_eq!(value, json!({ "error": "Expected a JSON object" }));
        }

        // Operation message for the blank-operation shape.
        let (status, _, value) = call_json(
            r,
            request(
                "POST",
                "/plugins/nope/call",
                Some(json!({ "operation": " " })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            value,
            json!({ "error": "operation must be a nonempty string" })
        );
    }

    // parity: plugin-transport.ts:45-59 — community toggle round-trip
    // through the catalog envelope.
    #[tokio::test]
    async fn community_toggle_round_trip() {
        let fx = test_app().await;
        let r = router(&fx.app);

        let (status, _, value) = call_json(
            r.clone(),
            request("PUT", "/plugins", Some(json!({ "enabled": true }))),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value["communityEnabled"], true);

        let (status, _, value) = call_json(
            r.clone(),
            request("PUT", "/plugins", Some(json!({ "enabled": false }))),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value["communityEnabled"], false);
    }

    // parity: plugin-host.ts setEnabled/call/asset host errors keep
    // their status + message through the transport.
    #[tokio::test]
    async fn unknown_plugin_set_enabled_call_asset_errors() {
        let fx = test_app().await;
        let r = router(&fx.app);
        // Discover (empty) so the host holds its initialized state.
        let _ = call_json(
            r.clone(),
            request("POST", "/plugins", Some(json!({ "action": "refresh" }))),
        )
        .await;

        let (status, _, value) = call_json(
            r.clone(),
            request("PUT", "/plugins/nope", Some(json!({ "enabled": true }))),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
        assert_eq!(value, json!({ "error": "Unknown plugin: nope" }));

        let (status, _, value) = call_json(
            r.clone(),
            request(
                "POST",
                "/plugins/nope/call",
                Some(json!({ "operation": "ping" })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
        assert_eq!(value, json!({ "error": "Unknown plugin: nope" }));

        // Missing asset and traversal-shaped asset on an unknown
        // plugin both refuse 404 before any file work.
        for path in [
            "/plugins/nope/assets/main.js".to_string(),
            "/plugins/nope/assets/assets/missing.txt".to_string(),
            "/plugins/nope/assets/%2e%2e/backend.cjs".to_string(),
            "/plugins/nope/assets/../backend.cjs".to_string(),
        ] {
            let (status, headers, value) = call_json(r.clone(), request("GET", &path, None)).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {value}");
            assert_eq!(value, json!({ "error": "Unknown plugin: nope" }), "{path}");
            assert_eq!(headers["cache-control"], "no-store");
        }
    }

    // parity: plugin-host.ts call on a discovered but disabled
    // package is the 409 arm; asset on it is likewise refused.
    #[tokio::test]
    async fn disabled_plugin_call_and_asset_conflict() {
        let fx = test_app().await;
        write_community_package(&fx.data_dir, "cool-plugin");
        let r = router(&fx.app);
        let (status, _, value) = call_json(
            r.clone(),
            request("POST", "/plugins", Some(json!({ "action": "refresh" }))),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}");

        let (status, _, value) = call_json(
            r.clone(),
            request(
                "POST",
                "/plugins/cool-plugin/call",
                Some(json!({ "operation": "ping", "input": { "x": 1 } })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{value}");
        assert_eq!(
            value,
            json!({ "error": "Plugin is disabled or unavailable" })
        );

        let (status, _, value) = call_json(
            r,
            request("GET", "/plugins/cool-plugin/assets/main.js", None),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{value}");
        assert_eq!(
            value,
            json!({ "error": "Plugin assets are disabled or unavailable" })
        );
    }
}
