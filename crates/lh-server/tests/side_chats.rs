//! Side chats: durable threads, the streamed side answer, dedupe/busy/
//! stop/retry, and the delivery watermark into main turns.
//! Parity: learnharness/tests/side-chat.test.ts +
//! side-chat-delivery.test.ts + side-context-budget.test.ts — spec 03 §5.
//! No network, no real keys: injected answerer doubles + faux turns.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use lh_core::chat::{CallUsage, ChatRecord, SideChatAnchor};
use lh_core::ids::now_iso;
use lh_core::question::QuestionAnswer;
use lh_core::side_chat::SideAskInput;
use lh_pi_client::SidecarConfig;
use lh_pi_protocol::{FauxScript, FauxStep};
use lh_server::*;
use serde_json::{json, Value};
use tokio::time::timeout;

fn step(content: Vec<Value>) -> FauxScript {
    FauxScript {
        steps: vec![FauxStep {
            content,
            ..Default::default()
        }],
    }
}

fn text_step(text: &str) -> FauxScript {
    step(vec![json!({"type": "text", "text": text})])
}

async fn app_with(
    scripts: Vec<FauxScript>,
    enable_compaction: bool,
) -> (App, tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let config = AppConfig {
        data_dir: data_dir.clone(),
        auth_file: dir.path().join("auth.json"),
        sidecar: SidecarConfig::discover(),
        faux_scripts: Some(Arc::new(Mutex::new(VecDeque::from(scripts)))),
        job_faux_scripts: None,
        enable_compaction,
        enable_extraction: true,
        prepare_stages: None,
    };
    (App::start(config).await.expect("start"), dir, data_dir)
}

fn seed_chat(data_dir: &Path, id: &str, messages: Vec<Value>) {
    let mut record = ChatRecord::new(id.to_string(), "Test session".into(), now_iso());
    *record.messages_mut() = messages;
    lh_store::ChatStore::new(data_dir).save(&record).unwrap();
}

fn lesson_messages() -> Vec<Value> {
    vec![
        json!({"id": "u1", "role": "user", "content": "Teach me continuity", "timestamp": 1}),
        json!({"id": "lesson1", "role": "assistant", "content": [{"type": "text", "text": "Continuity is key."}], "stopReason": "stop", "timestamp": 2}),
    ]
}

fn anchor() -> SideChatAnchor {
    SideChatAnchor {
        message_id: "lesson1".into(),
        part_id: "lesson1-t0".into(),
        block_index: 0,
        block_text: "Continuity is key.".into(),
        extra: Default::default(),
    }
}

fn ask_input(request_id: &str) -> SideAskInput {
    SideAskInput {
        thread_id: None,
        anchor: Some(anchor()),
        text: "Why?".into(),
        quotes: vec![],
        quote_citations: None,
        retry: false,
        request_id: Some(request_id.into()),
        working: None,
    }
}

fn usage_step() -> CallUsage {
    CallUsage {
        input_tokens: Some(10.0),
        output_tokens: Some(3.0),
        cache_read_tokens: Some(0.0),
        cache_write_tokens: Some(0.0),
        cache_write_1h_tokens: Some(0.0),
        reasoning_tokens: Some(0.0),
        extra: Default::default(),
    }
}

/// Immediate deterministic answerer; captures the model turns it was
/// handed (role, text) per call.
struct ImmediateAnswerer {
    text: String,
    captured: Arc<Mutex<Vec<Vec<(String, String)>>>>,
}

#[async_trait]
impl SideAnswerer for ImmediateAnswerer {
    async fn run(
        &self,
        req: SideAnswerRequest,
        on_text: Arc<dyn Fn(String) + Send + Sync>,
    ) -> SideAnswerOutcome {
        self.captured.lock().unwrap().push(
            req.turns
                .iter()
                .map(|t| (t.role.clone(), t.text.clone()))
                .collect(),
        );
        on_text(self.text.clone());
        SideAnswerOutcome {
            text: self.text.clone(),
            outcome: SideAnswerOutcomeKind::Done,
            error_message: None,
            usage: Some(usage_step()),
        }
    }
}

