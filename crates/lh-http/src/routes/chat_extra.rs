//! Chat-extra routes: silent dismissal, mid-turn steer, session
//! markdown export, and the side-chat thread surface.
//! parity: `app/api/chats/[id]/dismiss/route.ts`,
//! `.../steer/route.ts`, `.../markdown/route.ts`,
//! `.../side-chats/route.ts`, `.../side-chats/[threadId]/route.ts`,
//! `.../side-chats/[threadId]/stop/route.ts` over
//! `src/server/side-chat.ts` + `src/server/dismissal-park.ts` +
//! `src/server/jobs.ts` (prepareAndSteerChat) — spec 03 Appendix A
//! rows dismiss/steer/markdown/side-chats, §1.1, §4.5, §5.
//!
//! Route mounting lives in `routes.rs` (integration-owned); this
//! module carries the handlers and their conformance tests.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use lh_core::side_chat::{parse_side_ask_input, parse_side_open_input};
use lh_server::app_h5c::{
    parse_dismiss_input, parse_user_steer_input, DismissOutcome, SteerOutcome,
};
use lh_server::{AppError, SideAskAttach, SideStreamEvent};
use serde_json::{json, Value};

use crate::body::parse_json_body;
use crate::error::{err, err_code, from_app_error};
use crate::HttpState;

fn ok(value: Value) -> Response {
    (StatusCode::OK, Json(value)).into_response()
}

/// Existence first (the TS routes check `getChat` before body
/// validation), with the route's own 404 string.
fn require_chat(state: &HttpState, id: &str, msg: &str) -> Result<(), Response> {
    match state.app.load_chat(id) {
        Ok(_) => Ok(()),
        Err(AppError::NotFound) => Err(err(StatusCode::NOT_FOUND, msg)),
        Err(e) => Err(from_app_error(&e, msg)),
    }
}

// ─── POST /api/chats/{id}/dismiss ─────────────────────────────────────────────

/// `POST /api/chats/{id}/dismiss` — parity:
/// `app/api/chats/[id]/dismiss/route.ts`: 404 unknown chat (before
/// parsing) → `parseDismissInput` 400 → park 202 while a turn runs →
/// else silent write-ahead + `record-changed`, 200 `{ok:true}`.
pub async fn post_dismiss(
    State(state): State<HttpState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    // parity: dismiss/route.ts:28 — reconcile before the existence check.
    state.app.reconcile_plugin_question_compatibility(&id).await;
    if let Err(response) = require_chat(&state, &id, "Unknown chat") {
        return response;
    }
    let value = parse_json_body(&body);
    let input_raw = value.get("input").cloned().unwrap_or(Value::Null);
    let input = match parse_dismiss_input(&input_raw) {
        Ok(input) => input,
        Err(message) => return err(StatusCode::BAD_REQUEST, &message),
    };
    match state.app.dismiss_chat(&id, input).await {
        Ok(DismissOutcome::Done) => ok(json!({ "ok": true })),
        Ok(DismissOutcome::Parked) => (
            StatusCode::ACCEPTED,
            Json(json!({ "ok": true, "parked": true })),
        )
            .into_response(),
        Err(e) => from_app_error(&e, "Unknown chat"),
    }
}

// ─── POST /api/chats/{id}/steer ───────────────────────────────────────────────

/// `POST /api/chats/{id}/steer` — parity:
/// `app/api/chats/[id]/steer/route.ts`: 404 `unknown chat` (lowercase,
/// existence first) → `parseUserSteerInput` 400 → live handoff:
/// stale 412 `{code:"submission-stale", error}`, no live turn 409
/// `{error:"no live turn to steer"}`, accepted 200 `{ok:true}`.
pub async fn post_steer(
    State(state): State<HttpState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if let Err(response) = require_chat(&state, &id, "unknown chat") {
        return response;
    }
    let value = parse_json_body(&body);
    let input_raw = value.get("input").cloned().unwrap_or(Value::Null);
    let input = match parse_user_steer_input(&input_raw) {
        Ok(input) => input,
        Err(message) => return err(StatusCode::BAD_REQUEST, &message),
    };
    match state.app.steer_chat_live(&id, input).await {
        Ok(SteerOutcome::Accepted) => ok(json!({ "ok": true })),
        Ok(SteerOutcome::Settled) => err(StatusCode::CONFLICT, "no live turn to steer"),
        Ok(SteerOutcome::Stale) => err_code(
            StatusCode::PRECONDITION_FAILED,
            "The live submission target changed. Your input has been kept.",
            "submission-stale",
        ),
        Err(e) => from_app_error(&e, "unknown chat"),
    }
}

