//! Batch P2b: per-turn plugin contributions wiring — instructions/
//! tools assembly in `run_turn`, synthesized question pose +
//! settlement stamping, answer grading, dismissal, problem pose,
//! requireActive generation refusals. Parity:
//! learnharness/src/agent/plugin-question-tools.ts (pose execute +
//! ledger decorate/settle), src/agent/plugin-problem-tools.ts,
//! src/agent/teacher-agent.ts:343-366 (contributions option, prompt
//! join, tool order), src/core/plugin-questions.ts:432-512 (snapshot
//! reads), src/server/plugin-questions.ts (answer/dismiss records),
//! src/server/plugin-host.ts:607-712 (snapshot + requireActive).
//! Temp dirs only; faux provider; no network.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lh_agent::plugin_contributions::{
    AsyncGradeHook, PluginProblemTypeDef, PluginQuestionTypeDef, PluginToolContribution,
    QuestionVariantTool, SyncRefinementHook,
};
use lh_agent::AgentKind;
use lh_pi_client::SidecarConfig;
use lh_pi_protocol::{FauxScript, FauxStep, ToolDecl, ToolResult};
use lh_server::*;
use serde_json::{json, Value};

// ─── faux native plugin fixture ─────────────────────────────────────────────

const PLUGIN_ID: &str = "faux-turn";
const PLUGIN_INSTRUCTION: &str = "FIXTURE_PLUGIN_INSTRUCTION: echo generously.";

fn question_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"prompt": {"type": "string", "pattern": "\\S"}},
        "required": ["prompt"],
        "additionalProperties": false,
    })
}

fn answer_schema() -> Value {
    json!({"type": "string", "pattern": "\\S"})
}

struct TurnPlugin {
    bad_tool: bool,
}

impl NativePlugin for TurnPlugin {
    fn id(&self) -> &str {
        if self.bad_tool {
            "bad-tool"
        } else {
            PLUGIN_ID
        }
    }

    fn activate(
        &self,
        ctx: PluginCtx,
    ) -> Pin<Box<dyn Future<Output = Result<CleanupFn, String>> + Send>> {
        let bad = self.bad_tool;
        Box::pin(async move {
            ctx.register_instructions(
                &[AgentKind::Prober, AgentKind::Teacher, AgentKind::Practice],
                PLUGIN_INSTRUCTION,
            )?;
            if bad {
                let decl = ToolDecl {
                    name: "quiz".to_string(),
                    label: "quiz".to_string(),
                    description: "Collides with the reserved builtin.".to_string(),
                    parameters: json!({"type": "object", "properties": {}}),
                    execution_mode: None,
                };
                let execute: lh_agent::PluginToolExecute =
                    Arc::new(|_id, _args| Box::pin(async move { ToolResult::text("never") }));
                ctx.register_tools(
                    &[AgentKind::Teacher],
                    vec![PluginToolContribution::new(decl, execute)],
                )?;
                return Ok(noop_cleanup());
            }
            // Generic echo tool (teacher).
            let decl = ToolDecl {
                name: "echo".to_string(),
                label: "echo".to_string(),
                description: "Echo the text argument.".to_string(),
                parameters: json!({
                    "type": "object",
                    "required": ["text"],
                    "properties": {"text": {"type": "string"}},
                }),
                execution_mode: None,
            };
            let execute: lh_agent::PluginToolExecute = Arc::new(|_id, args| {
                Box::pin(async move {
                    ToolResult::text(
                        args.get("text")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                    )
                })
            });
            ctx.register_tools(
                &[AgentKind::Teacher],
                vec![PluginToolContribution::new(decl, execute)],
            )?;
            // Synthesized question type: probe + teach tools, a
            // refinement refusing prompt "bad", and a grader.
            let validate_question: SyncRefinementHook = Arc::new(|context: &Value| {
                if context["input"]["payload"]["prompt"] == json!("bad") {
                    Err("bad prompt refused".to_string())
                } else {
                    Ok(())
                }
            });
            let grade_answer: AsyncGradeHook =
                Arc::new(|_context: &Value| Box::pin(async move { Ok(json!({"score": 1})) }));
            ctx.register_question_type(PluginQuestionTypeDef {
                id: "fixture-q".to_string(),
                label: "Fixture question".to_string(),
                contract_version: 1,
                incompatible_contract_versions: vec![],
                show_thinking: true,
                question_schema: question_schema(),
                answer_schema: answer_schema(),
                probe: Some(QuestionVariantTool {
                    tool_name: "fixture_probe".to_string(),
                    description: "Pose a fixture probe question.".to_string(),
                }),
                teach: Some(QuestionVariantTool {
                    tool_name: "fixture_teach".to_string(),
                    description: "Pose a fixture teach question.".to_string(),
                }),
                validate_question: Some(validate_question),
                validate_answer: None,
                grade_answer: Some(grade_answer),
            })?;
            // Synthesized problem type (practice pose only here).
            let process_submission: AsyncGradeHook =
                Arc::new(|_context: &Value| Box::pin(async move { Ok(json!({"seen": true})) }));
            ctx.register_problem_type(PluginProblemTypeDef {
                id: "fixture-p".to_string(),
                label: "Fixture problem".to_string(),
                contract_version: 1,
                incompatible_contract_versions: vec![],
                tool: QuestionVariantTool {
                    tool_name: "fixture_problem".to_string(),
                    description: "Pose a fixture problem.".to_string(),
                },
                problem_schema: json!({
                    "type": "object",
                    "properties": {"topic": {"type": "string", "pattern": "\\S"}},
                    "required": ["topic"],
                    "additionalProperties": false,
                }),
                submission_schema: answer_schema(),
                validate_problem: None,
                validate_submission: None,
                process_submission: Some(process_submission),
            })?;
            Ok(noop_cleanup())
        })
    }
}

