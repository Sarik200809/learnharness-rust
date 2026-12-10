//! Chat routes: list/create/get/rename/delete, per-chat settings,
//! images, artifact-ui, and the settled turn stream.
//! parity: `app/api/chats/route.ts`, `app/api/chats/[id]/route.ts`,
//! `.../settings/route.ts`, `.../images/[snapshotId]/route.ts`,
//! `.../artifact-ui/route.ts`, `.../stream/route.ts` — spec 03
//! Appendix A.

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use lh_core::chat::ChatRecord;
use lh_server::{App, AppError, ChatDeleteMode, ChatDeleteOutcome, ChatSettingsOutcome, ModelRef};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::body::parse_json_body;
use crate::error::{err, err_code, from_app_error};
use crate::HttpState;

fn ok(value: Value) -> Response {
    (StatusCode::OK, Json(value)).into_response()
}

/// Load a chat or answer the route's 404 (the TS routes check
/// existence before body validation, so handlers call this first).
fn require_chat(app: &App, id: &str, msg: &str) -> Result<ChatRecord, Response> {
    app.load_chat(id).map_err(|e| match e {
        AppError::NotFound => err(StatusCode::NOT_FOUND, msg),
        other => from_app_error(&other, msg),
    })
}

/// TS `SessionPricing` wire shape (`src/core/prices.ts:7-14,78-91`):
/// `{cost, unpriced, subscription?, subscriptionProviders?, turnCosts}`.
fn pricing_value(pricing: Option<&lh_server::SessionPricing>) -> Value {
    let Some(pricing) = pricing else {
        return json!({ "cost": 0, "unpriced": 0, "turnCosts": {} });
    };
    let mut obj = Map::new();
    obj.insert("cost".into(), json!(pricing.cost));
    obj.insert("unpriced".into(), json!(pricing.unpriced));
    if let Some(subscription) = pricing.subscription {
        obj.insert("subscription".into(), json!(subscription));
        obj.insert(
            "subscriptionProviders".into(),
            json!(pricing.subscription_providers.clone().unwrap_or_default()),
        );
    }
    let mut turn_costs = Map::new();
    for (turn_id, dollars) in &pricing.turn_costs {
        turn_costs.insert(
            turn_id.clone(),
            dollars.map(Value::from).unwrap_or(Value::Null),
        );
    }
    obj.insert("turnCosts".into(), Value::Object(turn_costs));
    Value::Object(obj)
}

/// TS `SessionCoverage` wire shape (`src/server/chats.ts:202-214`).
fn coverage_value(coverage: Option<&lh_server::SessionCoverage>) -> Value {
    let Some(c) = coverage else {
        return Value::Null;
    };
    json!({
        "totalMessages": c.total_messages,
        "coveredCount": c.covered_count,
        "uncoveredCount": c.uncovered_count,
        "coveredTokens": c.covered_tokens,
        "uncoveredTokens": c.uncovered_tokens,
        "running": c.running,
        "lastFoldedAt": c.last_folded_at,
        "lastError": c.last_error,
    })
}