/// Answerer that streams a partial then blocks until released (Done)
/// or cancelled (Aborted) — pins busy/dedupe/stop/delete races.
struct BlockingAnswerer {
    started: Arc<AtomicBool>,
    released: Arc<AtomicBool>,
}

#[async_trait]
impl SideAnswerer for BlockingAnswerer {
    async fn run(
        &self,
        req: SideAnswerRequest,
        on_text: Arc<dyn Fn(String) + Send + Sync>,
    ) -> SideAnswerOutcome {
        self.started.store(true, Ordering::SeqCst);
        on_text("partial-".into());
        loop {
            if req.cancel.is_cancelled() {
                return SideAnswerOutcome {
                    text: "partial-".into(),
                    outcome: SideAnswerOutcomeKind::Aborted,
                    error_message: None,
                    usage: None,
                };
            }
            if self.released.load(Ordering::SeqCst) {
                return SideAnswerOutcome {
                    text: "released answer".into(),
                    outcome: SideAnswerOutcomeKind::Done,
                    error_message: None,
                    usage: Some(usage_step()),
                };
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

/// Answerer that always fails with a partial.
struct FailAnswerer;

#[async_trait]
impl SideAnswerer for FailAnswerer {
    async fn run(
        &self,
        _req: SideAnswerRequest,
        on_text: Arc<dyn Fn(String) + Send + Sync>,
    ) -> SideAnswerOutcome {
        on_text("partial failure".into());
        SideAnswerOutcome {
            text: "partial failure".into(),
            outcome: SideAnswerOutcomeKind::Error,
            error_message: Some("boom".into()),
            usage: None,
        }
    }
}

/// Simulate the TS NDJSON consumer: thread, catchup text, then live
/// events until the terminal (side-chat.ts:78-111 `responseFor`).
async fn collect_attach(attach: SideAskAttach) -> Vec<SideStreamEvent> {
    let SideAskAttach {
        thread,
        catchup_text,
        mut rx,
        finished,
    } = attach;
    let mut events = vec![SideStreamEvent::Thread {
        thread: thread.clone(),
    }];
    if let Some(text) = catchup_text {
        events.push(SideStreamEvent::Text { text });
    }
    if finished {
        events.push(SideStreamEvent::Done { thread });
        return events;
    }
    loop {
        match timeout(Duration::from_secs(15), rx.recv()).await {
            Ok(Some(SideStreamEvent::Done { thread })) => {
                events.push(SideStreamEvent::Done { thread });
                break;
            }
            Ok(Some(ev @ SideStreamEvent::Error { .. })) => {
                events.push(ev);
                break;
            }
            Ok(Some(ev)) => events.push(ev),
            Ok(None) => break,
            Err(_) => panic!("attach timed out; events so far: {events:?}"),
        }
    }
    events
}

async fn wait_flag(flag: &AtomicBool, what: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while std::time::Instant::now() < deadline {
        if flag.load(Ordering::SeqCst) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

async fn settled(
    rx: &mut tokio::sync::broadcast::Receiver<AppEvent>,
    chat: &str,
) -> Option<String> {
    loop {
        match timeout(Duration::from_secs(30), rx.recv())
            .await
            .expect("turn timed out")
            .unwrap()
        {
            AppEvent::TurnSettled { chat_id, error } if chat_id == chat => return error,
            _ => {}
        }
    }
}

fn side_entries(record: &ChatRecord) -> Vec<Value> {
    record
        .messages()
        .iter()
        .filter(|m| m["customType"] == "side-question")
        .cloned()
        .collect()
}

// parity: learnharness/tests/side-chat.test.ts (ask/durable thread) +
// side-chat.ts:183-232 — spec 03 §5.1.
#[tokio::test]
async fn ask_happy_path_thread_text_done_usage_and_no_main_entry_yet() {
    let (app, _dir, data_dir) = app_with(vec![], true).await;
    seed_chat(&data_dir, "chat_side", lesson_messages());
    let captured = Arc::new(Mutex::new(Vec::new()));
    app.set_side_answerer(Arc::new(ImmediateAnswerer {
        text: "Because continuity preserves limits.".into(),
        captured: captured.clone(),
    }));

    let attach = app
        .ask_side_chat("chat_side", ask_input("req1"))
        .await
        .expect("ask");
    // The question is durable before the run settles (write-ahead law).
    let record = app.load_chat("chat_side").unwrap();
    assert_eq!(record.messages().len(), 2, "main record unchanged at ask");
    let threads = record.side_chats();
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].id, "side_lesson1");
    assert!(threads[0].open);
    assert_eq!(threads[0].anchor.message_id, "lesson1");
    assert_eq!(threads[0].anchor.part_id, "lesson1-t0");
    assert_eq!(threads[0].anchor.block_text, "Continuity is key.");
    assert_eq!(threads[0].messages.len(), 1);
    assert_eq!(threads[0].messages[0].id, "req1");
    assert_eq!(threads[0].messages[0].role, "user");

    let events = collect_attach(attach).await;
    match &events[0] {
        SideStreamEvent::Thread { thread } => {
            assert_eq!(
                thread.messages.len(),
                1,
                "thread event carries the question only"
            )
        }
        other => panic!("first event must be thread, got {other:?}"),
    }
    assert!(
        matches!(&events[1], SideStreamEvent::Text { text } if text.is_empty()),
        "catchup text event"
    );
    assert!(
        events.iter().any(|e| matches!(e, SideStreamEvent::Text { text } if text == "Because continuity preserves limits.")),
        "live text event: {events:?}"
    );
    let done_thread = match events.last().unwrap() {
        SideStreamEvent::Done { thread } => thread.clone(),
        other => panic!("last event must be done, got {other:?}"),
    };
    assert_eq!(done_thread.messages.len(), 2);
    let answer = &done_thread.messages[1];
    assert_eq!(answer.role, "assistant");
    assert_eq!(answer.text, "Because continuity preserves limits.");
    assert_eq!(answer.model.as_deref(), Some("faux:faux"));
    assert_eq!(answer.request_id.as_deref(), Some("req1"));
    assert_eq!(answer.stopped, None);
    assert_eq!(answer.error, None);

    // Usage rides the money channel keyed by the answer id.
    let record = app.load_chat("chat_side").unwrap();
    assert_eq!(
        record.messages().len(),
        2,
        "side delivery needs a main turn"
    );
    let turns = record.0["turns"].as_array().expect("usage log");
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0]["id"], answer.id);
    assert_eq!(turns[0]["messageId"], answer.id);
    assert_eq!(turns[0]["model"], "faux:faux");
    assert_eq!(turns[0]["steps"][0]["inputTokens"], 10);
    // The captured model turns wrap lesson + passage (side-chat.ts model turns).
    let captured = captured.lock().unwrap();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0][0].0, "user");
    assert!(captured[0][0].1.contains("<lesson>"));
    assert!(captured[0][0]
        .1
        .contains("<passage>\nContinuity is key.\n</passage>"));
    assert!(captured[0][0].1.contains("Side question: Why?"));
}