// ─── GET /api/chats/{id}/markdown ─────────────────────────────────────────────

/// Filename-safe title. parity: `slugify`
/// (`app/api/chats/[id]/markdown/route.ts:17-24`): lowercase, NFKD,
/// `[^a-z0-9]+` → `-`, trim `-`, empty → `"session"`. The NFKD step is
/// approximated with a precomposed-Latin base-letter table plus
/// combining-mark stripping (no unicode-normalization dep in the
/// workspace); characters without a decomposition become separators,
/// exactly as NFKD + the regex would leave them.
fn slugify(title: &str) -> String {
    fn base_letter(c: char) -> Option<char> {
        Some(match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' | 'ǎ' | 'ȁ' | 'ȃ' | 'ặ' | 'ắ'
            | 'ằ' | 'ẳ' | 'ẵ' => 'a',
            'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
            'ď' | 'đ' => 'd',
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' | 'ȅ' | 'ȇ' => 'e',
            'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
            'ĥ' | 'ħ' => 'h',
            'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' | 'ǐ' | 'ȉ' | 'ȋ' => {
                'i'
            }
            'ĵ' => 'j',
            'ķ' => 'k',
            'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => 'l',
            'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' | 'ǒ' | 'ȍ' | 'ȏ' => {
                'o'
            }
            'ŕ' | 'ř' => 'r',
            'ś' | 'ŝ' | 'ş' | 'š' => 's',
            'ţ' | 'ť' | 'ŧ' => 't',
            'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' | 'ǔ' | 'ȕ' | 'ȗ' => {
                'u'
            }
            'ý' | 'ÿ' | 'ŷ' => 'y',
            'ź' | 'ż' | 'ž' => 'z',
            _ => return None,
        })
    }
    let mut slug = String::with_capacity(title.len());
    for c in title.to_lowercase().chars() {
        // Combining diacritical marks (what NFKD leaves behind).
        if ('\u{0300}'..='\u{036f}').contains(&c)
            || ('\u{1ab0}'..='\u{1aff}').contains(&c)
            || ('\u{1dc0}'..='\u{1dff}').contains(&c)
            || ('\u{20d0}'..='\u{20ff}').contains(&c)
            || ('\u{fe20}'..='\u{fe2f}').contains(&c)
        {
            continue;
        }
        let kept = if c.is_ascii_alphanumeric() {
            Some(c)
        } else {
            base_letter(c)
        };
        match kept {
            Some(k) => slug.push(k),
            None => {
                if !slug.is_empty() && !slug.ends_with('-') {
                    slug.push('-');
                }
            }
        }
    }
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() {
        "session".to_string()
    } else {
        slug.to_string()
    }
}

/// `GET /api/chats/{id}/markdown` — parity:
/// `app/api/chats/[id]/markdown/route.ts:26-37`: `sessionMarkdown`
/// over the record messages (learner-record projection, anchorless),
/// `text/markdown; charset=utf-8`, attachment disposition with the
/// slugified title; 404 `Unknown chat`.
pub async fn get_markdown(State(state): State<HttpState>, Path(id): Path<String>) -> Response {
    let record = match state.app.load_chat(&id) {
        Ok(record) => record,
        Err(AppError::NotFound) => return err(StatusCode::NOT_FOUND, "Unknown chat"),
        Err(e) => return from_app_error(&e, "Unknown chat"),
    };
    let markdown = lh_core::session_markdown::session_markdown(
        record.messages(),
        &lh_core::session_markdown::SessionMarkdownOptions {
            title: Some(record.title().to_string()),
            anchors: Some(false),
            learner_record: true,
            created_at: Some(record.created_at().to_string()),
        },
    );
    let disposition = format!("attachment; filename=\"{}.md\"", slugify(record.title()));
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/markdown; charset=utf-8")
        .header(header::CONTENT_DISPOSITION, disposition)
        .body(axum::body::Body::from(markdown))
        .unwrap_or_else(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "Unknown chat"))
}

// ─── side chats ───────────────────────────────────────────────────────────────

/// TS `SideStreamEvent` wire shape (`src/server/side-chat.ts:26-30`):
/// the in-process enum's serde tagging is not the wire shape, so the
/// handler serializes by hand.
fn side_event_value(event: &SideStreamEvent) -> Value {
    match event {
        SideStreamEvent::Thread { thread } => {
            json!({ "type": "thread", "thread": serde_json::to_value(thread).unwrap_or(Value::Null) })
        }
        SideStreamEvent::Text { text } => json!({ "type": "text", "text": text }),
        SideStreamEvent::Done { thread } => {
            json!({ "type": "done", "thread": serde_json::to_value(thread).unwrap_or(Value::Null) })
        }
        SideStreamEvent::Error { error } => json!({ "type": "error", "error": error }),
    }
}

