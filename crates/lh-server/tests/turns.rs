//! End-to-end turns through the real Pi sidecar with scripted faux responses.
//! Checks the saved files follow the TS chat format.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lh_core::question::QuestionAnswer;
use lh_pi_client::SidecarConfig;
use lh_pi_protocol::{FauxScript, FauxStep};
use lh_server::*;
use serde_json::{json, Value};

fn step(content: Vec<Value>) -> FauxScript {
    FauxScript { steps: vec![FauxStep { content, ..Default::default() }] }
}

async fn app_with(scripts: Vec<FauxScript>) -> (App, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let config = AppConfig {
        data_dir: dir.path().join("data"),
        auth_file: dir.path().join("auth.json"),
        sidecar: SidecarConfig::discover(),
        faux_scripts: Some(Arc::new(Mutex::new(VecDeque::from(scripts)))),
    };
    (App::start(config).await.expect("start"), dir)
}

async fn settled(rx: &mut tokio::sync::broadcast::Receiver<AppEvent>, chat: &str) -> Option<String> {
    loop {
        match tokio::time::timeout(Duration::from_secs(30), rx.recv()).await.expect("turn timed out").unwrap() {
            AppEvent::TurnSettled { chat_id, error } if chat_id == chat => return error,
            _ => {}
        }
    }
}

fn saved(dir: &tempfile::TempDir, chat: &str) -> Value {
    let text = std::fs::read_to_string(dir.path().join(format!("data/chats/{chat}.json"))).unwrap();
    assert!(text.starts_with("{\n\t\"id\""), "TS tab-indented format");
    serde_json::from_str(&text).unwrap()
}

fn probe_call(id: &str) -> Value {
    json!({"type":"toolCall","id":id,"name":"probe","arguments":{
        "question":"What is 2 + 2?",
        "options":[{"label":"3","value":"three"},{"label":"4","value":"four"}],
        "correctAnswer":"four",
        "explanation":"2 + 2 = 4."
    }})
}

#[tokio::test]
async fn question_answer_cycle_is_saved_in_ts_format() {
    let (app, dir) = app_with(vec![
        step(vec![json!({"type":"text","text":"Let's see what you know."}), probe_call("call_q1")]),
        step(vec![json!({"type":"text","text":"Right, it is 4."})]),
    ])
    .await;
    let mut rx = app.subscribe();
    let chat = app.create_chat(false, "Teach me arithmetic".into()).await.unwrap();
    assert_eq!(settled(&mut rx, &chat).await, None);

    let view = app.view(&chat).unwrap();
    let q = view.items.iter().find_map(|i| if let ViewItem::Question(q) = i { Some(q.clone()) } else { None }).expect("question");
    assert_eq!(q.tool, "probe");
    assert!(q.answer.is_none());
    assert_eq!(q.options.len(), 2);

    // placeholder toolResult is not persisted
    let rec = saved(&dir, &chat);
    let roles: Vec<&str> = rec["messages"].as_array().unwrap().iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["user", "assistant"]);
    assert_eq!(rec["title"], "Teach me arithmetic");
    assert_eq!(rec["version"], 2);
    assert!(rec["messages"][0]["id"].as_str().unwrap().starts_with("msg_"));

    let correct = q.options.iter().find(|o| o.label == "4").unwrap().index;
    app.answer_question(&chat, "call_q1", QuestionAnswer { selected: vec![correct], confidence: Some(80), ..Default::default() })
        .await
        .unwrap();
    assert_eq!(settled(&mut rx, &chat).await, None);

    let rec = saved(&dir, &chat);
    let msgs = rec["messages"].as_array().unwrap();
    let roles: Vec<&str> = msgs.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["user", "assistant", "toolResult", "assistant"]);
    assert_eq!(msgs[2]["toolCallId"], "call_q1");
    assert_eq!(msgs[2]["toolName"], "probe");
    assert!(msgs[2]["id"].as_str().unwrap().starts_with("msg_"));
    let answer: Value = serde_json::from_str(msgs[2]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(answer["kind"], "quiz");
    assert_eq!(answer["correct"], true);

    let view = app.view(&chat).unwrap();
    assert!(view.items.iter().any(|i| matches!(i, ViewItem::Assistant { markdown, .. } if markdown.contains("Right"))));
    assert_eq!(app.list_chats().unwrap().len(), 1);
}

#[tokio::test]
async fn competing_turn_is_refused() {
    let (app, _dir) = app_with(vec![step(vec![json!({"type":"text","text":"hi"})])]).await;
    let mut rx = app.subscribe();
    let chat = app.create_chat(false, "first".into()).await.unwrap();
    // the first turn is still running (or just settled); a second send while running is Busy
    let second = app.send_message(&chat, "second".into()).await;
    if app.is_running(&chat) {
        assert!(matches!(second, Err(AppError::Busy)));
    }
    settled(&mut rx, &chat).await;
}

#[tokio::test]
async fn no_model_configured_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let config = AppConfig {
        data_dir: dir.path().join("data"),
        auth_file: dir.path().join("auth.json"),
        sidecar: SidecarConfig::discover(),
        faux_scripts: None,
    };
    let app = App::start(config).await.unwrap();
    assert!(matches!(app.create_chat(false, "x".into()).await, Err(AppError::ModelsNotConfigured)));
    assert!(app.list_chats().unwrap().is_empty());
}

#[tokio::test]
async fn probe_done_hands_off_to_the_teacher_who_plans() {
    let (app, dir) = app_with(vec![
        step(vec![json!({"type":"toolCall","id":"call_done","name":"probe_done","arguments":{
            "assessment":{"strands":[{"strand":"addition","assessment":"solid"}],"summary":"Knows addition."}
        }})]),
        FauxScript {
            steps: vec![
                FauxStep { content: vec![json!({"type":"toolCall","id":"call_plan","name":"plan_init","arguments":{
                    "mermaid":"graph TD\n  add[Addition] --> mul[Multiplication]"
                }})], ..Default::default() },
                FauxStep { content: vec![json!({"type":"text","text":"Here is the plan."})], ..Default::default() },
            ],
        },
    ])
    .await;
    let mut rx = app.subscribe();
    let chat = app.create_chat(false, "Teach me multiplication".into()).await.unwrap();
    assert_eq!(settled(&mut rx, &chat).await, None); // prober turn
    assert_eq!(settled(&mut rx, &chat).await, None); // teacher turn after handoff
    let rec = saved(&dir, &chat);
    let msgs = rec["messages"].as_array().unwrap();
    assert!(msgs.iter().any(|m| m["customType"] == "probe-handoff"), "handoff marker saved");
    assert_eq!(rec["tree"]["nodes"].as_array().unwrap().len(), 2);
    let view = app.view(&chat).unwrap();
    assert!(view.items.iter().any(|i| matches!(i, ViewItem::Plan { .. })));
}