// parity: agent/side-chat.ts streamSideAnswer — the PRODUCTION
// PiSideAnswerer (no injection) pops the shared faux queue front at
// run start, streams full-text deltas, and the following teacher turn
// spends the NEXT script (shared-queue sequencing law).
#[tokio::test]
async fn production_answerer_pops_shared_faux_queue() {
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Faux side answer."), text_step("Teacher after.")],
        true,
    )
    .await;
    seed_chat(&data_dir, "chat_side", lesson_messages());
    let attach = app
        .ask_side_chat("chat_side", ask_input("req1"))
        .await
        .unwrap();
    let events = collect_attach(attach).await;
    let answer = match events.last().unwrap() {
        SideStreamEvent::Done { thread } => thread.messages[1].clone(),
        other => panic!("expected done, got {other:?}"),
    };
    assert_eq!(answer.text, "Faux side answer.");
    assert_eq!(answer.model.as_deref(), Some("faux:faux"));
    let record = app.load_chat("chat_side").unwrap();
    assert_eq!(
        record.0["turns"].as_array().unwrap().len(),
        1,
        "faux usage recorded"
    );

    let mut rx = app.subscribe();
    app.send_message("chat_side", "Go on.".into())
        .await
        .unwrap();
    assert_eq!(settled(&mut rx, "chat_side").await, None);
    let record = app.load_chat("chat_side").unwrap();
    assert!(
        record
            .messages()
            .iter()
            .any(|m| m["content"].to_string().contains("Teacher after.")),
        "second script spent by the teacher turn"
    );
    assert_eq!(side_entries(&record).len(), 2);
}