fn thread_value(thread: &lh_core::chat::SideChatThread) -> Value {
    serde_json::to_value(thread).unwrap_or(Value::Null)
}

/// NDJSON attach stream (TS `responseFor`, side-chat.ts:78-111):
/// swing the `thread` snapshot first; a live run adds the `text`
/// catch-up (always, even empty) then live events to the
/// `done`/`error` terminal; a finished thread is `thread` + `done`
/// and ends. `application/x-ndjson; charset=utf-8`, cache headers.
fn side_stream_response(attach: SideAskAttach) -> Response {
    let SideAskAttach {
        thread,
        catchup_text,
        mut rx,
        finished,
    } = attach;
    let mut initial: Vec<Bytes> = Vec::with_capacity(3);
    let push = |initial: &mut Vec<Bytes>, value: Value| {
        initial.push(Bytes::from(format!(
            "{}\n",
            serde_json::to_string(&value).unwrap_or_default()
        )));
    };
    push(
        &mut initial,
        json!({ "type": "thread", "thread": thread_value(&thread) }),
    );
    if finished {
        push(
            &mut initial,
            json!({ "type": "done", "thread": thread_value(&thread) }),
        );
    } else if let Some(text) = catchup_text {
        push(&mut initial, json!({ "type": "text", "text": text }));
    }
    let stream = futures_util::stream::unfold(
        (initial.into_iter(), rx, finished),
        |(mut iter, mut rx, attach_finished)| async move {
            if let Some(bytes) = iter.next() {
                return Some((
                    Ok::<_, std::convert::Infallible>(bytes),
                    (iter, rx, attach_finished),
                ));
            }
            if attach_finished {
                return None;
            }
            match rx.recv().await {
                Some(event) => {
                    let terminal = matches!(
                        event,
                        SideStreamEvent::Done { .. } | SideStreamEvent::Error { .. }
                    );
                    let value = side_event_value(&event);
                    let bytes = Bytes::from(format!(
                        "{}\n",
                        serde_json::to_string(&value).unwrap_or_default()
                    ));
                    Some((Ok(bytes), (iter, rx, terminal)))
                }
                // Channel closed without a terminal (run dropped):
                // end the view; the client refetches durable truth.
                None => None,
            }
        },
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/x-ndjson; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache, no-transform")
        .body(axum::body::Body::from_stream(stream))
        .unwrap_or_else(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "Unknown chat"))
}

/// Map an ask refusal. The service speaks `AppError`; TS statuses:
/// 404 unknown chat / unknown side conversation, 409 still-being-
/// answered (and the retry state's own 409, side-chat.ts:167 — the
/// one `Invalid` whose TS status is not 400), 503 model envelopes,
/// 400 input refusals.
fn side_ask_error(e: &AppError) -> Response {
    if let AppError::Invalid(message) = e {
        if message == "Nothing to retry" {
            return err(StatusCode::CONFLICT, message);
        }
    }
    from_app_error(e, "Unknown chat")
}

/// `GET /api/chats/{id}/side-chats` — parity:
/// `app/api/chats/[id]/side-chats/route.ts:18-23` (`{threads,
/// answering}`; 404 `Unknown chat`).
pub async fn get_side_chats(State(state): State<HttpState>, Path(id): Path<String>) -> Response {
    match state.app.list_side_chats(&id) {
        Ok((threads, answering)) => ok(json!({
            "threads": serde_json::to_value(&threads).unwrap_or(Value::Array(vec![])),
            "answering": serde_json::to_value(&answering).unwrap_or(Value::Object(serde_json::Map::new())),
        })),
        Err(e) => from_app_error(&e, "Unknown chat"),
    }
}

/// `POST /api/chats/{id}/side-chats` — parity:
/// `app/api/chats/[id]/side-chats/route.ts:25-35`: `parseSideAskInput`
/// 400 first, then the service ask (NDJSON on success, JSON refusals).
pub async fn post_side_chat(
    State(state): State<HttpState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let value = parse_json_body(&body);
    let input = match parse_side_ask_input(&value) {
        Ok(input) => input,
        Err(message) => return err(StatusCode::BAD_REQUEST, &message),
    };
    match state.app.ask_side_chat(&id, input).await {
        Ok(attach) => side_stream_response(attach),
        Err(e) => side_ask_error(&e),
    }
}