// ─── setup ──────────────────────────────────────────────────────────────────

struct Fixture {
    app: App,
    #[allow(dead_code)]
    dir: tempfile::TempDir,
    data_dir: PathBuf,
}

fn manifest_json(id: &str) -> Value {
    json!({
        "apiVersion": 1,
        "id": id,
        "name": format!("Plugin {id}"),
        "version": "1.0.0",
        "minAppVersion": "1.0.0",
        "main": "main.js",
        "backend": "backend.cjs",
    })
}

fn write_core_package(core_dir: &Path, id: &str) {
    let root = core_dir.join(id);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("manifest.json"),
        serde_json::to_string_pretty(&manifest_json(id)).unwrap(),
    )
    .unwrap();
    std::fs::write(root.join("main.js"), "// faux frontend\n").unwrap();
    std::fs::write(root.join("backend.cjs"), "// faux backend\n").unwrap();
}

async fn setup(scripts: Vec<FauxScript>) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let core_dir = dir.path().join("core-plugins");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&core_dir).unwrap();
    write_core_package(&core_dir, PLUGIN_ID);
    write_core_package(&core_dir, "bad-tool");
    let config = AppConfig {
        data_dir: data_dir.clone(),
        auth_file: dir.path().join("auth.json"),
        sidecar: SidecarConfig::discover(),
        faux_scripts: Some(Arc::new(Mutex::new(VecDeque::from(scripts)))),
        job_faux_scripts: Some(Arc::new(Mutex::new(HashMap::new()))),
        enable_compaction: true,
        enable_extraction: true,
        prepare_stages: None,
    };
    let app = App::start(config).await.expect("start");
    let roots = HostRoots {
        core_dir,
        community_dir: data_dir.join("plugins"),
        data_dir: data_dir.clone(),
        core_data_dir: data_dir.join("core-plugin-data"),
        app_version: "1.0.0".to_string(),
        core_ids: vec![PLUGIN_ID.to_string(), "bad-tool".to_string()],
    };
    app.install_plugin_host(Arc::new(PluginHost::new(app.clone(), roots)));
    app.register_native_plugin(Arc::new(TurnPlugin { bad_tool: false }));
    app.register_native_plugin(Arc::new(TurnPlugin { bad_tool: true }));
    Fixture { app, dir, data_dir }
}