// parity: side-chat.ts:155-158 — requestId dedupe attaches; a second
// distinct ask while live is busy (409 SideBusy).
#[tokio::test]
async fn dedupe_request_id_and_busy_second_ask() {
    let (app, _dir, data_dir) = app_with(vec![], true).await;
    seed_chat(&data_dir, "chat_side", lesson_messages());
    let started = Arc::new(AtomicBool::new(false));
    let released = Arc::new(AtomicBool::new(false));
    app.set_side_answerer(Arc::new(BlockingAnswerer {
        started: started.clone(),
        released: released.clone(),
    }));

    let attach1 = app
        .ask_side_chat("chat_side", ask_input("req1"))
        .await
        .unwrap();
    wait_flag(&started, "answerer start").await;

    // Same requestId: dedupe attach to the SAME run, no second question.
    let attach2 = app
        .ask_side_chat("chat_side", ask_input("req1"))
        .await
        .expect("dedupe attach");
    assert!(!attach2.finished);
    assert_eq!(attach2.thread.id, "side_lesson1");
    let record = app.load_chat("chat_side").unwrap();
    assert_eq!(
        record.side_chats()[0].messages.len(),
        1,
        "one question persisted"
    );

    // Different requestId while live: busy.
    let mut other = ask_input("req2");
    other.text = "Another question".into();
    let err = app.ask_side_chat("chat_side", other).await.unwrap_err();
    assert!(matches!(err, AppError::SideBusy), "got {err:?}");

    released.store(true, Ordering::SeqCst);
    let events1 = collect_attach(attach1).await;
    let events2 = collect_attach(attach2).await;
    for events in [&events1, &events2] {
        assert!(
            matches!(events.last(), Some(SideStreamEvent::Done { .. })),
            "both attaches settle done: {events:?}"
        );
    }
    let record = app.load_chat("chat_side").unwrap();
    let thread = &record.side_chats()[0];
    assert_eq!(
        thread.messages.len(),
        2,
        "exactly one question + one answer"
    );
    assert_eq!(thread.messages[0].id, "req1");
}

