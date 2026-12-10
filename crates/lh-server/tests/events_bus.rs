//! Events-bus parity (D84/D89): `sources-changed` on organization
//! writes and the DELETE-route `finally` triple
//! (`sources-changed` + `chats-changed` + `activity-changed`).
//! parity: learnharness/src/store/source-organization.ts:28,
//! learnharness/app/api/graph/sources/route.ts:18 — spec 03 §2.2-2.3.
//! No network, no real keys: a bare `App` over a temp data dir.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lh_core::chat::ChatRecord;
use lh_pi_client::SidecarConfig;
use lh_server::{App, AppConfig, AppEvent};
use serde_json::{json, Value};

async fn bare_app() -> (App, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let config = AppConfig {
        data_dir: dir.path().join("data"),
        auth_file: dir.path().join("auth.json"),
        sidecar: SidecarConfig::discover(),
        faux_scripts: Some(Arc::new(Mutex::new(VecDeque::new()))),
        job_faux_scripts: None,
        enable_compaction: true,
        enable_extraction: true,
        prepare_stages: None,
    };
    (App::start(config).await.expect("start"), dir)
}

async fn next_matching(
    rx: &mut tokio::sync::broadcast::Receiver<AppEvent>,
    what: &str,
) -> AppEvent {
    tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
        .expect("broadcast open")
}

// parity: learnharness/src/store/source-organization.ts:28 — every
// organization write emits `sources-changed` post-write.
#[tokio::test]
async fn org_change_emits_sources_changed() {
    let (app, _dir) = bare_app().await;
    let mut rx = app.subscribe();
    let outcome = app
        .source_directory_change(&json!({"action": "create-folder", "name": "X", "parentId": null}))
        .await
        .expect("create-folder succeeds");
    assert!(outcome.created_folder_id.is_some());
    match next_matching(&mut rx, "sources-changed").await {
        AppEvent::SourcesChanged => {}
        other => panic!("expected SourcesChanged, got {other:?}"),
    }
}

// parity: learnharness/app/api/graph/sources/route.ts:18 and
// .../folders/[id]/route.ts:22 — the DELETE finally emits
// sources-changed, chats-changed, activity-changed in that order.
#[tokio::test]
async fn deletion_finally_emits_triple_in_ts_order() {
    let (app, _dir) = bare_app().await;
    let mut rx = app.subscribe();
    app.emit_deletion_finally_events();
    for expected in ["sources", "chats", "activity"] {
        let got = next_matching(&mut rx, expected).await;
        match (expected, got) {
            ("sources", AppEvent::SourcesChanged) => {}
            ("chats", AppEvent::ChatsChanged) => {}
            ("activity", AppEvent::ActivityChanged) => {}
            (want, other) => panic!("expected {want} event, got {other:?}"),
        }
    }
}

// parity: learnharness/src/server/plugin-questions.ts:228-241 —
// reconcile appends the quiet `unreadable-protocol` cancellation for
// a bound-but-unreadable saved question, saves it byte-exactly, and
// emits `record-changed` ONLY post-write; a second pass writes and
// emits nothing (idempotence). Driven through the dismiss door,
// which reconciles first (app/api/chats/[id]/dismiss/route.ts:28):
// the dismissal itself then refuses as stale, exactly as TS.
#[tokio::test]
async fn reconcile_quiet_cancel_emits_record_changed_once() {
    let (app, dir) = bare_app().await;
    let chat_id = "chat-reconcile-fixture";
    let occurrence = json!({
        "messageId": "pose-msg", "contentIndex": 0,
        "toolCallId": "call_x", "toolName": "fixture_probe"
    });
    // TS fixture (plugin-question-native.test.ts:185): the posed
    // snapshot with protocolVersion 99 and no questionId — the
    // embedded occurrence binding makes it quiet-eligible.
    let announcement: Value = json!({
        "protocolVersion": 99, "pluginId": "fixture", "typeId": "code",
        "label": "Code answer", "variant": "probe",
        "occurrence": occurrence, "contractVersion": 1,
        "input": {"question": "Write a value.\n", "payload": {"prompt": "hi"}},
        "questionSchema": {"type": "object"},
        "answerSchema": {"anyOf": [{"type": "string"}]},
        "showThinking": true, "requiresAnswerRefinement": false
    });
    let mut record = ChatRecord::new(
        chat_id.to_string(),
        "Reconcile fixture".to_string(),
        "2026-12-10T00:00:00.000Z".to_string(),
    );
    record.0.insert(
        "messages".to_string(),
        json!([
            {"id": "u1", "role": "user", "content": [{"type": "text", "text": "Start"}], "timestamp": 1},
            {
                "id": "pose-msg", "role": "assistant", "stopReason": "toolUse", "timestamp": 2,
                "content": [{"type": "toolCall", "id": "call_x", "name": "fixture_probe", "arguments": {"question": "Write a value.\n", "payload": {"prompt": "hi"}}}],
                "lhQuestions": {"0": announcement}
            }
        ]),
    );
    let chats_dir = dir.path().join("data").join("chats");
    std::fs::create_dir_all(&chats_dir).unwrap();
    let path = chats_dir.join(format!("{chat_id}.json"));
    std::fs::write(&path, serde_json::to_string(&record).unwrap()).unwrap();

    let mut rx = app.subscribe();
    // The dismiss door reconciles first (:28): the quiet cancellation
    // lands, then the dismissal target itself is already resolved.
    let err = app
        .dismiss_plugin_question(chat_id, "call_x")
        .await
        .expect_err("dismissal refuses after reconcile resolved the call");
    assert!(
        err.to_string().contains("no longer pending"),
        "stale refusal, got {err}"
    );

    // Exactly the post-write `record-changed` (plugin-questions.ts:240).
    let mut found = false;
    for _ in 0..20 {
        match next_matching(&mut rx, "record-changed").await {
            AppEvent::RecordChanged { chat_id: id } => {
                assert_eq!(id, chat_id);
                found = true;
                break;
            }
            _ => {}
        }
    }
    assert!(found, "reconcile emitted record-changed");

    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let messages = saved["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3, "one cancellation appended: {messages:?}");
    let cancel = messages.last().unwrap();
    assert_eq!(cancel["role"], "toolResult");
    assert_eq!(cancel["toolCallId"], "call_x");
    assert_eq!(cancel["toolName"], "fixture_probe");
    assert_eq!(cancel["isError"], false);
    let details = &cancel["details"];
    assert_eq!(details["kind"], "plugin-question-cancelled");
    assert_eq!(details["reason"], "unreadable-protocol");
    assert!(details.get("questionId").is_none(), "no questionId: {details}");
    assert_eq!(details["occurrence"], occurrence);
    assert_eq!(
        cancel["content"][0]["text"],
        "The host cancelled this question because its saved host protocol is unreadable."
    );

    // Idempotence: a second pass writes nothing and emits nothing.
    let before = std::fs::read_to_string(&path).unwrap();
    assert!(app.dismiss_plugin_question(chat_id, "call_x").await.is_err());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        before,
        "second reconcile is a byte-exact no-op"
    );
    assert!(
        matches!(
            rx.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ),
        "no second record-changed"
    );
}