/// `GET /api/chats` — record summaries plus live `busy`/`compacting`.
/// parity: `app/api/chats/route.ts:13-20` (the merge point) over
/// `listChats` (`src/store/chats.ts:81-127`: record fields minus
/// messages/tree/turns/extractions/imageSnapshots/sideChats, kind
/// normalized, messageCount, phase, pending flags).
pub async fn list_chats(State(state): State<HttpState>) -> Response {
    let summaries = match state.app.list_chats() {
        Ok(list) => list,
        Err(e) => return from_app_error(&e, "Not found"),
    };
    let mut items = Vec::with_capacity(summaries.len());
    for summary in &summaries {
        let raw = state.app.raw_record(&summary.id).unwrap_or(Value::Null);
        let mut obj = match raw {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        let message_count = obj
            .get("messages")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        for key in [
            "messages",
            "tree",
            "turns",
            "extractions",
            "imageSnapshots",
            "sideChats",
        ] {
            obj.shift_remove(key);
        }
        if !obj.contains_key("id") {
            obj.insert("id".into(), Value::String(summary.id.clone()));
        }
        if !obj.contains_key("title") {
            obj.insert("title".into(), Value::String(summary.title.clone()));
        }
        if !obj.contains_key("updatedAt") {
            obj.insert(
                "updatedAt".into(),
                Value::String(summary.updated_at.clone()),
            );
        }
        obj.insert(
            "kind".into(),
            Value::String(if summary.practice {
                "practice".into()
            } else {
                "teach".into()
            }),
        );
        obj.insert("messageCount".into(), Value::from(message_count));
        let phase = state
            .app
            .view(&summary.id)
            .map(|v| v.phase.to_string())
            .unwrap_or_else(|_| "teach".to_string());
        obj.insert("phase".into(), Value::String(phase));
        obj.insert(
            "pendingQuestion".into(),
            Value::Bool(summary.pending_question),
        );
        obj.insert(
            "pendingProblem".into(),
            Value::Bool(summary.pending_problem),
        );
        obj.insert("busy".into(), Value::Bool(summary.busy));
        obj.insert(
            "compacting".into(),
            Value::Bool(state.app.compaction_in_flight(&summary.id)),
        );
        items.push(Value::Object(obj));
    }
    ok(json!({ "chats": items }))
}

/// `POST /api/chats` — record-only creation. parity:
/// `app/api/chats/route.ts:22-71` (invalid JSON reads as `{}`).
pub async fn create_chat(State(state): State<HttpState>, body: Bytes) -> Response {
    let value = parse_json_body(&body);
    let title = value
        .get("title")
        .and_then(Value::as_str)
        .map(str::to_string);
    let kind = if value.get("kind").and_then(Value::as_str) == Some("practice") {
        Some(lh_core::chat::ChatKind::Practice)
    } else {
        None
    };
    // TS pick filter (:50-61): objects whose id/name/statement are all
    // strings, sliced to 64. This surface carries ids (see
    // `App::create_session` DEV-H1).
    let graph_context: Option<Vec<String>> = value
        .get("graphContext")
        .and_then(|g| g.get("propositions"))
        .and_then(Value::as_array)
        .map(|picks| {
            picks
                .iter()
                .filter_map(|p| {
                    let id = p.get("id").and_then(Value::as_str)?;
                    p.get("name").and_then(Value::as_str)?;
                    p.get("statement").and_then(Value::as_str)?;
                    Some(id.to_string())
                })
                .take(64)
                .collect()
        });
    match state.app.create_session(title, kind, graph_context) {
        Ok(created) => ok(json!({ "id": created.id, "title": created.title })),
        Err(e) => from_app_error(&e, "Not found"),
    }
}

#[derive(Debug, Deserialize)]
pub struct ChatQuery {
    pub view: Option<String>,
}

/// `GET /api/chats/[id]` (+`?view=stats`). parity:
/// `app/api/chats/[id]/route.ts:4-52`. Plugin availability rides as
/// empty arrays: the H1 build has no plugin registry, so the truthful
/// availability of every plugin question/problem is "none available"
/// (DEV-H1, pinned by conformance tests until the plugin host lands).
pub async fn get_chat(
    State(state): State<HttpState>,
    Path(id): Path<String>,
    Query(query): Query<ChatQuery>,
) -> Response {
    // parity: route.ts:12 — reconcile compatibility before the read
    // (skipped for ?view=stats, which returns above it in TS).
    if query.view.as_deref() != Some("stats") {
        state.app.reconcile_plugin_question_compatibility(&id).await;
    }
    let record = match require_chat(&state.app, &id, "Not found") {
        Ok(record) => record,
        Err(response) => return response,
    };
    let pricing = pricing_value(state.app.session_pricing(&id).as_ref());
    if query.view.as_deref() == Some("stats") {
        let mut obj = Map::new();
        if let Some(turns) = record.0.get("turns") {
            obj.insert("turns".into(), turns.clone());
        }
        obj.insert("pricing".into(), pricing);
        return ok(Value::Object(obj));
    }
    let mut obj = record.0;
    obj.shift_remove("imageSnapshots");
    obj.insert("pluginQuestionAvailability".into(), json!([]));
    obj.insert("pluginProblemAvailability".into(), json!([]));
    obj.insert("pricing".into(), pricing);
    obj.insert(
        "turnInFlight".into(),
        Value::Bool(state.app.is_running(&id)),
    );
    // TS `turnError: turnFailure(id)` — undefined drops the key.
    if let Some(failure) = state.app.turn_failure(&id) {
        obj.insert("turnError".into(), Value::String(failure));
    }
    obj.insert(
        "compacting".into(),
        Value::Bool(state.app.compaction_in_flight(&id)),
    );
    let coverage = state.app.session_coverage(&id);
    obj.insert("coverage".into(), coverage_value(coverage.as_ref()));
    ok(Value::Object(obj))
}

/// `PUT /api/chats/[id]` — rename. parity:
/// `app/api/chats/[id]/route.ts:61-71` (existence first, then the
/// title gate; `updatedAt` never bumps — `App::rename_chat`).
pub async fn rename_chat(
    State(state): State<HttpState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if let Err(response) = require_chat(&state.app, &id, "Not found") {
        return response;
    }
    let value = parse_json_body(&body);
    let title = match value.get("title").and_then(Value::as_str) {
        Some(title) if !title.trim().is_empty() => title.trim().to_string(),
        _ => return err(StatusCode::BAD_REQUEST, "title must be a non-empty string"),
    };
    match state.app.rename_chat(&id, &title).await {
        Ok(()) => ok(json!({ "title": title })),
        Err(e) => from_app_error(&e, "Not found"),
    }
}

#[derive(Debug, Deserialize)]
pub struct DeleteQuery {
    pub mode: Option<String>,
}

/// `DELETE /api/chats/[id]?mode=…` — parity:
/// `app/api/chats/[id]/route.ts:93-123` (the mode gate runs BEFORE
/// existence; outcomes map through `ChatDeleteOutcome`'s own
/// code/message/status).
pub async fn delete_chat(
    State(state): State<HttpState>,
    Path(id): Path<String>,
    Query(query): Query<DeleteQuery>,
) -> Response {
    let mode = match query.mode.as_deref() {
        Some("preserve-graph") => ChatDeleteMode::PreserveGraph,
        Some("delete-nodes") => ChatDeleteMode::DeleteNodes,
        _ => {
            return err_code(
                StatusCode::BAD_REQUEST,
                "mode is required and must be \"preserve-graph\" or \"delete-nodes\"",
                "bad_mode",
            )
        }
    };
    let outcome = match state.app.delete_chat_session(&id, mode).await {
        Ok(outcome) => outcome,
        Err(e) => return from_app_error(&e, "Not found"),
    };
    match outcome {
        ChatDeleteOutcome::Deleted {
            mode,
            stats,
            jobs_removed,
            graph_revision,
        } => ok(json!({
            "ok": true,
            "mode": mode.as_str(),
            "stats": serde_json::to_value(stats).unwrap_or(Value::Null),
            "jobsRemoved": jobs_removed,
            "graphRevision": graph_revision,
        })),
        other => {
            let mut obj = Map::new();
            obj.insert(
                "error".into(),
                Value::String(other.message().unwrap_or_default().to_string()),
            );
            obj.insert(
                "code".into(),
                Value::String(other.code().unwrap_or_default().to_string()),
            );
            match &other {
                ChatDeleteOutcome::TurnInFlight { job_ids }
                | ChatDeleteOutcome::JobsRunning { job_ids } => {
                    obj.insert(
                        "jobIds".into(),
                        Value::Array(job_ids.iter().map(|j| Value::String(j.clone())).collect()),
                    );
                }
                _ => {}
            }
            let status =
                StatusCode::from_u16(other.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            (status, Json(Value::Object(obj))).into_response()
        }
    }
}

/// `PUT /api/chats/[id]/settings` — replace-whole per-chat settings.
/// parity: `app/api/chats/[id]/settings/route.ts:27-48` +
/// `parseSettingsBody` (`src/server/settings-body.ts:44-75`).
pub async fn put_chat_settings(
    State(state): State<HttpState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if let Err(response) = require_chat(&state.app, &id, "Not found") {
        return response;
    }
    let value = parse_json_body(&body);
    let Some(obj) = value.as_object() else {
        return err(StatusCode::BAD_REQUEST, "Invalid JSON body");
    };
    let model_arg: Option<Option<ModelRef>> = if let Some(model) = obj.get("model") {
        let parsed = model.as_object().and_then(|m| {
            Some((
                m.get("provider").and_then(Value::as_str)?,
                m.get("id").and_then(Value::as_str)?,
            ))
        });
        match parsed {
            Some((provider, model_id)) => Some(Some(ModelRef {
                provider: provider.to_string(),
                id: model_id.to_string(),
            })),
            None => return err(StatusCode::BAD_REQUEST, "model must be {provider, id}"),
        }
    } else {
        Some(None)
    };
    let thinking_arg: Option<Option<String>> = if let Some(level) = obj.get("thinkingLevel") {
        match level.as_str() {
            Some(level) => Some(Some(level.to_string())),
            None => return err(StatusCode::BAD_REQUEST, "thinkingLevel must be a string"),
        }
    } else {
        Some(None)
    };
    match state
        .app
        .replace_chat_settings(&id, model_arg, thinking_arg)
        .await
    {
        Ok(ChatSettingsOutcome::Ok(settings)) => ok(json!({ "settings": settings })),
        Ok(ChatSettingsOutcome::UnknownProvider { error, supported })
        | Ok(ChatSettingsOutcome::UnknownModel { error, supported }) => {
            let mut body = Map::new();
            body.insert("error".into(), Value::String(error));
            if !supported.is_empty() {
                body.insert(
                    "supported".into(),
                    Value::Array(supported.into_iter().map(Value::String).collect()),
                );
            }
            (StatusCode::BAD_REQUEST, Json(Value::Object(body))).into_response()
        }
        Err(e) => from_app_error(&e, "Not found"),
    }
}

fn snapshot_id_valid(snapshot: &str) -> bool {
    snapshot.len() == 64
        && snapshot
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `GET /api/chats/[id]/images/[snapshotId]` — parity:
/// `app/api/chats/[id]/images/[snapshotId]/route.ts` (id shape first,
/// then existence; `Cache-Control: private, no-store`).
pub async fn get_image(
    State(state): State<HttpState>,
    Path((id, snapshot_id)): Path<(String, String)>,
) -> Response {
    if !snapshot_id_valid(&snapshot_id) {
        return err(StatusCode::NOT_FOUND, "Not found");
    }
    let raw = match state.app.raw_record(&id) {
        Ok(raw) => raw,
        Err(AppError::NotFound) => return err(StatusCode::NOT_FOUND, "Not found"),
        Err(e) => return from_app_error(&e, "Not found"),
    };
    let snapshot = raw
        .get("imageSnapshots")
        .and_then(Value::as_object)
        .and_then(|map| map.get(snapshot_id.as_str()))
        .cloned();
    match snapshot {
        Some(snapshot) => (
            StatusCode::OK,
            [(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            )],
            Json(snapshot),
        )
            .into_response(),
        None => err(StatusCode::NOT_FOUND, "Not found"),
    }
}

/// `POST /api/chats/[id]/artifact-ui` — parity:
/// `app/api/chats/[id]/artifact-ui/route.ts` (404 before body checks).
pub async fn post_artifact_ui(
    State(state): State<HttpState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if let Err(response) = require_chat(&state.app, &id, "Unknown chat") {
        return response;
    }
    let value = parse_json_body(&body);
    let input = value.get("input");
    let message_id = input
        .and_then(|i| i.get("messageId"))
        .and_then(Value::as_str);
    let inverted = input
        .and_then(|i| i.get("inverted"))
        .and_then(Value::as_bool);
    let (Some(message_id), Some(inverted)) = (message_id, inverted) else {
        return err(
            StatusCode::BAD_REQUEST,
            "input must be { messageId: string, inverted: boolean }",
        );
    };
    let message_id = message_id.to_string();
    match state.app.set_artifact_ui(&id, &message_id, inverted).await {
        Ok(()) => ok(json!({ "ok": true })),
        Err(e) => from_app_error(&e, "Unknown chat"),
    }
}

/// The cheap settled terminal (TS `settledTurnResponse`,
/// `src/server/turn-runs.ts:99-109`): an optional retained-failure
/// notice (only when the caller passes the chat's failure — the
/// sibling-answer site passes none, chat-handler.ts:573), then
/// `turn-settled`, then `[DONE]`, ui-stream headers.
pub(crate) fn settled_turn_response(error: Option<&str>) -> Response {
    let mut body = String::new();
    if let Some(failure) = error {
        let notice = json!({ "type": "error", "errorText": failure });
        body.push_str(&format!(
            "data: {}\n\n",
            serde_json::to_string(&notice).unwrap_or_default()
        ));
    }
    body.push_str("data: {\"type\":\"turn-settled\"}\n\ndata: [DONE]\n\n");
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache, no-transform")
        .header("x-accel-buffering", "no")
        .body(axum::body::Body::from(body))
        .unwrap_or_else(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "Unknown chat"))
}

fn sse_frame(event: &Value) -> Bytes {
    Bytes::from(format!(
        "data: {}\n\n",
        serde_json::to_string(event).unwrap_or_default()
    ))
}

/// `GET /api/chats/[id]/stream` — parity:
/// `app/api/chats/[id]/stream/route.ts:18-24` resolving
/// `runningTurn` (turn-runs.ts:78-80) to the turn's subscriber
/// stream (ui-stream.ts:310-358,371-379): full compacted replay,
/// then live events, ending `[DONE]` when the turn closes (the
/// channel-close analogue of TS `done()`; a `turn-settled` frame,
/// if one ever rides the log, also ends it). No running turn →
/// the settled terminal above, byte-identical to H1. Client
/// disconnect drops the receiver only — the turn runs on.
pub async fn get_stream(State(state): State<HttpState>, Path(id): Path<String>) -> Response {
    match state.app.load_chat(&id) {
        Ok(_) => {}
        Err(AppError::NotFound) => return err(StatusCode::NOT_FOUND, "Unknown chat"),
        Err(e) => return from_app_error(&e, "Unknown chat"),
    }
    let Some((replay, rx)) = state.app.subscribe_turn(&id) else {
        return settled_turn_response(state.app.turn_failure(&id).as_deref());
    };
    // (replay queue, live receiver, finished) — replay frames first,
    // then live; on channel close (or a turn-settled frame) emit the
    // single `[DONE]` frame and end.
    let stream = futures_util::stream::unfold(
        (replay.into_iter(), rx, false),
        |(mut iter, mut rx, finished)| async move {
            if finished {
                return None;
            }
            if let Some(event) = iter.next() {
                let done = event.get("type").and_then(Value::as_str) == Some("turn-settled");
                return Some((
                    Ok::<_, std::convert::Infallible>(sse_frame(&event)),
                    (iter, rx, done),
                ));
            }
            loop {
                match rx.recv().await {
                    Ok(event) => {
                        let done =
                            event.get("type").and_then(Value::as_str) == Some("turn-settled");
                        return Some((Ok(sse_frame(&event)), (iter, rx, done)));
                    }
                    // Closed (turn settled + unregistered) or lagged
                    // past recovery: [DONE] ends this view; the
                    // client refetches/reattaches durable truth.
                    Err(_) => {
                        return Some((
                            Ok(Bytes::from_static(b"data: [DONE]\n\n")),
                            (iter, rx, true),
                        ));
                    }
                }
            }
        },
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache, no-transform")
        .header("x-accel-buffering", "no")
        .body(axum::body::Body::from_stream(stream))
        .unwrap_or_else(|_| settled_turn_response(None))
}