// parity: side-chat.ts:255-259 stop — partial kept with stopped:true.
#[tokio::test]
async fn stop_persists_partial_stopped() {
    let (app, _dir, data_dir) = app_with(vec![], true).await;
    seed_chat(&data_dir, "chat_side", lesson_messages());
    let started = Arc::new(AtomicBool::new(false));
    let released = Arc::new(AtomicBool::new(false));
    app.set_side_answerer(Arc::new(BlockingAnswerer { started, released }));

    let attach = app
        .ask_side_chat("chat_side", ask_input("req1"))
        .await
        .unwrap();
    // Wait for the partial to stream.
    let (thread, catchup, mut rx, finished) = {
        let SideAskAttach {
            thread,
            catchup_text,
            rx,
            finished,
        } = attach;
        (thread, catchup_text, rx, finished)
    };
    assert!(!finished);
    let _ = (thread, catchup);
    let first = timeout(Duration::from_secs(10), rx.recv())
        .await
        .expect("partial")
        .expect("partial event");
    assert!(matches!(first, SideStreamEvent::Text { text } if text == "partial-"));

    assert!(app.stop_side_chat("chat_side", "side_lesson1").await);
    let done_thread;
    loop {
        match timeout(Duration::from_secs(10), rx.recv()).await {
            Ok(Some(SideStreamEvent::Done { thread })) => {
                done_thread = thread;
                break;
            }
            Ok(Some(_)) => continue,
            other => panic!("expected done, got {other:?}"),
        }
    }
    let answer = &done_thread.messages[1];
    assert_eq!(answer.stopped, Some(true));
    assert_eq!(answer.text, "partial-");
    // Nothing live anymore.
    assert!(!app.stop_side_chat("chat_side", "side_lesson1").await);
}

// parity: side-chat.ts:162-167 retry — failed evidence stays durable,
// model turns omit the failed tail; nothing-to-retry refuses (409).
#[tokio::test]
async fn retry_excludes_failed_from_model_turns_but_keeps_durable() {
    let (app, _dir, data_dir) = app_with(vec![], true).await;
    seed_chat(&data_dir, "chat_side", lesson_messages());
    app.set_side_answerer(Arc::new(FailAnswerer));
    let attach = app
        .ask_side_chat("chat_side", ask_input("req1"))
        .await
        .unwrap();
    let events = collect_attach(attach).await;
    assert!(matches!(events.last(), Some(SideStreamEvent::Done { .. })));
    let record = app.load_chat("chat_side").unwrap();
    let thread = &record.side_chats()[0];
    assert_eq!(thread.messages.len(), 2);
    assert_eq!(thread.messages[1].error.as_deref(), Some("boom"));

    let captured = Arc::new(Mutex::new(Vec::new()));
    app.set_side_answerer(Arc::new(ImmediateAnswerer {
        text: "Recovered answer.".into(),
        captured: captured.clone(),
    }));
    let retry = SideAskInput {
        thread_id: Some("side_lesson1".into()),
        anchor: None,
        text: String::new(),
        quotes: vec![],
        quote_citations: None,
        retry: true,
        request_id: Some("req2".into()),
        working: None,
    };
    let attach = app
        .ask_side_chat("chat_side", retry)
        .await
        .expect("retry ask");
    let events = collect_attach(attach).await;
    assert!(matches!(events.last(), Some(SideStreamEvent::Done { .. })));
    // Model turns: the failed tail is omitted (only the user turn replayed).
    let captured = captured.lock().unwrap();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].len(), 1, "turns: {:?}", captured[0]);
    assert_eq!(captured[0][0].0, "user");
    assert!(!captured[0][0].1.contains("partial failure"));
    drop(captured);
    // Durable thread keeps question + failed + recovered.
    let record = app.load_chat("chat_side").unwrap();
    let thread = &record.side_chats()[0];
    assert_eq!(thread.messages.len(), 3);
    assert_eq!(thread.messages[1].error.as_deref(), Some("boom"));
    assert_eq!(thread.messages[2].text, "Recovered answer.");

    // Nothing left to retry now.
    let retry2 = SideAskInput {
        thread_id: Some("side_lesson1".into()),
        anchor: None,
        text: String::new(),
        quotes: vec![],
        quote_citations: None,
        retry: true,
        request_id: Some("req3".into()),
        working: None,
    };
    let err = app.ask_side_chat("chat_side", retry2).await.unwrap_err();
    assert!(
        matches!(&err, AppError::Invalid(m) if m == "Nothing to retry"),
        "got {err:?}"
    );
}