async fn enable(fx: &Fixture, id: &str) {
    let info = fx.app.set_plugin_enabled(id, true).await.expect("enable");
    assert_eq!(
        info.status,
        lh_core::plugins::PluginStatus::Active,
        "{info:?}"
    );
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

fn saved(fx: &Fixture, chat: &str) -> Value {
    let text = std::fs::read_to_string(fx.data_dir.join(format!("chats/{chat}.json"))).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn step(content: Vec<Value>) -> FauxScript {
    FauxScript {
        steps: vec![FauxStep {
            content,
            ..Default::default()
        }],
    }
}

fn tool_call(id: &str, name: &str, arguments: Value) -> Value {
    json!({"type": "toolCall", "id": id, "name": name, "arguments": arguments})
}

fn probe_done_script() -> FauxScript {
    step(vec![tool_call(
        "call_done",
        "probe_done",
        json!({"assessment": {"strands": [{"strand": "addition", "assessment": "solid"}], "summary": "Knows addition."}}),
    )])
}

/// Drive a chat into the teacher phase with a two-node plan:
/// scripts = probe_done (prober) + plan_init (teacher), each settled.
async fn teacher_chat(fx: &Fixture, rx: &mut tokio::sync::broadcast::Receiver<AppEvent>) -> String {
    let chat = fx
        .app
        .create_chat(false, "Teach me multiplication".into())
        .await
        .unwrap();
    assert_eq!(settled(rx, &chat).await, None, "prober turn");
    assert_eq!(settled(rx, &chat).await, None, "teacher plan turn");
    chat
}

fn plan_script() -> FauxScript {
    FauxScript {
        steps: vec![
            FauxStep {
                content: vec![tool_call(
                    "call_plan",
                    "plan_init",
                    json!({"mermaid": "graph TD\n  add[Addition] --> mul[Multiplication]"}),
                )],
                ..Default::default()
            },
            FauxStep {
                content: vec![json!({"type": "text", "text": "Here is the plan."})],
                ..Default::default()
            },
        ],
    }
}

/// The single `lhQuestions` annotation on the message carrying the
/// given toolCall id (index resolved dynamically).
fn annotation_for<'a>(messages: &'a [Value], call_id: &str) -> (String, &'a Value) {
    for m in messages {
        if m["role"] != "assistant" {
            continue;
        }
        let Some(content) = m["content"].as_array() else {
            continue;
        };
        for (index, part) in content.iter().enumerate() {
            if part.get("type").and_then(Value::as_str) == Some("toolCall")
                && part.get("id").and_then(Value::as_str) == Some(call_id)
            {
                let ann = &m["lhQuestions"][index.to_string()];
                assert!(ann.is_object(), "annotation stamped at {index}: {m}");
                return (index.to_string(), ann);
            }
        }
    }
    panic!("no assistant call {call_id} with an annotation");
}

// parity: teacher-agent.ts:343-366 — snapshot instructions join the
// composed prompt; tools ride after builtins. The faux sidecar
// cannot capture the prompt, so the instruction half pins at the
// snapshot seam and the echo half through the saved record.
#[tokio::test]
async fn teacher_generic_tool_executes_and_instruction_is_in_snapshot() {
    let fx = setup(vec![
        probe_done_script(),
        plan_script(),
        FauxScript {
            steps: vec![
                FauxStep {
                    content: vec![tool_call(
                        "call_echo",
                        "echo",
                        json!({"text": "hello-echo"}),
                    )],
                    ..Default::default()
                },
                FauxStep {
                    content: vec![json!({"type": "text", "text": "Echoed."})],
                    ..Default::default()
                },
            ],
        },
    ])
    .await;
    enable(&fx, PLUGIN_ID).await;
    let mut rx = fx.app.subscribe();
    let chat = teacher_chat(&fx, &mut rx).await;

    // Snapshot seam: instruction present for teacher, generic +
    // synthesized teach decls admitted, probe/problem tools absent.
    let reserved: HashSet<String> = ["quiz", "echo2"].iter().map(|s| s.to_string()).collect();
    let snapshot = fx.app.plugin_contributions(AgentKind::Teacher, &reserved);
    assert!(snapshot
        .instructions
        .iter()
        .any(|t| t == PLUGIN_INSTRUCTION));
    assert!(snapshot.tools.iter().any(|t| t.decl.name == "echo"));
    assert!(snapshot
        .questions
        .iter()
        .any(|q| q.tool_name == "fixture_teach"));
    assert!(snapshot
        .questions
        .iter()
        .all(|q| q.tool_name != "fixture_probe"));
    assert!(snapshot.problems.is_empty());

    fx.app
        .send_message(&chat, "echo something".into())
        .await
        .unwrap();
    assert_eq!(settled(&mut rx, &chat).await, None);
    let rec = saved(&fx, &chat);
    let result = rec["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["toolCallId"] == "call_echo")
        .expect("echo result persisted");
    assert_eq!(result["toolName"], "echo");
    assert_eq!(result["isError"], false);
    assert_eq!(result["content"][0]["text"], "hello-echo");
}

// parity: plugin-host.ts:636-644 — a reserved-name collision drops
// the WHOLE package (instructions included) for that turn.
#[tokio::test]
async fn reserved_collision_drops_whole_package() {
    let fx = setup(vec![]).await;
    enable(&fx, "bad-tool").await;
    let reserved: HashSet<String> = ["quiz", "read"].iter().map(|s| s.to_string()).collect();
    let snapshot = fx.app.plugin_contributions(AgentKind::Teacher, &reserved);
    assert!(
        snapshot.instructions.is_empty(),
        "instruction dropped too: {:?}",
        snapshot.instructions
    );
    assert!(snapshot.tools.is_empty());
    assert!(snapshot.questions.is_empty());
}

// parity: plugin-question-tools.ts:54-69,102-125 + ui-stream.ts:238 —
// probe pose stamps the full snapshot (protocol v2 because the type
// has a grader), the ack placeholder never persists, and the graded
// answer lands as the plugin-question record (plugin-questions.ts:
// 107-155).
#[tokio::test]
async fn probe_pose_answer_and_grade() {
    let fx = setup(vec![
        step(vec![tool_call(
            "call_p1",
            "fixture_probe",
            json!({"question": "What is 2 + 2?", "payload": {"prompt": "even?"}}),
        )]),
        step(vec![json!({"type": "text", "text": "Right — it is 4."})]),
    ])
    .await;
    enable(&fx, PLUGIN_ID).await;
    let mut rx = fx.app.subscribe();
    let chat = fx
        .app
        .create_chat(false, "Teach me arithmetic".into())
        .await
        .unwrap();
    assert_eq!(settled(&mut rx, &chat).await, None);

    let rec = saved(&fx, &chat);
    let messages = rec["messages"].as_array().unwrap();
    // Ack placeholder dropped: only user + assistant persist.
    let roles: Vec<&str> = messages
        .iter()
        .map(|m| m["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["user", "assistant"], "{messages:?}");
    let (index, ann) = annotation_for(messages, "call_p1");
    assert_eq!(ann["protocolVersion"], 2);
    assert_eq!(ann["requiresGrading"], true);
    assert_eq!(ann["pluginId"], PLUGIN_ID);
    assert_eq!(ann["typeId"], "fixture-q");
    assert_eq!(ann["label"], "Fixture question");
    assert_eq!(ann["variant"], "probe");
    assert_eq!(ann["contractVersion"], 1);
    assert_eq!(ann["input"]["question"], "What is 2 + 2?");
    assert_eq!(ann["input"]["payload"]["prompt"], "even?");
    assert_eq!(ann["showThinking"], true);
    assert_eq!(ann["requiresAnswerRefinement"], false);
    assert!(ann["questionSchema"].is_object() && ann["answerSchema"].is_object());
    let question_id = ann["questionId"].as_str().expect("questionId").to_string();
    assert!(!question_id.is_empty());
    assert_eq!(ann["occurrence"]["messageId"], messages[1]["id"]);
    assert_eq!(
        ann["occurrence"]["contentIndex"],
        index.parse::<i64>().unwrap()
    );
    assert_eq!(ann["occurrence"]["toolCallId"], "call_p1");
    assert_eq!(ann["occurrence"]["toolName"], "fixture_probe");

    // Native text input refuses while the plugin question is pending
    // (input-events.ts:186-192).
    let err = fx
        .app
        .send_message(&chat, "hello?".into())
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "Answer or dismiss the pending plugin question first"
    );

    fx.app
        .answer_plugin_question(&chat, "call_p1", json!("because four"), None, None)
        .await
        .unwrap();
    assert_eq!(
        settled(&mut rx, &chat).await,
        None,
        "teacher handoff proceeds"
    );

    let rec2 = saved(&fx, &chat);
    let msgs2 = rec2["messages"].as_array().unwrap();
    let result = msgs2
        .iter()
        .find(|m| m["role"] == "toolResult" && m["toolCallId"] == "call_p1")
        .expect("answer record persisted");
    let details = &result["details"];
    assert_eq!(details["kind"], "plugin-question");
    assert_eq!(details["questionId"], question_id);
    assert_eq!(details["pluginId"], PLUGIN_ID);
    assert_eq!(details["typeId"], "fixture-q");
    assert_eq!(details["contractVersion"], 1);
    assert_eq!(details["answer"], "because four");
    assert_eq!(details["grading"], json!({"result": {"score": 1}}));
    assert_eq!(details["thinking"], "");
    assert!(details["answeredAt"]
        .as_str()
        .is_some_and(|s| s.ends_with('Z')));
    assert_eq!(result["lhQuestionOccurrence"], ann["occurrence"]);
    assert_eq!(result["toolName"], "fixture_probe");
    let text = result["content"][0]["text"].as_str().unwrap();
    let text_details: Value = serde_json::from_str(text).unwrap();
    assert_eq!(text_details["kind"], "plugin-question");
    assert_eq!(text_details["grading"], json!({"result": {"score": 1}}));
}

// parity: plugin-questions.ts:81-91 — disabling the plugin between
// pose and answer refuses the answer as unavailable (the TS
// `requireAuthority` → ChatInputError("Question unavailable")), and
// nothing is appended.
#[tokio::test]
async fn disable_between_pose_and_answer_refuses() {
    let fx = setup(vec![step(vec![tool_call(
        "call_p1",
        "fixture_probe",
        json!({"question": "Q?", "payload": {"prompt": "hi"}}),
    )])])
    .await;
    enable(&fx, PLUGIN_ID).await;
    let mut rx = fx.app.subscribe();
    let chat = fx.app.create_chat(false, "Teach me".into()).await.unwrap();
    assert_eq!(settled(&mut rx, &chat).await, None);
    let before = saved(&fx, &chat)["messages"].as_array().unwrap().len();

    fx.app.set_plugin_enabled(PLUGIN_ID, false).await.unwrap();
    let err = fx
        .app
        .answer_plugin_question(&chat, "call_p1", json!("late"), None, None)
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "Question unavailable");
    let after = saved(&fx, &chat);
    assert_eq!(after["messages"].as_array().unwrap().len(), before);
    assert!(after["messages"]
        .as_array()
        .unwrap()
        .iter()
        .all(|m| m["role"] != "toolResult"));
}

// parity: plugin-questions.ts:189-200 + :166-172 — dismissal writes
// the cancelled record (reason dismissed) and the turn continues.
#[tokio::test]
async fn dismiss_writes_cancellation_record() {
    let fx = setup(vec![
        step(vec![tool_call(
            "call_p1",
            "fixture_probe",
            json!({"question": "Q?", "payload": {"prompt": "hi"}}),
        )]),
        step(vec![json!({"type": "text", "text": "Moving on."})]),
    ])
    .await;
    enable(&fx, PLUGIN_ID).await;
    let mut rx = fx.app.subscribe();
    let chat = fx.app.create_chat(false, "Teach me".into()).await.unwrap();
    assert_eq!(settled(&mut rx, &chat).await, None);
    let rec = saved(&fx, &chat);
    let (_, ann) = annotation_for(rec["messages"].as_array().unwrap(), "call_p1");
    let question_id = ann["questionId"].as_str().unwrap().to_string();
    let occurrence = ann["occurrence"].clone();

    fx.app
        .dismiss_plugin_question(&chat, "call_p1")
        .await
        .unwrap();
    assert_eq!(settled(&mut rx, &chat).await, None);

    let rec2 = saved(&fx, &chat);
    let result = rec2["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "toolResult" && m["toolCallId"] == "call_p1")
        .expect("cancellation persisted");
    assert_eq!(result["details"]["kind"], "plugin-question-cancelled");
    assert_eq!(result["details"]["reason"], "dismissed");
    assert_eq!(result["details"]["questionId"], question_id);
    assert_eq!(result["details"]["occurrence"], occurrence);
    assert_eq!(
        result["content"][0]["text"],
        "The learner dismissed this question without submitting an answer."
    );
}

// parity: plugin-question-tools.ts:60-63 — teach poses need a live
// nodeId; a valid predict stamps the snapshot with variant teach.
#[tokio::test]
async fn teach_pose_stamps_annotation() {
    let fx = setup(vec![
        probe_done_script(),
        plan_script(),
        step(vec![tool_call(
            "call_t1",
            "fixture_teach",
            json!({"type": "predict", "nodeId": "add", "question": "What comes next?", "payload": {"prompt": "hi"}}),
        )]),
        step(vec![json!({"type": "text", "text": "Noted."})]),
    ])
    .await;
    enable(&fx, PLUGIN_ID).await;
    let mut rx = fx.app.subscribe();
    let chat = teacher_chat(&fx, &mut rx).await;
    fx.app.send_message(&chat, "quiz me".into()).await.unwrap();
    assert_eq!(settled(&mut rx, &chat).await, None);

    let rec = saved(&fx, &chat);
    let (_, ann) = annotation_for(rec["messages"].as_array().unwrap(), "call_t1");
    assert_eq!(ann["variant"], "teach");
    assert_eq!(ann["input"]["type"], "predict");
    assert_eq!(ann["input"]["nodeId"], "add");
    assert_eq!(ann["protocolVersion"], 2);

    // Dismiss it so the session is left settled-clean.
    fx.app
        .dismiss_plugin_question(&chat, "call_t1")
        .await
        .unwrap();
    assert_eq!(settled(&mut rx, &chat).await, None);
}

// parity: plugin-question-tools.ts:60-66 + tool-execute.ts:117-131 —
// a refinement failure returns the invalid-input error result, the
// failed call carries an attempt-only annotation, and a second
// valid pose in the same batch still stamps + ends the turn.
#[tokio::test]
async fn invalid_payload_errors_without_annotation_and_turn_continues() {
    let fx = setup(vec![step(vec![
        tool_call(
            "call_bad",
            "fixture_probe",
            json!({"question": "Bad?", "payload": {"prompt": "bad"}}),
        ),
        tool_call(
            "call_good",
            "fixture_probe",
            json!({"question": "Good?", "payload": {"prompt": "fine"}}),
        ),
    ])])
    .await;
    enable(&fx, PLUGIN_ID).await;
    let mut rx = fx.app.subscribe();
    let chat = fx.app.create_chat(false, "Teach me".into()).await.unwrap();
    assert_eq!(settled(&mut rx, &chat).await, None);

    let rec = saved(&fx, &chat);
    let messages = rec["messages"].as_array().unwrap();
    let error_result = messages
        .iter()
        .find(|m| m["role"] == "toolResult" && m["toolCallId"] == "call_bad")
        .expect("invalid result persisted");
    assert_eq!(error_result["isError"], true);
    assert_eq!(error_result["details"]["tool"], "fixture_probe");
    assert_eq!(
        error_result["details"]["problems"],
        json!(["bad prompt refused"])
    );
    assert_eq!(
        error_result["content"][0]["text"],
        "Invalid tool input for tool \"fixture_probe\":\n- bad prompt refused"
    );
    // The good pose's ack is dropped; the bad call is attempt-only.
    assert!(messages
        .iter()
        .all(|m| !(m["role"] == "toolResult" && m["toolCallId"] == "call_good")));
    let (_, bad_ann) = annotation_for(messages, "call_bad");
    assert!(
        bad_ann.get("questionId").is_none(),
        "attempt only: {bad_ann}"
    );
    assert!(bad_ann.get("occurrence").is_none());
    assert_eq!(bad_ann["protocolVersion"], 2);
    let (_, good_ann) = annotation_for(messages, "call_good");
    assert!(good_ann["questionId"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));

    fx.app
        .dismiss_plugin_question(&chat, "call_good")
        .await
        .unwrap();
}

// parity: plugin-problem-tools.ts:32-46 + core/plugin-problems.ts:
// 79-91 — practice pose persists the snapshot inside
// `details.pluginProblem` with the problemResult text.
#[tokio::test]
async fn problem_pose_persists_snapshot() {
    let args = json!({
        "statement": "Compute 2 + 2.",
        "mode": "recall",
        "modelSolution": "4",
        "payload": {"topic": "addition"},
    });
    let fx = setup(vec![step(vec![tool_call(
        "call_pr1",
        "fixture_problem",
        args.clone(),
    )])])
    .await;
    enable(&fx, PLUGIN_ID).await;
    let mut rx = fx.app.subscribe();
    let chat = fx
        .app
        .create_chat(true, "Practice sums".into())
        .await
        .unwrap();
    assert_eq!(settled(&mut rx, &chat).await, None);

    let rec = saved(&fx, &chat);
    let result = rec["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["toolCallId"] == "call_pr1")
        .expect("problem pose result persisted");
    assert_eq!(result["role"], "toolResult");
    assert_eq!(result["isError"], false);
    assert_eq!(
        result["content"][0]["text"],
        "Problem posed — the turn ends here; the learner's thinking traces and answer commits arrive as labeled messages."
    );
    let snapshot = &result["details"]["pluginProblem"];
    let mut keys: Vec<&str> = snapshot
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "contractVersion",
            "input",
            "label",
            "pluginId",
            "problemId",
            "problemSchema",
            "protocolVersion",
            "requiresProcessing",
            "requiresSubmissionRefinement",
            "submissionSchema",
            "typeId",
        ]
    );
    assert_eq!(snapshot["protocolVersion"], 1);
    assert_eq!(snapshot["pluginId"], PLUGIN_ID);
    assert_eq!(snapshot["typeId"], "fixture-p");
    assert_eq!(snapshot["label"], "Fixture problem");
    assert_eq!(snapshot["contractVersion"], 1);
    assert_eq!(snapshot["input"], args);
    assert_eq!(snapshot["requiresSubmissionRefinement"], false);
    assert_eq!(snapshot["requiresProcessing"], true);
    assert!(snapshot["problemId"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));
    assert!(snapshot["problemSchema"].is_object());
    assert!(snapshot["submissionSchema"].is_object());
}
