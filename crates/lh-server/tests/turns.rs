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

async fn settled(
    rx: &mut tokio::sync::broadcast::Receiver<AppEvent>,
    chat: &str,
) -> Option<String> {
    loop {
        match tokio::time::timeout(Duration::from_secs(30), rx.recv())
            .await
            .expect("turn timed out")
            .unwrap()
        {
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
        step(vec![
            json!({"type":"text","text":"Let's see what you know."}),
            probe_call("call_q1"),
        ]),
        step(vec![json!({"type":"text","text":"Right, it is 4."})]),
    ])
    .await;
    let mut rx = app.subscribe();
    let chat = app
        .create_chat(false, "Teach me arithmetic".into())
        .await
        .unwrap();
    assert_eq!(settled(&mut rx, &chat).await, None);

    let view = app.view(&chat).unwrap();
    let q = view
        .items
        .iter()
        .find_map(|i| {
            if let ViewItem::Question(q) = i {
                Some(q.clone())
            } else {
                None
            }
        })
        .expect("question");
    assert_eq!(q.tool, "probe");
    assert!(q.answer.is_none());
    assert_eq!(q.options.len(), 2);

    // placeholder toolResult is not persisted
    let rec = saved(&dir, &chat);
    let roles: Vec<&str> = rec["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["user", "assistant"]);
    assert_eq!(rec["title"], "Teach me arithmetic");
    assert_eq!(rec["version"], 2);
    assert!(rec["messages"][0]["id"]
        .as_str()
        .unwrap()
        .starts_with("msg_"));

    let correct = q.options.iter().find(|o| o.label == "4").unwrap().index;
    app.answer_question(
        &chat,
        "call_q1",
        QuestionAnswer {
            selected: vec![correct],
            confidence: Some(80),
            ..Default::default()
        },
    )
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
    let answer: Value =
        serde_json::from_str(msgs[2]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(answer["kind"], "quiz");
    assert_eq!(answer["correct"], true);

    let view = app.view(&chat).unwrap();
    assert!(view
        .items
        .iter()
        .any(|i| matches!(i, ViewItem::Assistant { markdown, .. } if markdown.contains("Right"))));
    assert_eq!(app.list_chats().unwrap().len(), 1);
}

/// Money channel (TS chat-handler.ts:640-652 collector + 886-898
/// append): a faux run appends exactly one `turns` entry whose model
/// stamp is provider-qualified, whose messageId is the turn's first
/// assistant message, and whose single step carries the collector's
/// 0-defaults for cacheWrite1h/reasoning (faux usage omits both).
#[tokio::test]
async fn faux_run_appends_exactly_one_turn_usage_entry() {
    let (app, dir) = app_with(vec![step(vec![json!({"type":"text","text":"Hello."})])]).await;
    let mut rx = app.subscribe();
    let chat = app
        .create_chat(false, "Teach me sums".into())
        .await
        .unwrap();
    assert_eq!(settled(&mut rx, &chat).await, None);

    let rec = saved(&dir, &chat);
    let turns = rec["turns"].as_array().expect("turns log appended");
    assert_eq!(turns.len(), 1);
    let entry = &turns[0];
    // TS mints crypto.randomUUID() (chat-handler.ts:640); Rust now mints
    // the same UUIDv4 shape via lh_core::ids::uuid_v4.
    let id = entry["id"].as_str().unwrap();
    assert_eq!(id.len(), 36, "turn id: {entry}");
    assert_eq!(&id[14..15], "4", "turn id version nibble: {entry}");
    assert_eq!(entry["model"], "faux:faux");
    let first_assistant = rec["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "assistant")
        .expect("assistant message persisted");
    assert_eq!(entry["messageId"], first_assistant["id"]);
    assert!(entry["at"].as_str().unwrap().ends_with('Z'));
    let steps = entry["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0]["cacheWrite1hTokens"], 0);
    assert_eq!(steps[0]["reasoningTokens"], 0);
    assert!(steps[0]["inputTokens"].is_number());
    assert!(steps[0]["outputTokens"].is_number());
}

/// TS admission (teacher-agent.ts:437): an aborted call is not a
/// billed step, so a run whose only assistant message aborted
/// collects no steps and appends nothing.
#[tokio::test]
async fn aborted_run_appends_no_turn_usage() {
    let aborted = FauxScript {
        steps: vec![FauxStep {
            content: vec![json!({"type":"text","text":"partial"})],
            stop_reason: Some("aborted".into()),
            ..Default::default()
        }],
    };
    let (app, dir) = app_with(vec![aborted]).await;
    let mut rx = app.subscribe();
    let chat = app
        .create_chat(false, "Teach me sums".into())
        .await
        .unwrap();
    let _ = settled(&mut rx, &chat).await;

    let rec = saved(&dir, &chat);
    assert!(
        rec.get("turns")
            .and_then(Value::as_array)
            .is_none_or(|t| t.is_empty()),
        "aborted run must not append usage: {rec}"
    );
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
        job_faux_scripts: None,
        enable_compaction: true,
        enable_extraction: true,
        prepare_stages: None,
    };
    let app = App::start(config).await.unwrap();
    assert!(matches!(
        app.create_chat(false, "x".into()).await,
        Err(AppError::ModelsNotConfigured)
    ));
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
    let chat = app
        .create_chat(false, "Teach me multiplication".into())
        .await
        .unwrap();
    assert_eq!(settled(&mut rx, &chat).await, None); // prober turn
    assert_eq!(settled(&mut rx, &chat).await, None); // teacher turn after handoff
    let rec = saved(&dir, &chat);
    let msgs = rec["messages"].as_array().unwrap();
    assert!(
        msgs.iter().any(|m| m["customType"] == "probe-handoff"),
        "handoff marker saved"
    );
    assert_eq!(rec["tree"]["nodes"].as_array().unwrap().len(), 2);
    let view = app.view(&chat).unwrap();
    assert!(view
        .items
        .iter()
        .any(|i| matches!(i, ViewItem::Plan { .. })));
}

fn quiz_call(id: &str, node_id: &str) -> Value {
    json!({"type":"toolCall","id":id,"name":"quiz","arguments":{
        "question":"Which comes first?",
        "type":"check",
        "nodeId":node_id,
        "options":[{"label":"Addition","value":"addition"},{"label":"Multiplication","value":"multiplication"}],
        "correctAnswer":"addition",
        "explanation":"Addition is the prerequisite."
    }})
}

/// parity: learnharness/src/core/plan-blocks.ts:75-95 (one marker per
/// turn for the last successful plan_init) + turn-service.ts:83-87
/// (appended at persist, statuses derived over record + stamped turn)
/// + native-messages.ts:286-299 (marker/details shape). Turn 1 plans
/// then quizzes node `add` in the SAME turn — the frozen snapshot
/// already shows `add` current. Turn 2 rewrites the plan and quizzes
/// `mul` — the new snapshot derives `add` visited, `mul` current.
#[tokio::test]
async fn plan_init_persists_plan_block_markers_with_derived_statuses() {
    let mermaid = "graph TD\n  add[Addition] --> mul[Multiplication]";
    let (app, dir) = app_with(vec![
        step(vec![json!({"type":"toolCall","id":"call_done","name":"probe_done","arguments":{
            "assessment":{"strands":[{"strand":"addition","assessment":"solid"}],"summary":"Knows addition."}
        }})]),
        FauxScript {
            steps: vec![
                FauxStep { content: vec![json!({"type":"toolCall","id":"call_plan1","name":"plan_init","arguments":{"mermaid":mermaid}})], ..Default::default() },
                FauxStep { content: vec![quiz_call("call_quiz1", "add")], ..Default::default() },
            ],
        },
        FauxScript {
            steps: vec![
                FauxStep { content: vec![json!({"type":"toolCall","id":"call_plan2","name":"plan_init","arguments":{"mermaid":mermaid}})], ..Default::default() },
                FauxStep { content: vec![quiz_call("call_quiz2", "mul")], ..Default::default() },
            ],
        },
    ])
    .await;
    let mut rx = app.subscribe();
    let chat = app
        .create_chat(false, "Teach me multiplication".into())
        .await
        .unwrap();
    assert_eq!(settled(&mut rx, &chat).await, None); // prober turn
    assert_eq!(settled(&mut rx, &chat).await, None); // teacher turn: plan + quiz(add)

    app.send_message(&chat, "keep going".into()).await.unwrap();
    assert_eq!(settled(&mut rx, &chat).await, None); // turn 2: replan + quiz(mul)

    let rec = saved(&dir, &chat);
    let node_ids: Vec<&str> = rec["tree"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert_eq!(node_ids, ["add", "mul"]);
    let msgs = rec["messages"].as_array().unwrap();
    let markers: Vec<&Value> = msgs
        .iter()
        .filter(|m| m["customType"] == "plan-block")
        .collect();
    assert_eq!(markers.len(), 2, "one plan-block marker per plan_init turn");

    let status_of = |block: &Value, id: &str| -> String {
        block["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == id)
            .unwrap()["status"]
            .as_str()
            .unwrap()
            .to_string()
    };
    for (marker, call, current) in [
        (markers[0], "call_plan1", "add"),
        (markers[1], "call_plan2", "mul"),
    ] {
        assert_eq!(marker["role"], "custom");
        assert_eq!(marker["content"], "");
        assert_eq!(marker["display"], true);
        let details = marker["details"].as_object().unwrap();
        let mut detail_keys: Vec<&str> = details.keys().map(String::as_str).collect();
        detail_keys.sort_unstable();
        assert_eq!(
            detail_keys,
            ["block", "planCallId"],
            "exact marker details keys"
        );
        assert_eq!(details["planCallId"], call);
        let block = &details["block"];
        let mut block_keys: Vec<&str> = block
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        block_keys.sort_unstable();
        assert_eq!(
            block_keys,
            ["at", "current", "edges", "kind", "nodes"],
            "exact snapshot keys"
        );
        assert_eq!(block["kind"], "full");
        assert!(block["at"].as_str().unwrap().ends_with('Z'));
        assert_eq!(block["current"], current);
        assert_eq!(block["edges"], json!([{"from": "add", "to": "mul"}]));
        assert_eq!(status_of(block, current), "current");
    }
    // Marker 1 froze before any move: add current, mul upcoming.
    // Marker 2 derived over the whole transcript: add visited, mul current.
    let b0 = &markers[0]["details"]["block"];
    let b1 = &markers[1]["details"]["block"];
    assert_eq!(status_of(b0, "add"), "current");
    assert_eq!(status_of(b0, "mul"), "upcoming");
    assert_eq!(status_of(b1, "add"), "visited");
    assert_eq!(status_of(b1, "mul"), "current");

    // The projection splices both frozen blocks in flow.
    let view = app.view(&chat).unwrap();
    let currents: Vec<Option<&str>> = view
        .items
        .iter()
        .filter_map(|i| {
            if let ViewItem::Plan { block } = i {
                Some(block.current.as_deref())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(currents, [Some("add"), Some("mul")]);
}