// parity: side-conversation-context.test.ts + side-chat-delivery.test.ts
// — delivery lands once on the next main turn, exact entry template,
// and never duplicates on later turns (ledger law).
#[tokio::test]
async fn delivery_initial_call_entry_shape_and_exactly_once() {
    let (app, _dir, data_dir) = app_with(
        vec![
            text_step("Teacher reply one."),
            text_step("Teacher reply two."),
        ],
        true,
    )
    .await;
    seed_chat(&data_dir, "chat_side", lesson_messages());
    app.set_side_answerer(Arc::new(ImmediateAnswerer {
        text: "Because continuity preserves limits.".into(),
        captured: Arc::new(Mutex::new(Vec::new())),
    }));
    let attach = app
        .ask_side_chat("chat_side", ask_input("req1"))
        .await
        .unwrap();
    let _ = collect_attach(attach).await;
    assert!(side_entries(&app.load_chat("chat_side").unwrap()).is_empty());

    let mut rx = app.subscribe();
    app.send_message("chat_side", "Go on.".into())
        .await
        .unwrap();
    assert_eq!(settled(&mut rx, "chat_side").await, None);
    let record = app.load_chat("chat_side").unwrap();
    let entries = side_entries(&record);
    assert_eq!(entries.len(), 2, "question + helper entries: {entries:?}");
    assert_eq!(entries[0]["id"], "exchange_side_lesson1_update_1");
    assert_eq!(entries[1]["id"], "exchange_side_lesson1_update_2");
    assert_eq!(
        entries[0]["content"],
        "Recorded learner\u{2013}helper conversation update\nConversation: side_lesson1\n\nLearner:\nWhy?\n\nEnd of recorded learner\u{2013}helper conversation update."
    );
    assert_eq!(
        entries[1]["content"],
        "Recorded learner\u{2013}helper conversation update\nConversation: side_lesson1\n\nHelper:\nBecause continuity preserves limits.\n\nEnd of recorded learner\u{2013}helper conversation update."
    );
    // Position: after the learner's new message, before the reply.
    let pos =
        |pred: &dyn Fn(&Value) -> bool| record.messages().iter().position(|m| pred(m)).unwrap();
    let user_at = pos(&|m| m["content"] == "Go on.");
    let entry_at = pos(&|m| m["id"] == "exchange_side_lesson1_update_1");
    let reply_at = pos(&|m| m["content"].to_string().contains("Teacher reply one."));
    assert!(
        user_at < entry_at && entry_at < reply_at,
        "entry adjacent before reply"
    );

    // Second turn: ledger admits nothing new.
    app.send_message("chat_side", "Again.".into())
        .await
        .unwrap();
    assert_eq!(settled(&mut rx, "chat_side").await, None);
    let record = app.load_chat("chat_side").unwrap();
    assert_eq!(side_entries(&record).len(), 2, "no duplicate delivery");
}

