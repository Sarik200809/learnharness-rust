//! Graph routes: the home view snapshot, pipeline costs, in-flight
//! extraction status, the live-physics positions commit, render
//! settings persistence, single-node deletion, and the manual
//! extraction affordance.
//! parity: `app/api/graph/route.ts`, `app/api/graph/costs/route.ts`,
//! `app/api/graph/status/route.ts`,
//! `app/api/graph/positions/route.ts`,
//! `app/api/graph/render-settings/route.ts`,
//! `app/api/graph/nodes/[id]/route.ts`,
//! `app/api/graph/coverage/extract/route.ts` — spec 03 Appendix A.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use lh_core::chat::ChatKind;
use lh_server::deletion::NodeDeleteOutcome;
use lh_server::{AdmissionError, AppError};
use serde_json::{json, Map, Value};

use crate::body::parse_json_body_strict;
use crate::error::{err, from_app_error, models_not_configured, provider_key_missing};
use crate::HttpState;

fn ok(value: Value) -> Response {
    (StatusCode::OK, Json(value)).into_response()
}

/// `GET /api/graph` — the home graph view snapshot. parity:
/// `app/api/graph/route.ts:11-13` (thin transport over `graphView()`).
pub async fn get_graph(State(state): State<HttpState>) -> Response {
    match state.app.graph_view() {
        Ok(view) => ok(view),
        Err(e) => from_app_error(&e, "Not found"),
    }
}

/// `GET /api/graph/costs` — the graph pipeline cost pill. parity:
/// `app/api/graph/costs/route.ts:17-19` (thin transport over
/// `graphCosts()`).
pub async fn get_graph_costs(State(state): State<HttpState>) -> Response {
    ok(state.app.graph_costs())
}

/// `GET /api/graph/status` — in-flight extraction runs, oldest first.
/// parity: `app/api/graph/status/route.ts:14-35`.
pub async fn get_graph_status(State(state): State<HttpState>) -> Response {
    ok(state.app.graph_status())
}

/// `PUT /api/graph/positions` — the live-physics drag commit. parity:
/// `app/api/graph/positions/route.ts:16-24` (invalid JSON → 400 with
/// the route's lowercase `invalid JSON body`; the sanitized map —
/// possibly empty — is the 200 body).
pub async fn put_graph_positions(State(state): State<HttpState>, body: Bytes) -> Response {
    let Some(value) = parse_json_body_strict(&body) else {
        return err(StatusCode::BAD_REQUEST, "invalid JSON body");
    };
    match state.app.graph_commit_positions(&value).await {
        Ok(positions) => ok(json!({ "positions": Value::Object(positions) })),
        Err(e) => from_app_error(&e, "Not found"),
    }
}

/// `GET /api/graph/render-settings` — the persisted settings, or
/// `null` on first boot. parity:
/// `app/api/graph/render-settings/route.ts:19-21` — the route returns
/// `readRenderSettings()` BARE (the settings object itself, not
/// wrapped; the client sanitizes the raw body,
/// `components/graph-view.tsx:1033-1040`). The route's doc comment
/// saying `{settings}` does not match its code — the code wins.
pub async fn get_graph_render_settings(State(state): State<HttpState>) -> Response {
    match state.app.read_graph_render_settings() {
        Ok(Some(settings)) => ok(settings.to_value()),
        Ok(None) => ok(Value::Null),
        Err(e) => from_app_error(&e, "Not found"),
    }
}

/// `PUT /api/graph/render-settings` — sanitize + persist; the 200 body
/// is the sanitized copy actually written, BARE (same code-over-doc
/// note as the GET). parity:
/// `app/api/graph/render-settings/route.ts:23-31` (invalid JSON → 400
/// lowercase `invalid JSON body`).
pub async fn put_graph_render_settings(State(state): State<HttpState>, body: Bytes) -> Response {
    let Some(value) = parse_json_body_strict(&body) else {
        return err(StatusCode::BAD_REQUEST, "invalid JSON body");
    };
    match state.app.write_graph_render_settings(&value) {
        Ok(settings) => ok(settings.to_value()),
        Err(e) => from_app_error(&e, "Not found"),
    }
}