/// `PATCH /api/chats/{id}/side-chats/{threadId}` — parity:
/// `app/api/chats/[id]/side-chats/[threadId]/route.ts:10-23`:
/// `parseSideOpenInput` 400 first, then `{thread}`; unknown chat /
/// unknown thread are distinct 404 strings.
pub async fn patch_side_chat(
    State(state): State<HttpState>,
    Path((id, thread_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let value = parse_json_body(&body);
    let open = match parse_side_open_input(&value) {
        Ok(open) => open,
        Err(message) => return err(StatusCode::BAD_REQUEST, &message),
    };
    match state.app.set_side_open(&id, &thread_id, open) {
        Ok(thread) => ok(json!({ "thread": thread_value(&thread) })),
        Err(AppError::NotFound) => err(StatusCode::NOT_FOUND, "Unknown chat"),
        Err(AppError::SideThreadNotFound) => err(StatusCode::NOT_FOUND, "Unknown side thread"),
        Err(e) => from_app_error(&e, "Unknown chat"),
    }
}

/// `GET /api/chats/{id}/side-chats/{threadId}` — parity:
/// `.../[threadId]/route.ts:25-28` → service `watch`: NDJSON attach
/// (also after reload); 404 `Unknown chat` / `Unknown side
/// conversation`.
pub async fn get_side_chat(
    State(state): State<HttpState>,
    Path((id, thread_id)): Path<(String, String)>,
) -> Response {
    match state.app.attach_side_chat(&id, &thread_id) {
        Ok(attach) => side_stream_response(attach),
        Err(e) => from_app_error(&e, "Unknown chat"),
    }
}

/// `POST /api/chats/{id}/side-chats/{threadId}/stop` — parity:
/// `.../[threadId]/stop/route.ts:7-11`: `{ok:true}` 200, else 409
/// `No side answer is running` (unknown chat/thread read the same —
/// the service answers existence by run presence only).
pub async fn post_stop_side_chat(
    State(state): State<HttpState>,
    Path((id, thread_id)): Path<(String, String)>,
) -> Response {
    if state.app.stop_side_chat(&id, &thread_id).await {
        ok(json!({ "ok": true }))
    } else {
        err(StatusCode::CONFLICT, "No side answer is running")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use axum::routing::{get, post};
    use axum::Router;
    use lh_pi_client::SidecarConfig;
    use lh_pi_protocol::{FauxScript, FauxStep};
    use lh_server::{App, AppConfig, AppEvent};
    use tower::ServiceExt;

    /// Own test router (mounting in `routes.rs` is integration-owned).
    fn test_router(app: App) -> Router {
        Router::new()
            .route("/chats/{id}/dismiss", post(super::post_dismiss))
            .route("/chats/{id}/steer", post(super::post_steer))
            .route("/chats/{id}/markdown", get(super::get_markdown))
            .route(
                "/chats/{id}/side-chats",
                get(super::get_side_chats).post(super::post_side_chat),
            )
            .route(
                "/chats/{id}/side-chats/{threadId}",
                get(super::get_side_chat).patch(super::patch_side_chat),
            )
            .route(
                "/chats/{id}/side-chats/{threadId}/stop",
                post(super::post_stop_side_chat),
            )
            .with_state(HttpState::new(app))
    }

    fn step(content: Vec<Value>) -> FauxScript {
        FauxScript {
            steps: vec![FauxStep {
                content,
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

    fn request(method: &str, path: &str, body: Option<Value>) -> Request<Body> {
        let mut builder = Request::builder()
            .method(method)
            .uri(format!("http://localhost{path}"))
            .header("host", "localhost");
        let body = match body {
            Some(value) => {
                builder = builder.header("content-type", "application/json");
                Body::from(serde_json::to_vec(&value).unwrap())
            }
            None => Body::empty(),
        };
        builder.body(body).unwrap()
    }

    async fn call(
        router: Router,
        req: Request<Body>,
    ) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        let response = router.oneshot(req).await.unwrap();
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, 1 << 20).await.unwrap();
        (parts.status, parts.headers, bytes.to_vec())
    }

    async fn call_json(router: Router, req: Request<Body>) -> (StatusCode, Value) {
        let (status, _, bytes) = call(router, req).await;
        let value: Value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|e| panic!("not JSON ({e}): {}", String::from_utf8_lossy(&bytes)));
        (status, value)
    }

    fn record_path(dir: &tempfile::TempDir, chat: &str) -> std::path::PathBuf {
        dir.path().join(format!("data/chats/{chat}.json"))
    }

    fn saved(dir: &tempfile::TempDir, chat: &str) -> Value {
        serde_json::from_str(&std::fs::read_to_string(record_path(dir, chat)).unwrap()).unwrap()
    }

    /// Hand-craft record contents (the store reads through per load).
    fn rewrite_record(dir: &tempfile::TempDir, chat: &str, mutating: impl Fn(&mut Value)) {
        let path = record_path(dir, chat);
        let mut value: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        mutating(&mut value);
        std::fs::write(&path, serde_json::to_string(&value).unwrap()).unwrap();
    }

    fn quiz_call(id: &str) -> Value {
        json!({"type":"toolCall","id":id,"name":"quiz","arguments":{
            "question":"Which comes first?",
            "type":"check",
            "nodeId":"add",
            "options":[{"label":"Addition","value":"addition"},{"label":"Multiplication","value":"multiplication"}],
            "correctAnswer":"addition",
            "explanation":"Addition is the prerequisite."
        }})
    }

    fn quiz_record_messages() -> Value {
        json!([
            {"id":"msg_u","role":"user","content":"Teach me addition","timestamp":1},
            {"id":"msg_a","role":"assistant","content":[
                {"type":"text","text":"Addition comes first."},
                quiz_call("call_q")
            ],"api":"faux","provider":"faux","model":"faux",
             "usage":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},"stopReason":"stop","timestamp":2}
        ])
    }

    fn dismiss_body(tool_call_id: &str) -> Value {
        json!({ "input": { "type": "dismiss", "toolCallId": tool_call_id,
            "answer": { "kind": "quiz", "dismissed": true, "dontKnow": false, "answers": [] } } })
    }

    async fn settled(
        rx: &mut tokio::sync::broadcast::Receiver<AppEvent>,
        chat: &str,
    ) -> Option<String> {
        loop {
            match tokio::time::timeout(Duration::from_secs(120), rx.recv())
                .await
                .expect("turn timed out")
                .unwrap()
            {
                AppEvent::TurnSettled { chat_id, error } if chat_id == chat => return error,
                _ => {}
            }
        }
    }

    // parity: learnharness/app/api/chats/[id]/dismiss/route.ts +
    // input-events.ts parseDismissInput — unknown chat precedes
    // parsing; refusals carry the ChatInputError strings.
    #[tokio::test]
    async fn dismiss_unknown_chat_and_bad_input() {
        let (app, _dir) = app_with(vec![]).await;
        let r = test_router(app.clone());

        // unknown chat wins over bad input (route checks existence first)
        let (status, value) = call_json(
            r.clone(),
            request("POST", "/chats/nope/dismiss", Some(json!({ "input": 42 }))),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(value, json!({ "error": "Unknown chat" }));

        let created = app.create_session(Some("T".into()), None, None).unwrap();
        let id = created.id.clone();
        let cases: Vec<(Value, &str)> = vec![
            (json!({}), "input must be an object"),
            (
                json!({ "input": { "type": "bogus" } }),
                "unknown input type: bogus",
            ),
            (
                json!({ "input": { "type": "dismiss", "answer": {"dismissed": true} } }),
                "dismiss input requires toolCallId",
            ),
            (
                json!({ "input": { "type": "dismiss", "toolCallId": "c",
                    "answer": {"kind": "quiz"} } }),
                "dismiss input's answer must be a dismissal (dismissed: true)",
            ),
            (
                json!({ "input": { "type": "dismiss", "toolCallId": "c",
                    "answer": {"kind": "quiz", "dismissed": true} } }),
                "dismiss input targets no pending question call",
            ),
        ];
        for (body, message) in cases {
            let (status, value) = call_json(
                r.clone(),
                request("POST", &format!("/chats/{id}/dismiss"), Some(body)),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
            assert_eq!(value, json!({ "error": message }));
        }
    }

    // parity: dismiss route idle path — dismissAppends write-ahead +
    // persisted; the record ends in the dismissed toolResult.
    #[tokio::test]
    async fn dismiss_idle_appends_and_persists() {
        let (app, dir) = app_with(vec![]).await;
        let created = app.create_session(Some("T".into()), None, None).unwrap();
        let id = created.id.clone();
        rewrite_record(&dir, &id, |rec| {
            rec["messages"] = quiz_record_messages();
        });
        let r = test_router(app.clone());

        let (status, value) = call_json(
            r.clone(),
            request(
                "POST",
                &format!("/chats/{id}/dismiss"),
                Some(dismiss_body("call_q")),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value, json!({ "ok": true }));

        let rec = saved(&dir, &id);
        let messages = rec["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3);
        let last = &messages[2];
        assert_eq!(last["role"], "toolResult");
        assert_eq!(last["toolCallId"], "call_q");
        assert_eq!(last["toolName"], "quiz");
        assert_eq!(last["details"]["dismissed"], true);
        assert_eq!(last["details"]["kind"], "quiz");
        assert_eq!(
            last["content"][0]["text"],
            r#"{"kind":"quiz","dismissed":true}"#
        );
    }

    fn hold_steps(extra_last: Value, count: usize) -> FauxScript {
        let mut steps: Vec<FauxStep> = (0..count)
            .map(|i| FauxStep {
                content: vec![json!({"type":"toolCall","id":format!("hold_{i}"),
                    "name":"send_to_user","arguments":{"text":"holding"}})],
                ..Default::default()
            })
            .collect();
        steps.push(FauxStep {
            content: vec![extra_last],
            ..Default::default()
        });
        FauxScript { steps }
    }

    // parity: dismissal-park.ts — mid-turn dismiss parks (202) and
    // the settle path applies it after persist, before turn-settled.
    #[tokio::test]
    async fn dismiss_parked_mid_turn_applies_at_settlement() {
        let probe = step(vec![
            json!({"type":"toolCall","id":"call_done","name":"probe_done","arguments":{
                "assessment":{"strands":[{"strand":"addition","assessment":"solid"}],"summary":"Knows addition."}
            }}),
        ]);
        let mermaid = "graph TD\n  add[Addition] --> mul[Multiplication]";
        let mut teacher_steps = vec![FauxStep {
            content: vec![
                json!({"type":"toolCall","id":"call_plan","name":"plan_init","arguments":{"mermaid":mermaid}}),
            ],
            ..Default::default()
        }];
        teacher_steps.extend(hold_steps(quiz_call("call_quiz"), 150).steps);
        let teacher = FauxScript {
            steps: teacher_steps,
        };
        let (app, dir) = app_with(vec![probe, teacher]).await;
        let mut rx = app.subscribe();
        let chat = app
            .create_chat(false, "Teach me addition".into())
            .await
            .unwrap();
        assert_eq!(settled(&mut rx, &chat).await, None); // prober turn
                                                         // the teacher run starts via the probe handoff; wait for it
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while !app.is_running(&chat) {
            assert!(tokio::time::Instant::now() < deadline, "teacher never ran");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let r = test_router(app.clone());
        let (status, value) = call_json(
            r,
            request(
                "POST",
                &format!("/chats/{chat}/dismiss"),
                Some(dismiss_body("call_quiz")),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{value}");
        assert_eq!(value, json!({ "ok": true, "parked": true }));

        assert_eq!(settled(&mut rx, &chat).await, None); // teacher turn
        let rec = saved(&dir, &chat);
        let messages = rec["messages"].as_array().unwrap();
        let applied = messages.iter().any(|m| {
            m["role"] == "toolResult"
                && m["toolCallId"] == "call_quiz"
                && m["details"]["dismissed"] == true
        });
        assert!(
            applied,
            "parked dismissal applied at settlement: {messages:?}"
        );
    }

    // parity: steer route — existence (lowercase 404), parse 400s,
    // idle 409 exact body.
    #[tokio::test]
    async fn steer_idle_and_parse_laws() {
        let (app, _dir) = app_with(vec![]).await;
        let created = app.create_session(Some("T".into()), None, None).unwrap();
        let id = created.id.clone();
        let r = test_router(app);

        let (status, value) = call_json(
            r.clone(),
            request(
                "POST",
                "/chats/nope/steer",
                Some(json!({ "input": { "type": "steer", "id": "s1", "text": "hi" } })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(value, json!({ "error": "unknown chat" }));

        let (status, value) = call_json(
            r.clone(),
            request(
                "POST",
                &format!("/chats/{id}/steer"),
                Some(json!({ "input": { "type": "steer", "text": "hi" } })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            value,
            json!({ "error": "steer input requires a client-minted id" })
        );

        let (status, value) = call_json(
            r.clone(),
            request(
                "POST",
                &format!("/chats/{id}/steer"),
                Some(json!({ "input": { "type": "steer", "id": "s1", "text": "hi" } })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(value, json!({ "error": "no live turn to steer" }));
    }

    // parity: steerLiveChat — a steer during a live run is accepted
    // and persisted by that run's settlement under the client id.
    #[tokio::test]
    async fn steer_live_accepted_and_persisted() {
        let probe = step(vec![
            json!({"type":"toolCall","id":"call_done","name":"probe_done","arguments":{
                "assessment":{"strands":[{"strand":"addition","assessment":"solid"}],"summary":"Knows addition."}
            }}),
        ]);
        let mermaid = "graph TD\n  add[Addition] --> mul[Multiplication]";
        let mut teacher_steps = vec![FauxStep {
            content: vec![
                json!({"type":"toolCall","id":"call_plan","name":"plan_init","arguments":{"mermaid":mermaid}}),
            ],
            ..Default::default()
        }];
        teacher_steps.extend(hold_steps(json!({"type":"text","text":"All done."}), 300).steps);
        let teacher = FauxScript {
            steps: teacher_steps,
        };
        let (app, dir) = app_with(vec![probe, teacher]).await;
        let mut rx = app.subscribe();
        let chat = app
            .create_chat(false, "Teach me addition".into())
            .await
            .unwrap();
        assert_eq!(settled(&mut rx, &chat).await, None); // prober turn
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while !app.is_running(&chat) {
            assert!(tokio::time::Instant::now() < deadline, "teacher never ran");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let r = test_router(app.clone());
        // `is_running` flips at claim; the live-agent registration
        // lands inside the run a beat later — pre-registration
        // attempts are clean `settled` 409s (no registry pollution),
        // so poll until the handoff accepts.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        let (_status, value) = loop {
            let (status, value) = call_json(
                r.clone(),
                request(
                    "POST",
                    &format!("/chats/{chat}/steer"),
                    Some(json!({ "input": { "type": "steer", "id": "steer_1",
                        "text": "Wait — clarify that step" } })),
                ),
            )
            .await;
            if status == StatusCode::OK {
                break (status, value);
            }
            assert_eq!(status, StatusCode::CONFLICT, "{value}");
            assert!(
                tokio::time::Instant::now() < deadline,
                "steer never accepted"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        assert_eq!(value, json!({ "ok": true }));

        assert_eq!(settled(&mut rx, &chat).await, None); // teacher turn
        let rec = saved(&dir, &chat);
        let messages = rec["messages"].as_array().unwrap();
        assert!(
            messages
                .iter()
                .any(|m| m["id"] == "steer_1" && m["role"] == "user"),
            "steer persisted by the run: {messages:?}"
        );
    }

    // parity: markdown route — headers, disposition slug, body;
    // 404 shape.
    #[tokio::test]
    async fn markdown_export_laws() {
        let (app, dir) = app_with(vec![]).await;
        let created = app.create_session(Some("T".into()), None, None).unwrap();
        let id = created.id.clone();
        rewrite_record(&dir, &id, |rec| {
            rec["title"] = json!("My Café Session!");
            rec["createdAt"] = json!("2026-01-02T03:04:05.000Z");
            rec["messages"] = json!([
                {"id":"msg_u","role":"user","content":"Hello learner","timestamp":1}
            ]);
        });
        let r = test_router(app);

        let (status, value) =
            call_json(r.clone(), request("GET", "/chats/nope/markdown", None)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(value, json!({ "error": "Unknown chat" }));

        let (status, headers, bytes) =
            call(r, request("GET", &format!("/chats/{id}/markdown"), None)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["content-type"], "text/markdown; charset=utf-8");
        assert_eq!(
            headers["content-disposition"],
            "attachment; filename=\"my-cafe-session.md\""
        );
        let body = String::from_utf8(bytes).unwrap();
        assert!(body.contains("# My Café Session!"), "{body}");
        assert!(body.contains("Hello learner"), "{body}");
        assert!(body.contains("**Created:**"), "{body}");
    }

    #[test]
    fn slugify_laws() {
        assert_eq!(slugify("Hello World"), "hello-world");
        assert_eq!(slugify("Café — Déjà Vu!"), "cafe-deja-vu");
        assert_eq!(slugify("  --Trim Me--  "), "trim-me");
        assert_eq!(slugify("日本語"), "session");
        assert_eq!(slugify(""), "session");
        assert_eq!(slugify("Naïve café 42"), "naive-cafe-42");
    }

    fn side_record_messages() -> Value {
        json!([
            {"id":"msg_u","role":"user","content":"Teach me addition","timestamp":1},
            {"id":"msg_teach","role":"assistant","content":[{"type":"text","text":"Addition comes first."}],
             "api":"faux","provider":"faux","model":"faux",
             "usage":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},"stopReason":"stop","timestamp":2}
        ])
    }

    async fn side_app() -> (App, tempfile::TempDir, String) {
        let answer = step(vec![json!({"type":"text","text":"Helper answer."})]);
        let (app, dir) = app_with(vec![answer]).await;
        let created = app.create_session(Some("T".into()), None, None).unwrap();
        let id = created.id.clone();
        rewrite_record(&dir, &id, |rec| {
            rec["messages"] = side_record_messages();
        });
        (app, dir, id)
    }

    fn anchor_body(text: &str) -> Value {
        json!({
            "anchor": {"messageId": "msg_teach", "partId": "msg_teach-t0",
                       "blockIndex": 0, "blockText": "Addition comes first."},
            "text": text
        })
    }

    fn ndjson_lines(bytes: &[u8]) -> Vec<Value> {
        String::from_utf8(bytes.to_vec())
            .unwrap()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    // parity: side-chats routes — list/ask/watch/patch/stop wire and
    // refusal shapes (spec 03 §5, Appendix A side-chat rows).
    #[tokio::test]
    async fn side_chat_surface_laws() {
        let (app, dir, id) = side_app().await;
        let r = test_router(app.clone());

        // list: empty on a fresh chat; 404 unknown chat
        let (status, value) = call_json(
            r.clone(),
            request("GET", &format!("/chats/{id}/side-chats"), None),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value, json!({ "threads": [], "answering": {} }));
        let (status, value) =
            call_json(r.clone(), request("GET", "/chats/nope/side-chats", None)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(value, json!({ "error": "Unknown chat" }));

        // ask: unknown chat 404 (valid input parses first)
        let (status, value) = call_json(
            r.clone(),
            request("POST", "/chats/nope/side-chats", Some(anchor_body("Why?"))),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
        assert_eq!(value, json!({ "error": "Unknown chat" }));

        // ask: bad input 400 (SideChatInputError wording)
        let (status, value) = call_json(
            r.clone(),
            request(
                "POST",
                &format!("/chats/{id}/side-chats"),
                Some(json!({ "text": "q" })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            value,
            json!({ "error": "either threadId or anchor is required" })
        );

        // ask: NDJSON thread/text…/done with the faux answer
        let (status, headers, bytes) = call(
            r.clone(),
            request(
                "POST",
                &format!("/chats/{id}/side-chats"),
                Some(anchor_body("Why addition first?")),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            headers["content-type"],
            "application/x-ndjson; charset=utf-8"
        );
        assert_eq!(headers["cache-control"], "no-cache, no-transform");
        let events = ndjson_lines(&bytes);
        assert!(events.len() >= 2, "{events:?}");
        assert_eq!(events[0]["type"], "thread");
        assert_eq!(events[events.len() - 1]["type"], "done");
        assert!(
            bytes.windows(13).any(|w| w == b"Helper answer"),
            "answer text streamed: {}",
            String::from_utf8_lossy(&bytes)
        );
        let thread_id = events[0]["thread"]["id"].as_str().unwrap().to_string();
        assert_eq!(thread_id, "side_msg_teach");

        // durable: the exchange is on the record
        let rec = saved(&dir, &id);
        assert_eq!(rec["sideChats"][0]["messages"].as_array().unwrap().len(), 2);

        // attach a finished thread: thread + done, then end
        let (status, _, bytes) = call(
            r.clone(),
            request("GET", &format!("/chats/{id}/side-chats/{thread_id}"), None),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let events = ndjson_lines(&bytes);
        assert_eq!(events.len(), 2, "{events:?}");
        assert_eq!(events[0]["type"], "thread");
        assert_eq!(events[1]["type"], "done");
        assert_eq!(events[1]["thread"]["messages"][1]["text"], "Helper answer.");

        // watch: unknown thread / chat 404s
        let (status, value) = call_json(
            r.clone(),
            request("GET", &format!("/chats/{id}/side-chats/side_nope"), None),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(value, json!({ "error": "Unknown side conversation" }));

        // patch: open toggle persists; unknown thread 404 (its string)
        let (status, value) = call_json(
            r.clone(),
            request(
                "PATCH",
                &format!("/chats/{id}/side-chats/{thread_id}"),
                Some(json!({ "open": false })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value["thread"]["open"], false);
        let rec = saved(&dir, &id);
        assert_eq!(rec["sideChats"][0]["open"], false);

        let (status, value) = call_json(
            r.clone(),
            request(
                "PATCH",
                &format!("/chats/{id}/side-chats/side_nope"),
                Some(json!({ "open": true })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(value, json!({ "error": "Unknown side thread" }));

        let (status, value) = call_json(
            r.clone(),
            request(
                "PATCH",
                "/chats/nope/side-chats/side_x",
                Some(json!({ "open": true })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(value, json!({ "error": "Unknown chat" }));

        // patch: bad body 400 happens before existence
        let (status, value) = call_json(
            r.clone(),
            request(
                "PATCH",
                "/chats/nope/side-chats/side_x",
                Some(json!({ "open": "yes" })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(value, json!({ "error": "open must be a boolean" }));

        // stop: nothing running → 409 exact
        let (status, value) = call_json(
            r,
            request(
                "POST",
                &format!("/chats/{id}/side-chats/{thread_id}/stop"),
                None,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(value, json!({ "error": "No side answer is running" }));
    }
}