// parity: side-chat-delivery.test.ts sibling law — delivery defers
// until ALL native results are adjacent; the answering turn that
// completes the batch carries the entries right after the last result.
#[tokio::test]
async fn sibling_questions_defer_delivery_until_batch_complete() {
    let quiz = |id: &str, q: &str| {
        json!({"type": "toolCall", "id": id, "name": "probe", "arguments": {
            "question": q,
            "options": [{"label": "a"}, {"label": "b"}],
            "correctAnswer": "a",
            "explanation": "x"
        }})
    };
    let (app, _dir, data_dir) = app_with(
        vec![
            step(vec![
                json!({"type": "text", "text": "Two checks."}),
                quiz("call_q1", "First?"),
                quiz("call_q2", "Second?"),
            ]),
            text_step("Both answered — moving on."),
        ],
        true,
    )
    .await;
    seed_chat(&data_dir, "chat_side", lesson_messages());
    let mut rx = app.subscribe();
    app.send_message("chat_side", "Start.".into())
        .await
        .unwrap();
    assert_eq!(settled(&mut rx, "chat_side").await, None);

    app.set_side_answerer(Arc::new(ImmediateAnswerer {
        text: "Side note while you answer.".into(),
        captured: Arc::new(Mutex::new(Vec::new())),
    }));
    let anchor = SideChatAnchor {
        message_id: record_assistant_id(&app, "chat_side"),
        part_id: String::new(),
        block_index: 0,
        block_text: "x".into(),
        extra: Default::default(),
    };
    let mut anchor = anchor;
    anchor.part_id = format!("{}-t0", anchor.message_id);
    let attach = app
        .ask_side_chat(
            "chat_side",
            SideAskInput {
                thread_id: None,
                anchor: Some(anchor),
                text: "Hint?".into(),
                quotes: vec![],
                quote_citations: None,
                retry: false,
                request_id: Some("req1".into()),
                working: None,
            },
        )
        .await
        .expect("side ask during open questions");
    let _ = collect_attach(attach).await;

    // Answering the FIRST sibling runs no turn and delivers nothing.
    app.answer_question(
        "chat_side",
        "call_q1",
        QuestionAnswer {
            selected: vec![1],
            confidence: Some(50),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let record = app.load_chat("chat_side").unwrap();
    assert!(
        side_entries(&record).is_empty(),
        "deferred while sibling open"
    );

    // Answering the LAST sibling runs the turn; entries land adjacent
    // after the final result, before the reply.
    app.answer_question(
        "chat_side",
        "call_q2",
        QuestionAnswer {
            selected: vec![1],
            confidence: Some(50),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(settled(&mut rx, "chat_side").await, None);
    let record = app.load_chat("chat_side").unwrap();
    let entries = side_entries(&record);
    assert_eq!(entries.len(), 2);
    let pos =
        |pred: &dyn Fn(&Value) -> bool| record.messages().iter().position(|m| pred(m)).unwrap();
    let result2_at = pos(&|m| m["toolCallId"] == "call_q2");
    let entry_at = pos(&|m| m["customType"] == "side-question");
    let reply_at = pos(&|m| m["content"].to_string().contains("Both answered"));
    assert!(result2_at < entry_at && entry_at < reply_at);
}

fn record_assistant_id(app: &App, chat: &str) -> String {
    app.load_chat(chat)
        .unwrap()
        .messages()
        .iter()
        .rev()
        .find(|m| m["role"] == "assistant")
        .and_then(|m| m["id"].as_str())
        .expect("assistant id")
        .to_string()
}

// parity: side-chat-delivery.test.ts oversized local refusal — the
// learner input persists, no entry publishes, and Pi's synthesized
// failed assistant carries the exact budget error + zero usage.
#[tokio::test]
async fn oversized_context_refuses_with_local_budget_failure_shape() {
    let (app, _dir, data_dir) = app_with(vec![text_step("never reached")], false).await;
    // Window unknown (faux) -> budget = effective threshold (floor 32000).
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::write(
        data_dir.join("settings.json"),
        json!({"version": 1, "compaction": {"thresholdTokens": 32000}}).to_string(),
    )
    .unwrap();
    let mut messages = vec![
        json!({"id": "u_big", "role": "user", "content": "x".repeat(200_000), "timestamp": 1}),
    ];
    messages.extend(lesson_messages());
    seed_chat(&data_dir, "chat_side", messages);
    app.set_side_answerer(Arc::new(ImmediateAnswerer {
        text: "Small side answer.".into(),
        captured: Arc::new(Mutex::new(Vec::new())),
    }));
    let attach = app
        .ask_side_chat("chat_side", ask_input("req1"))
        .await
        .unwrap();
    let _ = collect_attach(attach).await;

    let mut rx = app.subscribe();
    app.send_message("chat_side", "next".into()).await.unwrap();
    let error = settled(&mut rx, "chat_side").await;
    assert_eq!(error.as_deref(), Some(SIDE_CONTEXT_BUDGET_ERROR));
    let record = app.load_chat("chat_side").unwrap();
    assert!(
        side_entries(&record).is_empty(),
        "unadmitted entries never publish"
    );
    assert!(
        record.messages().iter().any(|m| m["content"] == "next"),
        "input preserved"
    );
    let failure = record
        .messages()
        .iter()
        .rev()
        .find(|m| m["role"] == "assistant")
        .expect("failure assistant");
    assert_eq!(failure["stopReason"], "error");
    assert_eq!(failure["errorMessage"], SIDE_CONTEXT_BUDGET_ERROR);
    assert_eq!(failure["content"][0]["text"], "");
    for key in ["input", "output", "cacheRead", "cacheWrite", "totalTokens"] {
        assert_eq!(failure["usage"][key], 0, "zero usage {key}");
    }
}

// parity: side-chat.ts stopAll on session delete — the settle drops
// its answer, attach consumers see the session-gone error, and the
// record is not resurrected.
#[tokio::test]
async fn delete_mid_run_drops_settle_and_errors_attach() {
    let (app, _dir, data_dir) = app_with(vec![], true).await;
    seed_chat(&data_dir, "chat_side", lesson_messages());
    let started = Arc::new(AtomicBool::new(false));
    let released = Arc::new(AtomicBool::new(false));
    app.set_side_answerer(Arc::new(BlockingAnswerer {
        started: started.clone(),
        released,
    }));
    let attach = app
        .ask_side_chat("chat_side", ask_input("req1"))
        .await
        .unwrap();
    wait_flag(&started, "answerer start").await;

    app.delete_chat("chat_side")
        .expect("delete during side run");
    assert!(app.load_chat("chat_side").is_err());

    let events = collect_attach(attach).await;
    assert!(
        matches!(events.last(), Some(SideStreamEvent::Error { error }) if error == "The session is gone."),
        "got {events:?}"
    );
    // No resurrection after the settle lands.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(app.load_chat("chat_side").is_err());
    assert!(!data_dir.join("chats/chat_side.json").exists());
}

// parity: side-chat.ts ask/watch/setOpen refusals (404/400 strings).
#[tokio::test]
async fn ask_refusals_unknown_chat_thread_and_segment() {
    let (app, _dir, data_dir) = app_with(vec![], true).await;
    seed_chat(&data_dir, "chat_side", lesson_messages());
    app.set_side_answerer(Arc::new(ImmediateAnswerer {
        text: "x".into(),
        captured: Arc::new(Mutex::new(Vec::new())),
    }));

    let err = app.ask_side_chat("nope", ask_input("r")).await.unwrap_err();
    assert!(matches!(err, AppError::NotFound), "got {err:?}");

    let unknown_thread = SideAskInput {
        thread_id: Some("side_nope".into()),
        anchor: None,
        text: "hi".into(),
        quotes: vec![],
        quote_citations: None,
        retry: false,
        request_id: None,
        working: None,
    };
    let err = app
        .ask_side_chat("chat_side", unknown_thread)
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::SideThreadNotFound), "got {err:?}");
    assert_eq!(err.to_string(), "Unknown side conversation");

    let mut bad_anchor = ask_input("r2");
    bad_anchor.anchor.as_mut().unwrap().message_id = "u1".into();
    bad_anchor.anchor.as_mut().unwrap().part_id = "u1-t0".into();
    let err = app
        .ask_side_chat("chat_side", bad_anchor)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, AppError::Invalid(m) if m == "The source is not a teaching segment in this session"),
        "got {err:?}"
    );

    // setOpen round-trip + unknown thread refusal.
    let attach = app
        .ask_side_chat("chat_side", ask_input("req1"))
        .await
        .unwrap();
    let _ = collect_attach(attach).await;
    let closed = app
        .set_side_open("chat_side", "side_lesson1", false)
        .unwrap();
    assert!(!closed.open);
    let err = app
        .set_side_open("chat_side", "side_nope", true)
        .unwrap_err();
    assert!(matches!(err, AppError::SideThreadNotFound));
    let (threads, answering) = app.list_side_chats("chat_side").unwrap();
    assert_eq!(threads.len(), 1);
    assert!(answering.is_empty(), "no live run after settle");
}
