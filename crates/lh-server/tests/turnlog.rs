//! TurnLog integration (H4): live capture during a real faux turn,
//! mid-run attach replay parity, unregister-at-settle, and the
//! `handle_chat_input` sibling detection.
//! parity: learnharness/src/server/pi/ui-stream.ts:139-223,338-358;
//! src/server/chat-handler.ts:565-573,987; src/server/turn-runs.ts.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lh_core::question::QuestionAnswer;
use lh_pi_client::SidecarConfig;
use lh_pi_protocol::{FauxScript, FauxStep};
use lh_server::*;
use serde_json::{json, Value};
use tokio::sync::broadcast;

fn step(content: Vec<Value>) -> FauxScript {
    FauxScript {
        steps: vec![FauxStep {
            content,
            ..Default::default()
        }],
    }
}

fn failing_step(message: &str) -> FauxScript {
    FauxScript {
        steps: vec![FauxStep {
            content: vec![json!({"type":"text","text":"partial"})],
            stop_reason: Some("error".to_string()),
            error_message: Some(message.to_string()),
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

fn probe_call(id: &str) -> Value {
    json!({"type":"toolCall","id":id,"name":"probe","arguments":{
        "question":"What is 2 + 2?",
        "options":[{"label":"3","value":"three"},{"label":"4","value":"four"}],
        "correctAnswer":"four",
        "explanation":"2 + 2 = 4."
    }})
}

async fn settled(rx: &mut broadcast::Receiver<AppEvent>, chat: &str) -> Option<String> {
    loop {
        match rx.recv().await.expect("events channel closed") {
            AppEvent::TurnSettled { chat_id, error } if chat_id == chat => return error,
            _ => {}
        }
    }
}

fn ty(event: &Value) -> &str {
    event.get("type").and_then(Value::as_str).unwrap_or("")
}

/// Drain a live receiver until the log closes (settle), with a guard.
async fn drain(rx: &mut broadcast::Receiver<Value>) -> Vec<Value> {
    let mut out = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_secs(30), rx.recv()).await {
            Ok(Ok(event)) => out.push(event),
            Ok(Err(_)) => break,
            Err(_) => panic!("live drain timed out after {out:?}"),
        }
    }
    out
}

fn settled_types(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .map(ty)
        .filter(|t| *t != "message_update" && *t != "tool_execution_update")
        .collect()
}

/// The `message_update` immediately preceding each `message_end`.
fn updates_before_ends(events: &[Value]) -> Vec<Value> {
    let mut pairs = Vec::new();
    let mut last_update: Option<Value> = None;
    for event in events {
        match ty(event) {
            "message_update" => last_update = Some(event.clone()),
            "message_end" => pairs.push(last_update.clone().unwrap_or(Value::Null)),
            _ => {}
        }
    }
    pairs
}

// parity: ui-stream.ts:344-345 (attach-then-replay) + :172-193
// (slot compaction + boundary flush): a subscriber attaching
// mid-stream replays the compacted prefix, then live events; the
// concatenation matches an at-start subscriber on every settled
// frame and on the final snapshot before each message_end.
#[tokio::test]
async fn mid_run_attach_replay_plus_live_matches_early_subscriber() {
    let (app, _dir) = app_with(vec![
        step(vec![
            json!({"type":"text","text":"Let's see."}),
            probe_call("call_q1"),
        ]),
        step(vec![json!({"type":"text","text":"unused"})]),
    ])
    .await;
    let mut events = app.subscribe();
    let created = app.create_session(None, None, None).unwrap();
    let chat = created.id;
    app.send_message(&chat, "Teach me".into()).await.unwrap();

    // Early subscriber: attached at claim, before the run records.
    let (early_replay, mut early_rx) = app.subscribe_turn(&chat).expect("log registered at claim");

    // Wait for the turn to start, then poll for a mid-run attach
    // whose replay already carries a message_update.
    loop {
        match events.recv().await.expect("events closed") {
            AppEvent::TurnStarted { chat_id } if chat_id == chat => break,
            AppEvent::TurnSettled { chat_id, .. } if chat_id == chat => {
                panic!("turn settled before mid-run attach")
            }
            _ => {}
        }
    }
    let mut late: Option<(Vec<Value>, broadcast::Receiver<Value>)> = None;
    for _ in 0..20_000 {
        match app.subscribe_turn(&chat) {
            Some((replay, rx)) => {
                if replay.iter().any(|e| ty(e) == "message_update") {
                    late = Some((replay, rx));
                    break;
                }
            }
            None => panic!("turn unregistered before mid-run attach"),
        }
        tokio::task::yield_now().await;
    }
    let (late_replay, mut late_rx) = late.expect("never observed a mid-run replay");

    let mut early_full = early_replay;
    early_full.extend(drain(&mut early_rx).await);
    let mut late_full = late_replay;
    late_full.extend(drain(&mut late_rx).await);

    // Settled spine identical, ends agent_start … agent_end.
    assert_eq!(settled_types(&early_full), settled_types(&late_full));
    assert_eq!(ty(early_full.first().unwrap()), "agent_start");
    assert_eq!(ty(late_full.first().unwrap()), "agent_start");
    assert_eq!(ty(early_full.last().unwrap()), "agent_end");
    assert_eq!(ty(late_full.last().unwrap()), "agent_end");
    // Tool boundary present (the probe call ran through the log).
    assert!(early_full.iter().any(|e| ty(e) == "tool_execution_start"));
    assert!(early_full.iter().any(|e| ty(e) == "tool_execution_end"));
    // Final message snapshot before each message_end is identical.
    assert_eq!(
        updates_before_ends(&early_full),
        updates_before_ends(&late_full)
    );
    assert!(
        updates_before_ends(&late_full)
            .iter()
            .any(|e| e.pointer("/message/content").is_some()),
        "final snapshots carry the full message"
    );
    // Slim law (ui-stream.ts:259-260): {type, message} only — no
    // sidecar `delta`, no `assistantMessageEvent` duplicate.
    for event in early_full.iter().chain(late_full.iter()) {
        if ty(event) == "message_update" {
            let keys: Vec<&str> = event
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(keys, ["type", "message"], "slim frame: {event}");
        }
    }
    // Unregistered at settle (turn-runs.ts:71-74); the settle event
    // itself was still owed to the App subscriber.
    assert_eq!(settled(&mut events, &chat).await, None);
    assert!(app.subscribe_turn(&chat).is_none());
}

// parity: chat-handler.ts:565-573 + :987 — answering one of two
// pending questions starts NO turn (`SettledNoTurn`); the last
// answer starts the reaction turn (`Started`).
#[tokio::test]
async fn handle_chat_input_sibling_detection() {
    let (app, _dir) = app_with(vec![
        step(vec![
            json!({"type":"text","text":"Two questions."}),
            probe_call("call_q1"),
            probe_call("call_q2"),
        ]),
        step(vec![json!({"type":"text","text":"Both answered."})]),
    ])
    .await;
    let mut events = app.subscribe();
    let created = app.create_session(None, None, None).unwrap();
    let chat = created.id;
    app.send_message(&chat, "Teach me".into()).await.unwrap();
    assert_eq!(settled(&mut events, &chat).await, None);

    let answer = |id: &str| ChatInput::Answer {
        tool_call_id: id.to_string(),
        answer: QuestionAnswer {
            selected: vec![2],
            confidence: Some(80),
            ..Default::default()
        },
        images: Default::default(),
    };
    assert_eq!(
        app.handle_chat_input(&chat, answer("call_q1"))
            .await
            .unwrap(),
        ChatInputOutcome::SettledNoTurn,
        "sibling still open: no turn"
    );
    assert!(!app.is_running(&chat));
    assert!(app.subscribe_turn(&chat).is_none());

    assert_eq!(
        app.handle_chat_input(&chat, answer("call_q2"))
            .await
            .unwrap(),
        ChatInputOutcome::Started,
        "last answer fires the reaction turn"
    );
    assert_eq!(settled(&mut events, &chat).await, None);
    let view = app.view(&chat).unwrap();
    assert!(view.items.iter().any(|i| matches!(
        i,
        ViewItem::Assistant { markdown, .. } if markdown.contains("Both answered")
    )));
    assert!(app.subscribe_turn(&chat).is_none());
}

// parity: turn-runs.ts:44-61 — a failed settlement retains its
// notice (`turn_failure`) while the log unregisters.
#[tokio::test]
async fn failure_retained_and_log_unregistered_after_settle() {
    let (app, _dir) = app_with(vec![failing_step("boom")]).await;
    let mut events = app.subscribe();
    let created = app.create_session(None, None, None).unwrap();
    let chat = created.id;
    app.send_message(&chat, "hi".into()).await.unwrap();
    let error = settled(&mut events, &chat).await;
    assert!(error.is_some(), "the failing faux step must fail the turn");
    assert!(app.subscribe_turn(&chat).is_none());
    assert_eq!(app.turn_failure(&chat), error);
}