/// Map a [`NodeDeleteOutcome`] to the wire, exactly as the TS route:
/// failure → `{error, code}` at the outcome's status; success →
/// `{stats, graphRevision}` at 200 (nodes/[id]/route.ts:23-26).
fn node_delete_response(outcome: NodeDeleteOutcome) -> Response {
    match outcome {
        NodeDeleteOutcome::Deleted {
            stats,
            graph_revision,
        } => ok(json!({
            "stats": serde_json::to_value(stats).unwrap_or(Value::Null),
            "graphRevision": graph_revision,
        })),
        other => {
            let status =
                StatusCode::from_u16(other.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            let mut body = Map::new();
            body.insert(
                "error".into(),
                Value::String(other.message().unwrap_or_default().to_string()),
            );
            body.insert(
                "code".into(),
                Value::String(other.code().unwrap_or_default().to_string()),
            );
            (status, Json(Value::Object(body))).into_response()
        }
    }
}

/// `DELETE /api/graph/nodes/{id}` — single-node deletion, full death.
/// parity: `app/api/graph/nodes/[id]/route.ts:20-27` over
/// `deleteGraphNode` (`src/server/graph.ts:106-122`): 404
/// `not_found` / 409 `extraction_running`, else `{stats,
/// graphRevision}`.
pub async fn delete_graph_node(State(state): State<HttpState>, Path(id): Path<String>) -> Response {
    match state.app.delete_graph_node(&id).await {
        Ok(outcome) => node_delete_response(outcome),
        Err(e) => from_app_error(&e, "Not found"),
    }
}

/// `POST /api/graph/coverage/extract` — the manual extraction
/// affordance. parity: `app/api/graph/coverage/extract/route.ts:22-73`
/// step for step: strict JSON (400 `Invalid JSON body` — this route's
/// capital-I spelling), the `{chatId}` shape gate (400), existence
/// (404 `Unknown chat`), practice kind (400), then admission:
/// already-running 409, nothing-uncovered/cancelled 200
/// `{started:false}`, started 202 `{started:true}`, and the typed
/// readiness envelopes at 503.
///
/// Deviation (inherited, lh-server): TS's admission also resolves
/// engines synchronously and refuses a configured-but-unavailable
/// model as 503 `{error, code:"model_unavailable"}`
/// (`ExtractionStageUnavailableError`, extraction.ts:724-736,961-974,
/// caught at route.ts:67-69). The Rust admission defers engine
/// resolution to the first stage call (`extraction.rs:779-780`
/// `refuse_if_unready`), and `AdmissionError` has no such variant —
/// that leg surfaces later as a run failure in session coverage, not
/// as this route's synchronous 503. The mapping below is exhaustive
/// over the variants that exist.
pub async fn post_graph_coverage_extract(State(state): State<HttpState>, body: Bytes) -> Response {
    let Some(value) = parse_json_body_strict(&body) else {
        return err(StatusCode::BAD_REQUEST, "Invalid JSON body");
    };
    let Some(obj) = value.as_object() else {
        return err(StatusCode::BAD_REQUEST, "Body must be {chatId: string}");
    };
    let chat_id = match obj.get("chatId").and_then(Value::as_str) {
        Some(id) if !id.is_empty() => id.to_string(),
        _ => return err(StatusCode::BAD_REQUEST, "Body must be {chatId: string}"),
    };
    let record = match state.app.load_chat(&chat_id) {
        Ok(record) => record,
        Err(AppError::NotFound) => return err(StatusCode::NOT_FOUND, "Unknown chat"),
        Err(e) => return from_app_error(&e, "Unknown chat"),
    };
    if record.kind() == ChatKind::Practice {
        return err(
            StatusCode::BAD_REQUEST,
            "Practice sessions do not extract into the knowledge graph.",
        );
    }
    match state.app.start_manual_extraction(&chat_id).await {
        Ok(lh_server::StartOutcome::Started(_done)) => {
            // Fire-and-forget after admission (route.ts:54-59): the
            // receiver dropping is the Rust analogue of the voided
            // `done` promise; the run checkpoints coverage itself.
            (StatusCode::ACCEPTED, Json(json!({ "started": true }))).into_response()
        }
        Ok(lh_server::StartOutcome::AlreadyRunning) => err(
            StatusCode::CONFLICT,
            "An extraction run is already in flight for this session",
        ),
        Ok(lh_server::StartOutcome::NotFound) => err(StatusCode::NOT_FOUND, "Unknown chat"),
        Ok(lh_server::StartOutcome::NothingUncovered | lh_server::StartOutcome::Cancelled) => {
            ok(json!({ "started": false }))
        }
        Err(AdmissionError::ModelsNotConfigured { missing }) => {
            let missing: Vec<&str> = missing.iter().map(String::as_str).collect();
            models_not_configured(&missing)
        }
        Err(AdmissionError::ProviderKeyMissing {
            provider,
            slots,
            error,
        }) => provider_key_missing(&provider, &slots, &error),
        Err(AdmissionError::Practice) => err(
            StatusCode::BAD_REQUEST,
            "Practice sessions do not extract into the knowledge graph.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, VecDeque};
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use axum::routing::{delete, get, post, put};
    use axum::Router;
    use lh_core::chat::ChatRecord;
    use lh_core::ids::now_iso;
    use lh_pi_client::SidecarConfig;
    use lh_pi_protocol::{FauxScript, FauxStep};
    use lh_server::extraction::Aborted;
    use lh_server::{App, AppConfig, PrepareStages};
    use serde_json::{json, Value};
    use tower::ServiceExt;

    use super::*;

    // ─── harness (conformance.rs style: oneshot over a temp-data App) ───

    async fn app_with(
        job_scripts: Option<Arc<Mutex<HashMap<String, VecDeque<FauxScript>>>>>,
        prepare_stages: Option<PrepareStages>,
    ) -> (App, tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let config = AppConfig {
            data_dir: data_dir.clone(),
            auth_file: dir.path().join("auth.json"),
            sidecar: SidecarConfig::discover(),
            faux_scripts: Some(Arc::new(Mutex::new(VecDeque::new()))),
            job_faux_scripts: job_scripts,
            enable_compaction: true,
            enable_extraction: true,
            prepare_stages,
        };
        (App::start(config).await.expect("start"), dir, data_dir)
    }

    fn test_router(app: &App) -> Router {
        Router::new()
            .route("/graph", get(get_graph))
            .route("/graph/costs", get(get_graph_costs))
            .route("/graph/status", get(get_graph_status))
            .route("/graph/positions", put(put_graph_positions))
            .route(
                "/graph/render-settings",
                get(get_graph_render_settings).put(put_graph_render_settings),
            )
            .route("/graph/nodes/{id}", delete(delete_graph_node))
            .route("/graph/coverage/extract", post(post_graph_coverage_extract))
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

    async fn call_json(router: Router, req: Request<Body>) -> (StatusCode, Value) {
        let response = router.oneshot(req).await.unwrap();
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, 1 << 20).await.unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            panic!(
                "response is not JSON ({e}): {}",
                String::from_utf8_lossy(&bytes)
            )
        });
        (parts.status, value)
    }

    fn seed_chat(data_dir: &std::path::Path, id: &str, practice: bool, messages: Vec<Value>) {
        let mut record = ChatRecord::new(id.to_string(), "Test session".into(), now_iso());
        if practice {
            record.0.insert("kind".into(), json!("practice"));
        }
        *record.messages_mut() = messages;
        lh_store::ChatStore::new(data_dir).save(&record).unwrap();
    }

    fn teacher(id: &str, text: &str) -> Value {
        json!({"id": id, "role": "assistant", "content": [{"type": "text", "text": text}], "timestamp": 2})
    }

    fn write_settings(data_dir: &std::path::Path, value: Value) {
        std::fs::write(
            data_dir.join("settings.json"),
            serde_json::to_string(&value).unwrap(),
        )
        .unwrap();
    }

    async fn wait_until<F: Fn() -> bool>(what: &str, pred: F) {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while std::time::Instant::now() < deadline {
            if pred() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("timed out waiting for {what}");
    }

    // parity: learnharness/app/api/graph/route.ts:11-13 + costs/route.ts:17-19
    // + status/route.ts:14-35 — spec 03 Appendix A
    #[tokio::test]
    async fn graph_gets_on_empty_app() {
        let (app, _dir, _data) = app_with(None, None).await;
        let r = test_router(&app);

        let (status, view) = call_json(r.clone(), request("GET", "/graph", None)).await;
        assert_eq!(status, StatusCode::OK);
        let keys: Vec<&str> = view
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "nodes",
                "propositions",
                "edges",
                "logicalEdges",
                "impLinks",
                "chains",
                "sessions",
                "fileSources",
                "nodeSessions",
                "clusters"
            ],
            "TS return-literal key order; positions only when non-empty"
        );
        for key in [
            "nodes",
            "propositions",
            "edges",
            "logicalEdges",
            "impLinks",
            "chains",
            "clusters",
        ] {
            assert_eq!(view[key], json!([]), "{key}");
        }
        for key in ["sessions", "fileSources", "nodeSessions"] {
            assert_eq!(view[key], json!({}), "{key}");
        }
        assert!(view.get("positions").is_none());

        let (status, costs) = call_json(r.clone(), request("GET", "/graph/costs", None)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(costs["totalDollars"].as_f64(), Some(0.0));
        assert_eq!(costs["unpricedRuns"], 0);
        assert_eq!(costs["runs"], json!([]));
        assert!(costs["stages"]["extraction"].is_object());
        assert!(costs["stages"]["audit"].is_object());

        let (status, status_body) =
            call_json(r.clone(), request("GET", "/graph/status", None)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(status_body, json!({ "runs": [] }));
    }

    // parity: learnharness/app/api/graph/positions/route.ts:16-24 +
    // learnharness/tests/commit-positions.test.ts:59-111 — spec 03 Appendix A
    #[tokio::test]
    async fn positions_invalid_json_empty_no_write_and_commit() {
        let (app, _dir, data_dir) = app_with(None, None).await;
        let r = test_router(&app);
        let positions_file = data_dir.join("graph").join("positions.json");

        // invalid JSON → the route's lowercase 400
        let (status, value) = call_json(
            r.clone(),
            raw_request("PUT", "/graph/positions", b"not json".to_vec()),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(value, json!({ "error": "invalid JSON body" }));

        // empty / unknown-only payloads sanitize to {} and write nothing
        for payload in [json!({}), json!({ "garbage_id": { "x": 1, "y": 1 } })] {
            let (status, value) =
                call_json(r.clone(), request("PUT", "/graph/positions", Some(payload))).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(value, json!({ "positions": {} }));
            assert!(!positions_file.exists(), "empty commit writes nothing");
        }

        // seed the canvas world: 3 propositions + 1 two-premise chain
        // (the commit-positions.test.ts fixture shape)
        let graph = lh_store::GraphStore::new(&data_dir);
        for id in ["n_a", "n_b", "n_c"] {
            graph
                .append_node(&lh_core::graph::GraphNode {
                    id: id.into(),
                    name: id.into(),
                    statement: format!("{id} statement"),
                    created_at: "2026-10-06T00:00:00.000Z".into(),
                    ..Default::default()
                })
                .unwrap();
        }
        graph
            .append_chain(&lh_core::graph::GraphChain {
                id: "arg_chain1".into(),
                premises: vec!["n_a".into(), "n_b".into()],
                conclusion: "n_c".into(),
                created_at: "2026-10-06T00:00:00.000Z".into(),
                ..Default::default()
            })
            .unwrap();

        // absurd coordinates clamp to MAX_COORD (1e6); the response is
        // the pre-settle sanitized map
        let (status, value) = call_json(
            r.clone(),
            request(
                "PUT",
                "/graph/positions",
                Some(json!({ "n_a": { "x": 1e9, "y": 0 } })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value["positions"]["n_a"]["x"], 1e6);
        assert_eq!(value["positions"]["n_a"]["y"].as_f64(), Some(0.0));

        // a payload covering the whole view (propositions + the derived
        // arg_ node) persists exactly — no settle rewrite
        let (status, view) = call_json(r.clone(), request("GET", "/graph", None)).await;
        assert_eq!(status, StatusCode::OK);
        let ids: Vec<String> = view["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|n| n["id"].as_str().map(str::to_string))
            .collect();
        assert_eq!(
            ids.len(),
            4,
            "3 propositions + 1 derived arg_ node: {ids:?}"
        );
        let mut payload = serde_json::Map::new();
        for (i, id) in ids.iter().enumerate() {
            let v = (i as f64) * 10.0;
            payload.insert(id.clone(), json!({ "x": v, "y": v + 1.0 }));
        }
        let (status, value) = call_json(
            r.clone(),
            request(
                "PUT",
                "/graph/positions",
                Some(Value::Object(payload.clone())),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value["positions"], Value::Object(payload.clone()));
        // The ledger file stores JS-formatted numbers (0, not 0.0);
        // compare coordinate values, not representations.
        let persisted = graph.read_positions();
        assert_eq!(persisted.len(), payload.len());
        for (id, point) in &payload {
            assert_eq!(persisted[id]["x"].as_f64(), point["x"].as_f64(), "{id}.x");
            assert_eq!(persisted[id]["y"].as_f64(), point["y"].as_f64(), "{id}.y");
        }
    }

    // parity: learnharness/app/api/graph/render-settings/route.ts:19-31 +
    // learnharness/src/store/render-settings.ts:20-42 +
    // learnharness/tests/schema-stamps.test.ts:73-80,103-110 — spec 03 Appendix A.
    // NOTE: the route returns the settings BARE (code), despite its doc
    // comment's `{settings}` — see the handler docs.
    #[tokio::test]
    async fn render_settings_first_boot_put_round_trip_and_corrupt() {
        let (app, _dir, data_dir) = app_with(None, None).await;
        let r = test_router(&app);
        let file = data_dir.join("graph").join("render-settings.json");

        // first boot → 200 null, and reading writes nothing (no file,
        // no format sidecar — lazy stamp is write-side only)
        let (status, value) =
            call_json(r.clone(), request("GET", "/graph/render-settings", None)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value, Value::Null);
        assert!(!file.exists());
        assert!(!data_dir.join("graph/format.json").exists());

        // invalid JSON → the route's lowercase 400
        let (status, value) = call_json(
            r.clone(),
            raw_request("PUT", "/graph/render-settings", b"{bad".to_vec()),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(value, json!({ "error": "invalid JSON body" }));
        assert!(!file.exists());

        // PUT sanitizes (999 snaps to the ladder top, 12) and persists
        // tab-indented, stamping the family sidecar
        let (status, value) = call_json(
            r.clone(),
            request(
                "PUT",
                "/graph/render-settings",
                Some(json!({ "sizeUnits": "world", "nodeSize": 999 })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value["sizeUnits"], "world");
        assert_eq!(value["nodeSize"], 12);
        assert_eq!(value["regions"]["blur"], 40);
        let on_disk = std::fs::read_to_string(&file).unwrap();
        assert!(on_disk.starts_with("{\n\t"), "tab-indented: {on_disk:?}");
        assert_eq!(serde_json::from_str::<Value>(&on_disk).unwrap(), value);
        assert_eq!(
            serde_json::from_str::<Value>(
                &std::fs::read_to_string(data_dir.join("graph/format.json")).unwrap()
            )
            .unwrap()["version"],
            1
        );

        // GET now returns the same bare settings
        let (status, value2) =
            call_json(r.clone(), request("GET", "/graph/render-settings", None)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value2, value);

        // corrupt file → 200 null again (never crash the view)
        std::fs::write(&file, b"not json").unwrap();
        let (status, value3) =
            call_json(r.clone(), request("GET", "/graph/render-settings", None)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value3, Value::Null);
    }

    // parity: learnharness/app/api/graph/nodes/[id]/route.ts:20-27 +
    // learnharness/tests/graph.test.ts:1099-1150 — spec 03 Appendix A
    #[tokio::test]
    async fn node_delete_404_success_and_running_shape() {
        let (app, _dir, data_dir) = app_with(None, None).await;
        let r = test_router(&app);

        // unknown node → 404 {error, code}
        let (status, value) =
            call_json(r.clone(), request("DELETE", "/graph/nodes/n_missing", None)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            value,
            json!({ "error": "No such node", "code": "not_found" })
        );

        // the 409 mapping, pinned at the wire shape (forcing a live
        // extraction row needs the admission gate; the refusal itself
        // is pinned in lh-server's deletion tests)
        let response = node_delete_response(NodeDeleteOutcome::ExtractionRunning);
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let bytes = to_bytes(response.into_body(), 1 << 10).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({
                "error": "An extraction is running — try again when it finishes",
                "code": "extraction_running"
            })
        );

        // success: full death kills the node and its touching chain
        let graph = lh_store::GraphStore::new(&data_dir);
        for id in ["n_a", "n_b"] {
            graph
                .append_node(&lh_core::graph::GraphNode {
                    id: id.into(),
                    name: id.into(),
                    statement: format!("{id} statement"),
                    created_at: "2026-10-06T00:00:00.000Z".into(),
                    ..Default::default()
                })
                .unwrap();
        }
        graph
            .append_chain(&lh_core::graph::GraphChain {
                id: "arg_chain1".into(),
                premises: vec!["n_a".into()],
                conclusion: "n_b".into(),
                created_at: "2026-10-06T00:00:00.000Z".into(),
                ..Default::default()
            })
            .unwrap();
        let (status, value) =
            call_json(r.clone(), request("DELETE", "/graph/nodes/n_a", None)).await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value["stats"], json!({ "chainsRemoved": 1 }));
        assert!(value["graphRevision"].is_number());
        assert_eq!(value.get("error"), None);

        // and it stays deleted
        let (status, value) =
            call_json(r.clone(), request("DELETE", "/graph/nodes/n_a", None)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(value["code"], "not_found");
    }

    // parity: learnharness/app/api/graph/coverage/extract/route.ts:22-73 +
    // learnharness/tests/extraction-triggers-and-routes.test.ts:52-84 —
    // spec 03 Appendix A
    #[tokio::test]
    async fn extract_validation_and_readiness_refusals() {
        let (app, _dir, data_dir) = app_with(None, None).await;
        let r = test_router(&app);

        // invalid JSON → this route's capital-I 400
        let (status, value) = call_json(
            r.clone(),
            raw_request("POST", "/graph/coverage/extract", b"{bad json".to_vec()),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(value, json!({ "error": "Invalid JSON body" }));

        // shape gate: null / array / empty or missing chatId
        for raw in ["null", "[]", "{\"chatId\":\"\"}", "{}"] {
            let (status, value) = call_json(
                r.clone(),
                raw_request("POST", "/graph/coverage/extract", raw.as_bytes().to_vec()),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{raw}");
            assert_eq!(
                value,
                json!({ "error": "Body must be {chatId: string}" }),
                "{raw}"
            );
        }

        // unknown chat → 404 (before any admission)
        let (status, value) = call_json(
            r.clone(),
            request(
                "POST",
                "/graph/coverage/extract",
                Some(json!({ "chatId": "chat_missing" })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(value, json!({ "error": "Unknown chat" }));

        // practice session → 400 (route pre-check)
        seed_chat(
            &data_dir,
            "chat_practice",
            true,
            vec![teacher("t1", "drill content")],
        );
        let (status, value) = call_json(
            r.clone(),
            request(
                "POST",
                "/graph/coverage/extract",
                Some(json!({ "chatId": "chat_practice" })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            value,
            json!({ "error": "Practice sessions do not extract into the knowledge graph." })
        );

        // teach chat with uncovered content, no models configured →
        // 503 models_not_configured envelope (missing the cheap tier)
        seed_chat(
            &data_dir,
            "chat_teach",
            false,
            vec![teacher("t1", "Alpha is a concept.")],
        );
        let (status, value) = call_json(
            r.clone(),
            request(
                "POST",
                "/graph/coverage/extract",
                Some(json!({ "chatId": "chat_teach" })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            value,
            json!({
                "error": "No model configured — set up your models first",
                "code": "models_not_configured",
                "missing": ["cheap"]
            })
        );
        let cov = app.session_coverage("chat_teach").expect("coverage");
        assert!(!cov.running);

        // configured but keyless → the key gate fires before engine
        // resolution (even for a model id absent from any catalog)
        write_settings(
            &data_dir,
            json!({
                "version": 1,
                "models": { "cheap": { "model": { "provider": "openai", "id": "fixture-not-in-catalog" } } }
            }),
        );
        let (status, value) = call_json(
            r.clone(),
            request(
                "POST",
                "/graph/coverage/extract",
                Some(json!({ "chatId": "chat_teach" })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(value["code"], "provider_key_missing");
        assert_eq!(value["provider"], "openai");
        assert_eq!(value["slots"], json!(["cheap"]));
        assert!(
            value["error"].as_str().unwrap().contains("key is set"),
            "{value}"
        );

        // an empty teach chat is a 200 no-op — nothing uncovered is
        // checked BEFORE readiness (the TS route test pins this order)
        seed_chat(&data_dir, "chat_empty", false, vec![]);
        let (status, value) = call_json(
            r.clone(),
            request(
                "POST",
                "/graph/coverage/extract",
                Some(json!({ "chatId": "chat_empty" })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value, json!({ "started": false }));
    }

    fn tool_call(id: &str, name: &str, args: Value) -> Value {
        json!({"type": "toolCall", "id": id, "name": name, "arguments": args})
    }

    fn faux_step(content: Vec<Value>) -> FauxStep {
        FauxStep {
            content,
            ..Default::default()
        }
    }

    // parity: learnharness/tests/extraction-triggers-and-routes.test.ts:138-180
    // (202 started, single-flight 409, then 200 no-op once covered)
    #[tokio::test]
    async fn extract_started_202_then_covered_noop() {
        let extractor = FauxScript {
            steps: vec![faux_step(vec![tool_call(
                "call_1",
                "submit_findings",
                json!({
                    "propositions": [
                        {"id": "p1", "name": "Alpha", "statement": "Alpha is the foundation.", "messageId": "t1"}
                    ],
                    "chains": []
                }),
            )])],
        };
        let auditor = FauxScript {
            steps: vec![faux_step(vec![tool_call(
                "rev_1",
                "submit_review",
                json!({ "links": [] }),
            )])],
        };
        let mut scripts: HashMap<String, VecDeque<FauxScript>> = HashMap::new();
        scripts.insert("extractor".into(), VecDeque::from(vec![extractor]));
        scripts.insert("auditor".into(), VecDeque::from(vec![auditor]));
        let scripts = Some(Arc::new(Mutex::new(scripts)));

        let (app, _dir, data_dir) = app_with(scripts, None).await;
        // both stages resolve the cheap tier; the faux provider is
        // keyless-configured (provider_key_present("faux") == true)
        write_settings(
            &data_dir,
            json!({
                "version": 1,
                "models": { "cheap": { "model": { "provider": "faux", "id": "faux" } } }
            }),
        );
        seed_chat(
            &data_dir,
            "chat_run",
            false,
            vec![
                json!({"id": "u1", "role": "user", "content": "teach me", "timestamp": 1}),
                teacher("t1", "Alpha is the foundation of everything here."),
            ],
        );
        let r = test_router(&app);

        let (status, value) = call_json(
            r.clone(),
            request(
                "POST",
                "/graph/coverage/extract",
                Some(json!({ "chatId": "chat_run" })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{value}");
        assert_eq!(value, json!({ "started": true }));

        // fire-and-forget: wait for the run to checkpoint coverage
        wait_until("extraction run to settle", || {
            app.session_coverage("chat_run")
                .map(|c| !c.running && c.uncovered_count == 0)
                .unwrap_or(false)
        })
        .await;

        // covered now → 200 {started:false}, no re-run
        let (status, value) = call_json(
            r,
            request(
                "POST",
                "/graph/coverage/extract",
                Some(json!({ "chatId": "chat_run" })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value, json!({ "started": false }));
    }

    // parity: learnharness/app/api/graph/coverage/extract/route.ts:45-47
    // (already_running → 409). The prepare gate holds admission under
    // a queued row so the single-flight window is deterministic.
    #[tokio::test]
    async fn extract_already_running_409() {
        let gate = Arc::new(Mutex::new(None::<tokio::sync::oneshot::Receiver<()>>));
        let (gate_tx, gate_rx) = tokio::sync::oneshot::channel::<()>();
        *gate.lock().unwrap() = Some(gate_rx);
        let prepare: PrepareStages = {
            let gate = gate.clone();
            Arc::new(move || {
                let rx = gate.lock().unwrap().take().expect("prepare called once");
                Box::pin(async move {
                    rx.await.map_err(|_| Aborted)?;
                    Ok(())
                }) as Pin<Box<dyn Future<Output = Result<(), Aborted>> + Send>>
            })
        };

        let (app, _dir, data_dir) = app_with(None, Some(prepare)).await;
        seed_chat(
            &data_dir,
            "chat_busy",
            false,
            vec![teacher("t1", "Alpha is a concept.")],
        );
        let r = test_router(&app);

        // first POST: admission parks at the prepare gate
        let first = {
            let r = r.clone();
            tokio::spawn(async move {
                r.oneshot(request(
                    "POST",
                    "/graph/coverage/extract",
                    Some(json!({ "chatId": "chat_busy" })),
                ))
                .await
                .expect("first extract oneshot")
            })
        };
        wait_until("queued extraction row", || {
            !app.extraction_statuses().is_empty()
        })
        .await;

        // second POST for the same chat → already running
        let (status, value) = call_json(
            r.clone(),
            request(
                "POST",
                "/graph/coverage/extract",
                Some(json!({ "chatId": "chat_busy" })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            value,
            json!({ "error": "An extraction run is already in flight for this session" })
        );

        // release the gate: admission proceeds and refuses on the
        // missing cheap model (no settings written in this app)
        let _ = gate_tx.send(());
        let response = tokio::time::timeout(Duration::from_secs(20), first)
            .await
            .expect("first extract timed out")
            .expect("first extract task panicked");
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let bytes = to_bytes(response.into_body(), 1 << 10).await.unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["code"], "models_not_configured");
    }
}
