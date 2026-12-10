//! Jobs/activity routes: the per-chat jobs poll, the dock's activity
//! feed, and the uniform abort control.
//! parity: `app/api/jobs/route.ts`, `app/api/activity/route.ts`,
//! `app/api/activity/abort/route.ts` over
//! `src/server/observability.ts` (`activityFeed`),
//! `src/server/plugin-worker-activity.ts` (`abortPluginWorkerActivity`),
//! `src/server/turn-runs.ts` (`abortTurn`), `src/server/jobs.ts`
//! (`listJobs`, `abortJob`) — spec 03 §4.7-4.8, Appendix A.

use std::collections::{HashMap, HashSet};

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use lh_server::app_h3a::ActivityPluginWorker;
use lh_server::jobs::AbortJobOutcome;
use lh_server::{App, ExtractionKind, RunningExtractionView};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::body::parse_json_body_strict;
use crate::error::err;
use crate::HttpState;

fn ok(value: Value) -> Response {
    (StatusCode::OK, Json(value)).into_response()
}

fn abort_outcome(status: StatusCode, reason: &str) -> Response {
    (status, Json(json!({ "ok": false, "reason": reason }))).into_response()
}

/// TS `/^[A-Za-z0-9_-]+$/` (`app/api/jobs/route.ts:19`).
fn chat_id_valid(chat_id: &str) -> bool {
    !chat_id.is_empty()
        && chat_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// TS `/^[A-Za-z0-9:_-]+$/` (`app/api/activity/abort/route.ts:33`).
fn abort_id_valid(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-'))
}

#[derive(Debug, Deserialize)]
pub struct JobsQuery {
    #[serde(rename = "chatId")]
    pub chat_id: Option<String>,
}

/// `GET /api/jobs?chatId=…` — parity: `app/api/jobs/route.ts:14-22`.
/// The job list itself carries `listJobs`' recovery sweep
/// (`App::list_jobs`); records serialize exactly as stored
/// (`JobRecord` is the ordered on-disk map, `src/core/contracts/
/// jobs.ts:34-61`).
pub async fn get_jobs(State(state): State<HttpState>, Query(query): Query<JobsQuery>) -> Response {
    let Some(chat_id) = query.chat_id.as_deref().filter(|id| !id.is_empty()) else {
        return err(
            StatusCode::BAD_REQUEST,
            "chatId query parameter is required",
        );
    };
    if !chat_id_valid(chat_id) {
        return err(StatusCode::BAD_REQUEST, "Invalid chatId");
    }
    let jobs = state.app.list_jobs(chat_id);
    let jobs_value = Value::Array(
        jobs.iter()
            .map(|job| serde_json::to_value(job).unwrap_or(Value::Null))
            .collect(),
    );
    ok(json!({
        "jobs": jobs_value,
        "turnInFlight": state.app.is_running(chat_id),
    }))
}

/// One plugin-worker row in TS key order: the metadata pick
/// (`id, definitionId, status, createdAt, updatedAt, activity,
/// model, usage` — `src/agent/plugin-workers.ts:16-17`, picked at
/// `:96-97`; undefined values drop from the JSON), then `taskId,
/// pluginId, title` (`plugin-worker-activity.ts:50-54`), then the
/// feed's `costUsd, contextLimit` (`observability.ts:133-134`).
fn plugin_worker_value(worker: &ActivityPluginWorker, id: &str) -> Value {
    let row = &worker.row;
    let mut obj = Map::new();
    obj.insert("id".into(), Value::String(id.to_string()));
    obj.insert(
        "definitionId".into(),
        Value::String(row.definition_id.clone()),
    );
    obj.insert("status".into(), Value::String(row.status.clone()));
    obj.insert("createdAt".into(), Value::String(row.created_at.clone()));
    obj.insert("updatedAt".into(), Value::String(row.updated_at.clone()));
    if let Some(activity) = &row.activity {
        obj.insert("activity".into(), Value::String(activity.clone()));
    }
    if let Some(model) = &row.model {
        obj.insert("model".into(), model.clone());
    }
    if let Some(usage) = &row.usage {
        obj.insert("usage".into(), usage.clone());
    }
    obj.insert("taskId".into(), Value::String(row.task_id.clone()));
    obj.insert("pluginId".into(), Value::String(worker.plugin_id.clone()));
    obj.insert(
        "title".into(),
        Value::String(format!("{} · {}", worker.plugin_name, row.definition_id)),
    );
    obj.insert(
        "costUsd".into(),
        worker.cost_usd.map(Value::from).unwrap_or(Value::Null),
    );
    obj.insert(
        "contextLimit".into(),
        worker.context_limit.map(Value::from).unwrap_or(Value::Null),
    );
    Value::Object(obj)
}

/// One extraction row in TS key order (`observability.ts:112-125`):
/// `id, chatId, sessionId?, part?, title, phase, startedAt`. The
/// `sessionId` rides only for a chat-kind run whose chat still
/// exists; the title is the run label, else the chat title, else
/// the bare source id, with the `· i/n` chunk suffix.
fn extraction_value(run: &RunningExtractionView, chats: &HashMap<String, String>) -> Value {
    let id = match run.part {
        Some((i, _)) => format!("{}#{i}", run.chat_id),
        None => run.chat_id.clone(),
    };
    let base = match &run.label {
        Some(label) => label.clone(),
        None => chats
            .get(&run.chat_id)
            .cloned()
            .unwrap_or_else(|| run.chat_id.clone()),
    };
    let title = match run.part {
        Some((i, n)) => format!("{base} · {i}/{n}"),
        None => base,
    };
    let mut obj = Map::new();
    obj.insert("id".into(), Value::String(id));
    obj.insert("chatId".into(), Value::String(run.chat_id.clone()));
    if run.kind == ExtractionKind::Chat && chats.contains_key(&run.chat_id) {
        obj.insert("sessionId".into(), Value::String(run.chat_id.clone()));
    }
    if let Some((i, n)) = run.part {
        obj.insert("part".into(), json!({ "i": i, "n": n }));
    }
    obj.insert("title".into(), Value::String(title));
    obj.insert(
        "phase".into(),
        Value::String(run.phase.as_str().to_string()),
    );
    obj.insert("startedAt".into(), Value::from(run.started_at));
    Value::Object(obj)
}

/// `GET /api/activity` — parity: `app/api/activity/route.ts:12-14`
/// over `activityFeed` (`src/server/observability.ts:90-144`):
/// running jobs across all chats (record spread, then `costUsd,
/// title, contextLimit`, oldest `updatedAt` first), standalone
/// plugin workers (linked native plugin jobs deduplicated out,
/// `observability.ts:129-135`), in-flight extractions (oldest
/// first), and the graph revision stamp.
pub async fn get_activity(State(state): State<HttpState>) -> Response {
    let app: &App = &state.app;

    let jobs = app.activity_feed();
    let mut linked: HashSet<String> = HashSet::new();
    let mut job_values: Vec<Value> = Vec::with_capacity(jobs.len());
    for job in &jobs {
        if job.job.kind() == "plugin" {
            if let Some(plugin) = job.job.plugin() {
                if let Some(task_id) = &plugin.task_id {
                    linked.insert(format!("{}:{task_id}", plugin.plugin_id));
                }
            }
        }
        let mut obj = job.job.0.clone();
        obj.insert(
            "costUsd".into(),
            job.cost_usd.map(Value::from).unwrap_or(Value::Null),
        );
        obj.insert("title".into(), Value::String(job.title.clone()));
        obj.insert(
            "contextLimit".into(),
            job.context_limit.map(Value::from).unwrap_or(Value::Null),
        );
        job_values.push(Value::Object(obj));
    }

    let mut worker_values: Vec<Value> = Vec::new();
    for worker in app.plugin_worker_activities() {
        let id = format!("{}:{}", worker.plugin_id, worker.row.task_id);
        if linked.contains(&id) {
            continue;
        }
        worker_values.push(plugin_worker_value(&worker, &id));
    }

    let chats: HashMap<String, String> = app
        .list_chats()
        .map(|list| list.into_iter().map(|chat| (chat.id, chat.title)).collect())
        .unwrap_or_default();
    let mut runs = app.extraction_statuses();
    runs.sort_by_key(|run| run.started_at);
    let extraction_values: Vec<Value> = runs
        .iter()
        .map(|run| extraction_value(run, &chats))
        .collect();

    ok(json!({
        "jobs": job_values,
        "pluginWorkers": worker_values,
        "extractions": extraction_values,
        "graphRevision": app.graph_revision(),
    }))
}

/// TS abort-route body gate string (`app/api/activity/abort/
/// route.ts:31`), verbatim.
const ABORT_BODY_ERROR: &str =
    "Body must be {kind: \"job\"|\"plugin-worker\"|\"extraction\"|\"turn\", id: string}";

/// `POST /api/activity/abort` — parity:
/// `app/api/activity/abort/route.ts:22-58`. Invalid JSON and the
/// kind/id gate answer before any mechanism runs; outcomes mirror
/// TS exactly (job 404/409, plugin-worker 404, turn 409, extraction
/// idempotent 200).
pub async fn post_activity_abort(State(state): State<HttpState>, body: Bytes) -> Response {
    let Some(value) = parse_json_body_strict(&body) else {
        return err(StatusCode::BAD_REQUEST, "Invalid JSON body");
    };
    let kind = value.get("kind").and_then(Value::as_str);
    let id = value.get("id").and_then(Value::as_str);
    let (Some(kind), Some(id)) = (kind, id) else {
        return err(StatusCode::BAD_REQUEST, ABORT_BODY_ERROR);
    };
    if !matches!(kind, "job" | "plugin-worker" | "extraction" | "turn") || id.is_empty() {
        return err(StatusCode::BAD_REQUEST, ABORT_BODY_ERROR);
    }
    if !abort_id_valid(id) {
        return err(StatusCode::BAD_REQUEST, "Invalid id");
    }
    match kind {
        "job" => match state.app.abort_job(id) {
            AbortJobOutcome::Done => ok(json!({ "ok": true })),
            AbortJobOutcome::NotFound => abort_outcome(StatusCode::NOT_FOUND, "not_found"),
            AbortJobOutcome::NotRunning => abort_outcome(StatusCode::CONFLICT, "not_running"),
        },
        "plugin-worker" => match state.app.abort_plugin_worker_activity(id) {
            Ok(true) => ok(json!({ "ok": true })),
            Ok(false) => abort_outcome(StatusCode::NOT_FOUND, "not_found"),
            // TS propagates cancellation/storage failures out of the
            // route (plugin-worker-activity.ts:65-74) — never a fake
            // "absent" answer.
            Err(message) => err(StatusCode::INTERNAL_SERVER_ERROR, &message),
        },
        "turn" => {
            if state.app.abort_turn(id).await {
                ok(json!({ "ok": true }))
            } else {
                abort_outcome(StatusCode::CONFLICT, "not_running")
            }
        }
        // "extraction": idempotent by design — aborting with nothing
        // in flight is success (route.ts:54-57).
        _ => {
            state.app.abort_extraction(id);
            ok(json!({ "ok": true }))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use axum::routing::{get, post};
    use axum::Router;
    use lh_core::jobs::CreateJobInit;
    use lh_pi_client::SidecarConfig;
    use lh_pi_protocol::{FauxScript, FauxStep};
    use lh_server::{App, AppConfig, AppEvent};
    use serde_json::{json, Map, Value};
    use tower::ServiceExt;

    use super::{get_activity, get_jobs, post_activity_abort};
    use crate::HttpState;

    fn text_step(text: &str) -> FauxScript {
        FauxScript {
            steps: vec![FauxStep {
                content: vec![json!({"type": "text", "text": text})],
                ..Default::default()
            }],
        }
    }

    async fn app_with(scripts: Vec<FauxScript>) -> (App, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let config = AppConfig {
            data_dir: dir.path().join("data"),
            auth_file: dir.path().join("auth.json"),
            sidecar: SidecarConfig::discover(),
            faux_scripts: Some(Arc::new(Mutex::new(VecDeque::from(scripts)))),
            job_faux_scripts: None,
            enable_compaction: true,
            enable_extraction: true,
            prepare_stages: None,
        };
        (App::start(config).await.expect("start"), dir)
    }

    /// This module's own test router (the production route table
    /// mounts these handlers under `/api`; see `routes.rs`).
    fn test_router(app: &App) -> Router {
        Router::new()
            .route("/api/jobs", get(get_jobs))
            .route("/api/activity", get(get_activity))
            .route("/api/activity/abort", post(post_activity_abort))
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

    fn raw_post(path: &str, bytes: Vec<u8>) -> Request<Body> {
        Request::builder()
            .method("POST")
            .uri(format!("http://localhost{path}"))
            .header("content-type", "application/json")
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

    use axum::http::StatusCode;

    // parity: learnharness/app/api/jobs/route.ts:16-21 — missing or
    // empty chatId is "required"; a malformed one is "Invalid
    // chatId"; a well-formed unknown chat lists empty.
    #[tokio::test]
    async fn jobs_missing_and_invalid_chat_id() {
        let (app, _dir) = app_with(vec![]).await;
        let r = test_router(&app);

        for path in ["/api/jobs", "/api/jobs?chatId="] {
            let (status, value) = call_json(r.clone(), request("GET", path, None)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
            assert_eq!(
                value,
                json!({ "error": "chatId query parameter is required" })
            );
        }
        for path in [
            "/api/jobs?chatId=bad%20id",
            "/api/jobs?chatId=bad.id",
            "/api/jobs?chatId=bad/id",
            "/api/jobs?chatId=bad:id",
        ] {
            let (status, value) = call_json(r.clone(), request("GET", path, None)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
            assert_eq!(value, json!({ "error": "Invalid chatId" }));
        }

        let (status, value) =
            call_json(r, request("GET", "/api/jobs?chatId=chat_nope", None)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value, json!({ "jobs": [], "turnInFlight": false }));
    }

    async fn settled(rx: &mut tokio::sync::broadcast::Receiver<AppEvent>, chat: &str) {
        loop {
            match tokio::time::timeout(Duration::from_secs(30), rx.recv()).await {
                Ok(Ok(AppEvent::TurnSettled { chat_id, .. })) if chat_id == chat => return,
                Ok(Ok(_)) => {}
                other => panic!("turn never settled: {other:?}"),
            }
        }
    }

    // parity: learnharness/app/api/jobs/route.ts:22 — `{jobs,
    // turnInFlight}`; turnInFlight tracks the running turn, then
    // settles back to false (spec 03 §4.8).
    #[tokio::test]
    async fn jobs_empty_and_turn_in_flight_tracks_running_turn() {
        let (app, _dir) = app_with(vec![text_step("hello")]).await;
        let r = test_router(&app);
        let created = app.create_session(None, None, None).unwrap();
        let path = format!("/api/jobs?chatId={}", created.id);

        let (status, value) = call_json(r.clone(), request("GET", &path, None)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value, json!({ "jobs": [], "turnInFlight": false }));

        let mut rx = app.subscribe();
        app.send_message(&created.id, "hi".into()).await.unwrap();
        let mut saw_in_flight = false;
        for _ in 0..500 {
            let (status, value) = call_json(r.clone(), request("GET", &path, None)).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(value["jobs"], json!([]));
            if value["turnInFlight"] == true {
                saw_in_flight = true;
                break;
            }
            if !app.is_running(&created.id) {
                break;
            }
        }
        assert!(saw_in_flight, "turnInFlight must observe the running turn");
        settled(&mut rx, &created.id).await;

        let (status, value) = call_json(r, request("GET", &path, None)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value, json!({ "jobs": [], "turnInFlight": false }));
    }

    // parity: learnharness/src/core/contracts/jobs.ts:34-61 —
    // records serialize exactly as stored, key order included
    // (store create order: id, kind, chatId, toolCallId, input,
    // status, activity, createdAt, updatedAt).
    #[tokio::test]
    async fn jobs_list_serializes_stored_records_verbatim() {
        let (app, dir) = app_with(vec![]).await;
        let r = test_router(&app);
        let created = app.create_session(None, None, None).unwrap();
        let store = lh_store::JobStore::new(&dir.path().join("data"));
        let job = store
            .create_job(CreateJobInit {
                kind: "research".to_string(),
                chat_id: created.id.clone(),
                tool_call_id: "call_1".to_string(),
                input: Some(json!({ "question": "q?" })),
                activity: None,
                plugin: None,
            })
            .unwrap();
        let mut patch = Map::new();
        patch.insert("status".to_string(), json!("done"));
        store.update_job(job.id(), &patch).unwrap();

        let (status, value) = call_json(
            r,
            request("GET", &format!("/api/jobs?chatId={}", created.id), None),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value["turnInFlight"], false);
        let jobs = value["jobs"].as_array().unwrap();
        assert_eq!(jobs.len(), 1);
        let record = jobs[0].as_object().unwrap();
        let keys: Vec<&str> = record.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "id",
                "kind",
                "chatId",
                "toolCallId",
                "input",
                "status",
                "activity",
                "createdAt",
                "updatedAt"
            ]
        );
        assert_eq!(record["id"], job.id());
        assert_eq!(record["kind"], "research");
        assert_eq!(record["chatId"], created.id);
        assert_eq!(record["toolCallId"], "call_1");
        assert_eq!(record["input"], json!({ "question": "q?" }));
        assert_eq!(record["status"], "done");
        assert_eq!(record["activity"], "starting");
    }

    // parity: learnharness/app/api/activity/route.ts:12-14 +
    // src/server/observability.ts:90-144 — the idle feed's exact
    // key order and empty slices (cf. tests/activity-feed.test.ts:52).
    #[tokio::test]
    async fn activity_empty_shape() {
        let (app, _dir) = app_with(vec![]).await;
        let r = test_router(&app);
        let (status, value) = call_json(r, request("GET", "/api/activity", None)).await;
        assert_eq!(status, StatusCode::OK, "{value}");
        let keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            ["jobs", "pluginWorkers", "extractions", "graphRevision"]
        );
        assert_eq!(value["jobs"], json!([]));
        assert_eq!(value["pluginWorkers"], json!([]));
        assert_eq!(value["extractions"], json!([]));
        assert!(value["graphRevision"].is_number(), "{value}");
    }

    // parity: learnharness/app/api/activity/abort/route.ts:24-35 —
    // invalid JSON, the kind/id body gate (exact string), then the
    // id regex; cf. tests/plugin-worker-activity.test.tsx:199-200.
    #[tokio::test]
    async fn abort_validation_laws() {
        let (app, _dir) = app_with(vec![]).await;
        let r = test_router(&app);
        const BODY_ERROR: &str =
            "Body must be {kind: \"job\"|\"plugin-worker\"|\"extraction\"|\"turn\", id: string}";

        let (status, value) = call_json(
            r.clone(),
            raw_post("/api/activity/abort", b"not json".to_vec()),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(value, json!({ "error": "Invalid JSON body" }));

        for bad in [
            json!({}),
            json!({ "kind": "job" }),
            json!({ "id": "job_1" }),
            json!({ "kind": "unknown", "id": "x" }),
            json!({ "kind": "job", "id": "" }),
            json!({ "kind": "job", "id": 7 }),
            json!({ "kind": 7, "id": "job_1" }),
            json!(["job", "job_1"]),
            Value::Null,
        ] {
            let (status, value) = call_json(
                r.clone(),
                request("POST", "/api/activity/abort", Some(bad.clone())),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
            assert_eq!(value, json!({ "error": BODY_ERROR }), "{bad}");
        }

        for bad_id in ["../invalid", "bad/id", "bad id", "bad.id"] {
            let (status, value) = call_json(
                r.clone(),
                request(
                    "POST",
                    "/api/activity/abort",
                    Some(json!({ "kind": "plugin-worker", "id": bad_id })),
                ),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_id}");
            assert_eq!(value, json!({ "error": "Invalid id" }));
        }
    }

    // parity: learnharness/app/api/activity/abort/route.ts:37-44 —
    // job not_found → 404, not_running → 409 (cf.
    // tests/plugin-worker-activity.test.tsx:208-212).
    #[tokio::test]
    async fn abort_job_not_found_and_not_running() {
        let (app, dir) = app_with(vec![]).await;
        let r = test_router(&app);

        let (status, value) = call_json(
            r.clone(),
            request(
                "POST",
                "/api/activity/abort",
                Some(json!({ "kind": "job", "id": "job_absent" })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(value, json!({ "ok": false, "reason": "not_found" }));

        let created = app.create_session(None, None, None).unwrap();
        let store = lh_store::JobStore::new(&dir.path().join("data"));
        let job = store
            .create_job(CreateJobInit {
                kind: "research".to_string(),
                chat_id: created.id.clone(),
                tool_call_id: "call_done".to_string(),
                input: None,
                activity: None,
                plugin: None,
            })
            .unwrap();
        let mut patch = Map::new();
        patch.insert("status".to_string(), json!("done"));
        store.update_job(job.id(), &patch).unwrap();

        let (status, value) = call_json(
            r,
            request(
                "POST",
                "/api/activity/abort",
                Some(json!({ "kind": "job", "id": job.id() })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(value, json!({ "ok": false, "reason": "not_running" }));
    }

    // parity: learnharness/app/api/activity/abort/route.ts:45-57 —
    // plugin-worker unknown → 404 (plugin-worker-activity.ts:66-74),
    // turn not running → 409 (turn-runs.ts:85-90), extraction
    // idempotent 200 with nothing in flight.
    #[tokio::test]
    async fn abort_plugin_worker_turn_and_extraction_outcomes() {
        let (app, _dir) = app_with(vec![]).await;
        let r = test_router(&app);

        for id in ["nope:task1", "task1"] {
            let (status, value) = call_json(
                r.clone(),
                request(
                    "POST",
                    "/api/activity/abort",
                    Some(json!({ "kind": "plugin-worker", "id": id })),
                ),
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{id}");
            assert_eq!(value, json!({ "ok": false, "reason": "not_found" }));
        }

        let (status, value) = call_json(
            r.clone(),
            request(
                "POST",
                "/api/activity/abort",
                Some(json!({ "kind": "turn", "id": "chat_idle" })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(value, json!({ "ok": false, "reason": "not_running" }));

        let (status, value) = call_json(
            r,
            request(
                "POST",
                "/api/activity/abort",
                Some(json!({ "kind": "extraction", "id": "chat_idle" })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value, json!({ "ok": true }));
    }
}
