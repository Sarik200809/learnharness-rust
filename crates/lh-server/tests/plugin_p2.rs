//! Batch P2a: plugin workers full semantics, the plugin agents
//! service, background-tool job linkage + recovery, and the schema
//! substrate. Parity: learnharness/src/agent/plugin-workers.ts,
//! src/agent/plugin-agents.ts, src/core/plugin-agents.ts,
//! src/core/plugin-questions.ts:299-385, src/core/plugin-validation.ts,
//! src/server/plugin-background-tools.ts, src/store/plugin-task-records.ts
//! — spec 05 §2.4-2.5. Temp dirs only; faux provider; no network.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lh_core::chat::ChatRecord;
use lh_core::ids::now_iso;
use lh_core::jobs::{CreateJobInit, PluginJobMetadata};
use lh_pi_client::SidecarConfig;
use lh_pi_protocol::{FauxScript, FauxStep, ModelSpec, ToolDecl, ToolResult};
use lh_server::jobs::{WakeRunner, WakeStatus};
use lh_server::plugin_agents::{AgentService, AgentToolDef, PluginAgentDef};
use lh_server::*;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

// ─── fixture ────────────────────────────────────────────────────────────────

struct Fixture {
    app: App,
    #[allow(dead_code)]
    dir: tempfile::TempDir,
    data_dir: PathBuf,
}

async fn setup() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let config = AppConfig {
        data_dir: data_dir.clone(),
        auth_file: dir.path().join("auth.json"),
        sidecar: SidecarConfig::discover(),
        faux_scripts: Some(Arc::new(Mutex::new(VecDeque::<FauxScript>::new()))),
        job_faux_scripts: Some(Arc::new(Mutex::new(HashMap::new()))),
        enable_compaction: true,
        enable_extraction: true,
        prepare_stages: None,
    };
    let app = App::start(config).await.expect("start");
    Fixture { app, dir, data_dir }
}

fn seed_chat(data_dir: &Path, id: &str) {
    let record = ChatRecord::new(id.to_string(), "P2 chat".to_string(), now_iso());
    lh_store::ChatStore::new(data_dir).save(&record).unwrap();
}

async fn wait_until<F: Fn() -> bool>(what: &str, pred: F) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while std::time::Instant::now() < deadline {
        if pred() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

fn script_queue(scripts: Vec<FauxScript>) -> Arc<Mutex<VecDeque<FauxScript>>> {
    Arc::new(Mutex::new(VecDeque::from(scripts)))
}

fn queue_resolver(queue: Arc<Mutex<VecDeque<FauxScript>>>) -> EngineResolverOverride {
    Arc::new(move |spec: &PluginModelSpec| {
        let script = queue.lock().unwrap().pop_front().unwrap_or_default();
        Some(ModelSpec {
            provider: "faux".to_string(),
            id: spec.id.clone(),
            thinking_level: spec.thinking_level.clone(),
            faux: Some(script),
            custom_provider: None,
        })
    })
}

fn tool_call_step(id: &str, name: &str, arguments: Value) -> FauxScript {
    FauxScript {
        steps: vec![FauxStep {
            content: vec![json!({
                "type": "toolCall",
                "id": id,
                "name": name,
                "arguments": arguments,
            })],
            ..Default::default()
        }],
    }
}

fn text_step(text: &str) -> FauxScript {
    FauxScript {
        steps: vec![FauxStep {
            content: vec![json!({"type": "text", "text": text})],
            ..Default::default()
        }],
    }
}

fn faux_model() -> PluginModelSpec {
    PluginModelSpec::new("faux", "faux")
}

fn worker_options(request_id: &str) -> WorkerStartOptions {
    WorkerStartOptions {
        request_id: request_id.to_string(),
        input: json!({"x": 1}),
        prompt: "do it".to_string(),
        model: faux_model(),
        purpose: "background".to_string(),
        max_turns: None,
        options: None,
        timeout_ms: None,
    }
}

async fn direct_registry(fx: &Fixture) -> Arc<WorkerRegistry> {
    let data_dir = fx.data_dir.join("core-plugin-data/faux-plugin");
    WorkerRegistry::new(
        fx.app.clone(),
        "faux-plugin",
        data_dir,
        CancellationToken::new(),
    )
    .expect("registry")
}

// ─── workers: timeout ───────────────────────────────────────────────────────

#[tokio::test]
async fn worker_timeout_terminal_record() {
    let fx = setup().await;
    let workers = direct_registry(&fx).await;
    workers.set_engine_resolver_override(Some(queue_resolver(script_queue(vec![tool_call_step(
        "c_slow",
        "slow",
        json!({}),
    )]))));
    let slow_execute: lh_agent::PluginToolExecute = Arc::new(|_id, _args| {
        Box::pin(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            ToolResult::text("slow done")
        })
    });
    workers
        .register_def(WorkerDef {
            id: "slow-worker".to_string(),
            instructions: "Call slow.".to_string(),
            result_schema: Some(json!({"type": "object"})),
            tools: vec![WorkerToolDef {
                decl: ToolDecl {
                    name: "slow".to_string(),
                    label: "slow".to_string(),
                    description: "Sleeps.".to_string(),
                    parameters: json!({"type": "object", "properties": {}}),
                    execution_mode: None,
                },
                execute: slow_execute,
            }],
            validate: None,
        })
        .expect("register");

    let mut options = worker_options("req-timeout");
    options.timeout_ms = Some(200);
    let queued = workers.start("slow-worker", options).expect("start");
    let task_id = queued["id"].as_str().expect("task id").to_string();
    // Activity projection: metadata-only live row while running.
    let mut saw_activity = false;
    for _ in 0..30 {
        if workers
            .worker_activity()
            .iter()
            .any(|row| row.task_id == task_id && row.definition_id == "slow-worker")
        {
            saw_activity = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(saw_activity, "queued/running activity row must project");
    let outcome = tokio::time::timeout(Duration::from_secs(20), workers.wait(&task_id))
        .await
        .expect("wait within deadline")
        .expect("wait outcome");
    assert_eq!(outcome["status"], "failed");
    assert_eq!(outcome["error"]["code"], "timeout");
    assert_eq!(outcome["error"]["message"], "Worker task timed out");

    // Terminal record bytes: tab-indented, no trailing newline, failed/timeout.
    let task_file = fx
        .data_dir
        .join("core-plugin-data/faux-plugin/tasks")
        .join(format!("{task_id}.json"));
    let bytes = std::fs::read(&task_file).expect("task record on disk");
    assert!(bytes.starts_with(b"{\n\t"), "tab-indented record");
    assert!(!bytes.ends_with(b"\n"), "no trailing newline");
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.contains("\"status\": \"failed\""), "{text}");
    assert!(text.contains("\"code\": \"timeout\""), "{text}");
}

// ─── workers: poisoned acceptance storage ───────────────────────────────────

#[cfg(unix)]
#[tokio::test]
async fn worker_acceptance_storage_failure_latches() {
    use std::os::unix::fs::PermissionsExt;
    let fx = setup().await;
    let workers = direct_registry(&fx).await;
    workers
        .register_def(WorkerDef {
            id: "echo-worker".to_string(),
            instructions: "Echo.".to_string(),
            result_schema: Some(json!({"type": "object"})),
            tools: vec![],
            validate: None,
        })
        .expect("register");
    // Readonly tasks dir: the acceptance save fails; the service
    // latches and every later start fails with the same storage_error
    // (agent/plugin-workers.ts:271-274).
    let tasks_dir = fx.data_dir.join("core-plugin-data/faux-plugin/tasks");
    std::fs::create_dir_all(&tasks_dir).unwrap();
    std::fs::set_permissions(&tasks_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let first = workers
        .start("echo-worker", worker_options("req-poison"))
        .expect_err("acceptance fails");
    let second = workers
        .start("echo-worker", worker_options("req-poison-2"))
        .expect_err("latched");
    std::fs::set_permissions(&tasks_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        first.starts_with("Plugin task acceptance storage failed:"),
        "{first}"
    );
    assert_eq!(first, second, "acceptance error latches verbatim");
}

// ─── workers: maxTurns / no_result / schema feedback ────────────────────────

#[tokio::test]
async fn worker_max_turns_then_no_result() {
    let fx = setup().await;
    let workers = direct_registry(&fx).await;
    // Three loop-tool turns scripted; maxTurns=2 must stop at 2.
    let loop_script = FauxScript {
        steps: vec![
            FauxStep {
                content: vec![
                    json!({"type": "toolCall", "id": "c1", "name": "loop", "arguments": {}}),
                ],
                ..Default::default()
            },
            FauxStep {
                content: vec![
                    json!({"type": "toolCall", "id": "c2", "name": "loop", "arguments": {}}),
                ],
                ..Default::default()
            },
            FauxStep {
                content: vec![
                    json!({"type": "toolCall", "id": "c3", "name": "loop", "arguments": {}}),
                ],
                ..Default::default()
            },
        ],
    };
    workers.set_engine_resolver_override(Some(queue_resolver(script_queue(vec![
        loop_script,
        text_step("just talking"),
    ]))));
    let loop_execute: lh_agent::PluginToolExecute =
        Arc::new(|_id, _args| Box::pin(async move { ToolResult::text("again") }));
    workers
        .register_def(WorkerDef {
            id: "loop-worker".to_string(),
            instructions: "Loop.".to_string(),
            result_schema: Some(json!({"type": "object"})),
            tools: vec![WorkerToolDef {
                decl: ToolDecl {
                    name: "loop".to_string(),
                    label: "loop".to_string(),
                    description: "Loop again.".to_string(),
                    parameters: json!({"type": "object", "properties": {}}),
                    execution_mode: None,
                },
                execute: loop_execute,
            }],
            validate: None,
        })
        .expect("register");

    let mut options = worker_options("req-max");
    options.max_turns = Some(2);
    let queued = workers.start("loop-worker", options).expect("start max");
    let task_id = queued["id"].as_str().expect("task id").to_string();
    let outcome = tokio::time::timeout(Duration::from_secs(20), workers.wait(&task_id))
        .await
        .expect("wait")
        .expect("outcome");
    assert_eq!(outcome["status"], "failed");
    assert_eq!(outcome["error"]["code"], "max_turns");
    let record = workers.get(&task_id).expect("get");
    assert_eq!(record["turns"], json!(2));

    // A text-only finish without submit is no_result.
    let queued = workers
        .start("loop-worker", worker_options("req-noresult"))
        .expect("start no-result");
    let task_id = queued["id"].as_str().expect("task id").to_string();
    let outcome = tokio::time::timeout(Duration::from_secs(20), workers.wait(&task_id))
        .await
        .expect("wait")
        .expect("outcome");
    assert_eq!(outcome["status"], "failed");
    assert_eq!(outcome["error"]["code"], "no_result");
    assert_eq!(
        outcome["error"]["message"],
        "Worker finished without submitting a result"
    );
}

#[tokio::test]
async fn worker_schema_feedback_then_corrected_submit() {
    let fx = setup().await;
    let workers = direct_registry(&fx).await;
    // Step 1 submits an invalid result (echo must be an integer);
    // step 2 corrects it. The invalid submit must come back as an
    // error tool result, not a terminal failure.
    let script = FauxScript {
        steps: vec![
            FauxStep {
                content: vec![json!({
                    "type": "toolCall", "id": "c_bad", "name": "submit_result",
                    "arguments": {"result": {"echo": "no"}},
                })],
                ..Default::default()
            },
            FauxStep {
                content: vec![json!({
                    "type": "toolCall", "id": "c_good", "name": "submit_result",
                    "arguments": {"result": {"echo": 7}},
                })],
                ..Default::default()
            },
        ],
    };
    workers.set_engine_resolver_override(Some(queue_resolver(script_queue(vec![script]))));
    workers
        .register_def(WorkerDef {
            id: "echo-worker".to_string(),
            instructions: "Echo.".to_string(),
            result_schema: Some(json!({
                "type": "object",
                "required": ["echo"],
                "properties": {"echo": {"type": "integer"}},
                "additionalProperties": false,
            })),
            tools: vec![],
            validate: None,
        })
        .expect("register");

    let queued = workers
        .start("echo-worker", worker_options("req-schema"))
        .expect("start");
    let task_id = queued["id"].as_str().expect("task id").to_string();
    let outcome = tokio::time::timeout(Duration::from_secs(20), workers.wait(&task_id))
        .await
        .expect("wait")
        .expect("outcome");
    assert_eq!(outcome["status"], "succeeded");
    assert_eq!(outcome["result"], json!({"echo": 7}));
    // The rejected submit is preserved as an error tool result.
    let record = workers.get(&task_id).expect("get");
    let messages = record["messages"].as_array().expect("messages");
    let bad_result = messages
        .iter()
        .find(|m| m.get("toolCallId").and_then(Value::as_str) == Some("c_bad"));
    match bad_result {
        Some(result) => assert_eq!(result["isError"], json!(true)),
        None => panic!("rejected submit tool result must be recorded: {messages:?}"),
    }
}

// ─── agents service ─────────────────────────────────────────────────────────

struct AskerFixture {
    // Held to keep the tempdir (and the App's data) alive.
    #[allow(dead_code)]
    fx: Fixture,
    service: Arc<AgentService>,
    #[allow(dead_code)]
    data_dir: PathBuf,
}

async fn agents_setup(scripts: Vec<FauxScript>) -> AskerFixture {
    let fx = setup().await;
    let data_dir = fx.data_dir.join("core-plugin-data/faux-plugin");
    let service = AgentService::new(
        fx.app.clone(),
        "faux-plugin",
        data_dir.clone(),
        CancellationToken::new(),
    )
    .expect("agents service");
    service.set_engine_resolver_override(Some(queue_resolver(script_queue(scripts))));
    service
        .register_def(PluginAgentDef {
            id: "asker".to_string(),
            instructions: "Ask, then conclude.".to_string(),
            model: faux_model(),
            tools: vec![AgentToolDef::input(
                "ask_name",
                "Ask for a name.",
                json!({
                    "type": "object",
                    "required": ["prompt"],
                    "properties": {"prompt": {"type": "string"}},
                }),
                Some(json!({"type": "string"})),
            )],
            max_turns: None,
        })
        .expect("register asker");
    AskerFixture {
        fx,
        service,
        data_dir,
    }
}

#[tokio::test]
async fn agent_input_pause_answer_resume_and_blocks() {
    let ask = agents_setup(vec![
        tool_call_step("call_ask", "ask_name", json!({"prompt": "Your name?"})),
        text_step("Hello, Ada."),
    ])
    .await;
    let created = ask.service.create("asker").expect("create");
    let id = created["id"].as_str().expect("id").to_string();
    assert_eq!(created["status"], "idle");
    assert_eq!(created["messages"], json!([]));

    let accepted = ask
        .service
        .send(&id, "Say hello", "req-send-1", Some("user"))
        .expect("send");
    assert_eq!(accepted["status"], "running");

    // Run pauses at the input tool: status waiting, one pending entry.
    let service = ask.service.clone();
    let id_wait = id.clone();
    wait_until("agent waiting with pending input", move || {
        service
            .get(&id_wait)
            .ok()
            .and_then(|s| {
                (s["status"] == "waiting").then(|| {
                    s["pending"]
                        .as_array()
                        .map(|p| p.len() == 1)
                        .unwrap_or(false)
                })
            })
            .is_some()
    })
    .await;
    let snapshot = ask.service.get(&id).expect("get");
    assert_eq!(snapshot["pending"][0]["toolCallId"], "call_ask");
    assert_eq!(snapshot["pending"][0]["toolName"], "ask_name");
    assert_eq!(snapshot["pending"][0]["input"]["prompt"], "Your name?");

    // Send while pending is blocked with the TS error.
    let err = ask
        .service
        .send(&id, "more", "req-send-2", Some("user"))
        .expect_err("send blocked");
    assert_eq!(
        err,
        "External inputs are pending; answer all pending calls before sending"
    );

    // Wrong-typed answer refuses against the tool's resultSchema.
    let err = ask
        .service
        .answer(&id, "call_ask", &json!(42), "req-answer-bad", Some("user"))
        .expect_err("bad answer type");
    assert_eq!(err, "Invalid answer for ask_name");

    // Correct answer resumes the run to completion.
    let answered = ask
        .service
        .answer(&id, "call_ask", &json!("Ada"), "req-answer-1", Some("user"))
        .expect("answer");
    assert_eq!(answered["status"], "running");
    assert_eq!(answered["pending"], json!([]));

    // Idempotent retry of the same answer requestId returns state.
    let again = ask
        .service
        .answer(&id, "call_ask", &json!("Ada"), "req-answer-1", Some("user"))
        .expect("answer retry");
    assert_eq!(again["pending"], json!([]));

    let service = ask.service.clone();
    let id_wait = id.clone();
    wait_until("agent idle after resume", move || {
        service
            .get(&id_wait)
            .ok()
            .is_some_and(|s| s["status"] == "idle")
    })
    .await;

    // History order: user, assistant(call), toolResult(answer), assistant.
    let snapshot = ask.service.get(&id).expect("get final");
    let messages = snapshot["messages"].as_array().expect("messages").clone();
    let roles: Vec<&str> = messages
        .iter()
        .map(|m| m["role"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(roles, vec!["user", "assistant", "toolResult", "assistant"]);
    let tool_result = &messages[2];
    assert_eq!(tool_result["toolCallId"], "call_ask");
    assert_eq!(tool_result["toolName"], "ask_name");
    assert_eq!(tool_result["details"], json!("Ada"));
    assert_eq!(tool_result["content"][0]["text"], "\"Ada\"");
    assert_eq!(tool_result["isError"], json!(false));

    // run() with the last message an assistant has nothing runnable.
    let err = ask
        .service
        .run_session(&id, "req-run-1", Some("background"))
        .expect_err("nothing runnable");
    assert!(err.starts_with("No runnable persisted input"), "{err}");

    ask.service.dispose().await.expect("dispose");
}

#[tokio::test]
async fn agent_restart_interrupt_and_unsafe_history() {
    let fx = setup().await;
    let data_dir = fx.data_dir.join("core-plugin-data/faux-plugin");
    let agents_dir = data_dir.join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    let now = now_iso();
    let record = |id: &str, status: &str, messages: Value| {
        json!({
            "version": 1,
            "id": id,
            "definitionId": "asker",
            "createdAt": now,
            "updatedAt": now,
            "messages": messages,
            "pending": [],
            "status": status,
            "acceptedInputs": [],
        })
    };
    std::fs::write(
        agents_dir.join("agent_running.json"),
        serde_json::to_string_pretty(&record("agent_running", "running", json!([]))).unwrap(),
    )
    .unwrap();
    // Incomplete tool batch with no later user boundary: unsafe to resume.
    let incomplete = json!([
        {"role": "user", "content": "hi", "timestamp": 1},
        {
            "role": "assistant",
            "content": [{"type": "toolCall", "id": "cx", "name": "ask_name", "arguments": {}}],
            "timestamp": 2,
        },
    ]);
    std::fs::write(
        agents_dir.join("agent_stuck.json"),
        serde_json::to_string_pretty(&record("agent_stuck", "idle", incomplete)).unwrap(),
    )
    .unwrap();

    let service = AgentService::new(
        fx.app.clone(),
        "faux-plugin",
        data_dir.clone(),
        CancellationToken::new(),
    )
    .expect("service loads");
    let interrupted = service.get("agent_running").expect("get running");
    assert_eq!(interrupted["status"], "interrupted");
    assert_eq!(
        interrupted["error"],
        "Run interrupted by restart; tools were not replayed"
    );

    service
        .register_def(PluginAgentDef {
            id: "asker".to_string(),
            instructions: "Ask.".to_string(),
            model: faux_model(),
            tools: vec![],
            max_turns: None,
        })
        .expect("register");
    let err = service
        .run_session("agent_stuck", "req-run-stuck", Some("background"))
        .expect_err("unsafe batch refuses");
    assert_eq!(
        err,
        "Unresolved tool calls: unsafe to resume; use .send(id, explicitPrompt, {requestId, purpose:'background'}) to establish a new task context"
    );
    service.dispose().await.expect("dispose");
}

// ─── background tools ───────────────────────────────────────────────────────

#[derive(Default)]
struct CountingWake {
    steers: Arc<Mutex<Vec<Value>>>,
}

#[async_trait::async_trait]
impl WakeRunner for CountingWake {
    async fn run_wake(&self, _app: App, _chat_id: &str, steers: Vec<Value>) -> WakeStatus {
        self.steers.lock().unwrap().extend(steers);
        WakeStatus::Accepted
    }
}

fn bg_executor(
    fx: &Fixture,
    workers: Arc<WorkerRegistry>,
    prepare_counter: Arc<AtomicUsize>,
    format_mode: fn(&Value) -> Result<BackgroundPresentation, String>,
) -> Arc<BackgroundToolExecutor> {
    Arc::new(BackgroundToolExecutor::new(
        fx.app.clone(),
        workers,
        BackgroundToolDef {
            plugin_id: "faux-plugin".to_string(),
            tool_name: "bg_tool".to_string(),
            worker_id: "bg-worker".to_string(),
            label: Some("BG tool".to_string()),
            decl: ToolDecl {
                name: "bg_tool".to_string(),
                label: "BG tool".to_string(),
                description: "Background work.".to_string(),
                parameters: json!({
                    "type": "object",
                    "required": ["q"],
                    "properties": {"q": {"type": "integer"}},
                }),
                execution_mode: None,
            },
            prepare: Arc::new(move |input: Value| {
                prepare_counter.fetch_add(1, Ordering::SeqCst);
                Ok(WorkerStartOptions {
                    request_id: "host-overwritten".to_string(),
                    input,
                    prompt: "work".to_string(),
                    model: faux_model(),
                    purpose: "user".to_string(),
                    max_turns: None,
                    options: None,
                    timeout_ms: None,
                })
            }),
            format: Arc::new(format_mode),
        },
        CancellationToken::new(),
        Arc::new(|| true),
    ))
}

fn register_bg_worker(workers: &Arc<WorkerRegistry>) {
    workers
        .register_def(WorkerDef {
            id: "bg-worker".to_string(),
            instructions: "Compute.".to_string(),
            result_schema: Some(json!({"type": "object"})),
            tools: vec![],
            validate: None,
        })
        .expect("register bg worker");
}

fn submit_script(result: Value) -> FauxScript {
    tool_call_step("c_submit", "submit_result", json!({"result": result}))
}

#[tokio::test]
async fn background_tool_ack_linkage_format_and_format_error() {
    let fx = setup().await;
    seed_chat(&fx.data_dir, "chat_bg");
    let wake = Arc::new(CountingWake::default());
    fx.app.set_wake_runner(Some(wake.clone()));

    let workers = direct_registry(&fx).await;
    register_bg_worker(&workers);
    workers.set_engine_resolver_override(Some(queue_resolver(script_queue(vec![
        submit_script(json!({"answer": 42})),
        submit_script(json!({"answer": 43})),
    ]))));
    let prepare_counter = Arc::new(AtomicUsize::new(0));
    let executor = bg_executor(
        &fx,
        workers.clone(),
        prepare_counter.clone(),
        |outcome: &Value| {
            Ok(BackgroundPresentation {
                text: format!("formatted answer {}", outcome["result"]["answer"]),
                data: None,
            })
        },
    );

    let ack = executor
        .execute("chat_bg", "call_bg1", json!({"q": 1}))
        .await
        .expect("execute");
    assert!(!ack.is_error);
    assert_eq!(
        ack.content[0]["text"],
        "Dispatched bg_tool \u{2014} continue your turn. The result will arrive separately."
    );
    assert_eq!(ack.details["dispatched"], json!(true));
    let job_id = ack.details["jobId"].as_str().expect("job id").to_string();
    assert_eq!(prepare_counter.load(Ordering::SeqCst), 1);

    // Repeat execute for the same tool call acks the known job (no
    // second prepare, no second task).
    let ack2 = executor
        .execute("chat_bg", "call_bg1", json!({"q": 1}))
        .await
        .expect("execute repeat");
    assert_eq!(ack2.details["jobId"], json!(job_id));
    assert_eq!(prepare_counter.load(Ordering::SeqCst), 1);

    let store = lh_store::JobStore::new(&fx.data_dir);
    let job = store.get_job(&job_id).expect("job record");
    assert_eq!(job.kind(), "plugin");
    let meta = job.plugin().expect("plugin meta");
    assert_eq!(meta.plugin_id, "faux-plugin");
    assert_eq!(meta.tool_name, "bg_tool");
    assert_eq!(meta.worker_id, "bg-worker");
    assert_eq!(
        meta.request_id,
        lh_server::plugin_host::background_request_id("chat_bg", "call_bg1")
    );
    assert!(meta.task_id.is_some());

    // Task settles → job done with formatted result persisted BEFORE
    // delivery; delivery pending until the wake steer lands.
    let store2 = lh_store::JobStore::new(&fx.data_dir);
    let job_id_wait = job_id.clone();
    wait_until("bg job done with formatted text", move || {
        store2.get_job(&job_id_wait).is_some_and(|j| {
            j.status() == "done"
                && j.result()
                    .is_some_and(|r| r["text"] == json!("formatted answer 42"))
        })
    })
    .await;
    let job = store.get_job(&job_id).expect("job done");
    assert_eq!(job.status(), "done");
    assert_eq!(job.result().unwrap()["outcome"]["status"], "succeeded");
    assert_eq!(
        job.result().unwrap()["outcome"]["result"]["answer"],
        json!(42)
    );

    let wake_steers = wake.clone();
    let job_id_wait = job_id.clone();
    wait_until("wake runner received bg steer", move || {
        wake_steers.steers.lock().unwrap().iter().any(|s| {
            s.get("details")
                .and_then(|d| d.get("jobId"))
                .and_then(Value::as_str)
                == Some(job_id_wait.as_str())
        })
    })
    .await;

    // Format failure: outcome unchanged, formatError recorded.
    let failing = bg_executor(
        &fx,
        workers.clone(),
        prepare_counter.clone(),
        |_outcome: &Value| Err("format boom".to_string()),
    );
    let ack = failing
        .execute("chat_bg", "call_bg2", json!({"q": 2}))
        .await
        .expect("execute format-fail");
    let job_id2 = ack.details["jobId"].as_str().expect("job id 2").to_string();
    let store3 = lh_store::JobStore::new(&fx.data_dir);
    let job_id_wait = job_id2.clone();
    wait_until("formatError persisted", move || {
        store3.get_job(&job_id_wait).is_some_and(|j| {
            j.result()
                .is_some_and(|r| r["formatError"] == json!("format boom"))
        })
    })
    .await;
    let job2 = store.get_job(&job_id2).expect("job2");
    assert_eq!(job2.status(), "done");
    let result = job2.result().expect("result2");
    assert_eq!(result["formatError"], "format boom");
    assert_eq!(result["outcome"]["status"], "succeeded");
    assert_eq!(result["outcome"]["result"]["answer"], json!(43));
    assert!(
        result["text"]
            .as_str()
            .unwrap_or_default()
            .contains("completed successfully"),
        "fallback text retained: {result}"
    );
}

// ─── background recovery ────────────────────────────────────────────────────

fn seed_task_record(
    fx: &Fixture,
    plugin_id: &str,
    task_id: &str,
    request_id: &str,
    status: &str,
    result: Option<Value>,
) {
    let dir = fx
        .data_dir
        .join("plugins")
        .join(plugin_id)
        .join("data")
        .join("tasks");
    std::fs::create_dir_all(&dir).unwrap();
    let now = now_iso();
    let mut record = json!({
        "version": 1,
        "id": task_id,
        "definitionId": "bg-worker",
        "requestId": request_id,
        "input": {"q": 9},
        "prompt": "work",
        "model": {"provider": "faux", "id": "faux"},
        "purpose": "background",
        "createdAt": now,
        "updatedAt": now,
        "status": status,
        "messages": [{"role": "user", "content": "work", "timestamp": 1}],
        "turns": 0,
    });
    if let Some(result) = result {
        record["result"] = result;
        record["completedAt"] = json!(now);
    }
    std::fs::write(
        dir.join(format!("{task_id}.json")),
        serde_json::to_string_pretty(&record).unwrap(),
    )
    .unwrap();
}

fn seed_plugin_job(
    fx: &Fixture,
    chat_id: &str,
    tool_call_id: &str,
    task_id: Option<&str>,
) -> String {
    let request_id = lh_server::plugin_host::background_request_id(chat_id, tool_call_id);
    let job = lh_store::JobStore::new(&fx.data_dir)
        .create_job(CreateJobInit {
            kind: "plugin".to_string(),
            chat_id: chat_id.to_string(),
            tool_call_id: tool_call_id.to_string(),
            input: Some(json!({"q": 9})),
            activity: None,
            plugin: Some(PluginJobMetadata {
                plugin_id: "faux-plugin".to_string(),
                tool_name: "bg_tool".to_string(),
                worker_id: "bg-worker".to_string(),
                request_id,
                task_id: task_id.map(str::to_string),
                input: Some(json!({"q": 9})),
                label: Some("BG tool".to_string()),
                extra: Default::default(),
            }),
        })
        .expect("seed job");
    job.id().to_string()
}

#[tokio::test]
async fn background_recovery_terminal_task_restores_without_prepare() {
    let fx = setup().await;
    seed_chat(&fx.data_dir, "chat_rec");
    let wake = Arc::new(CountingWake::default());
    fx.app.set_wake_runner(Some(wake.clone()));

    // An executor exists for this plugin with a counting prepare —
    // recovery must never call it.
    let workers = direct_registry(&fx).await;
    register_bg_worker(&workers);
    let prepare_counter = Arc::new(AtomicUsize::new(0));
    let _executor = bg_executor(&fx, workers, prepare_counter.clone(), |outcome: &Value| {
        Ok(BackgroundPresentation {
            text: format!("must not format on recovery: {outcome}"),
            data: None,
        })
    });

    let request_id = lh_server::plugin_host::background_request_id("chat_rec", "call_rec");
    seed_task_record(
        &fx,
        "faux-plugin",
        "task_rec1",
        &request_id,
        "succeeded",
        Some(json!({"answer": 9})),
    );
    let job_id = seed_plugin_job(&fx, "chat_rec", "call_rec", Some("task_rec1"));

    // list_jobs drives the recovery sweep.
    let _ = fx.app.list_jobs("chat_rec");
    let store = lh_store::JobStore::new(&fx.data_dir);
    let store2 = lh_store::JobStore::new(&fx.data_dir);
    let job_id_wait = job_id.clone();
    wait_until("recovered job done", move || {
        store2
            .get_job(&job_id_wait)
            .is_some_and(|j| j.status() == "done")
    })
    .await;
    let job = store.get_job(&job_id).expect("recovered job");
    assert_eq!(job.status(), "done");
    let result = job.result().expect("recovered result");
    // Fallback text (format NEVER re-ran on recovery).
    assert!(
        result["text"]
            .as_str()
            .unwrap_or_default()
            .contains("completed successfully"),
        "{result}"
    );
    assert_eq!(result["outcome"]["result"]["answer"], json!(9));
    assert_eq!(prepare_counter.load(Ordering::SeqCst), 0);
    let wake_steers = wake.clone();
    let job_id_wait = job_id.clone();
    wait_until("recovery steer delivered to wake", move || {
        wake_steers.steers.lock().unwrap().iter().any(|s| {
            s.get("details")
                .and_then(|d| d.get("jobId"))
                .and_then(Value::as_str)
                == Some(job_id_wait.as_str())
        })
    })
    .await;
}

#[tokio::test]
async fn background_recovery_missing_task_failure_notice() {
    let fx = setup().await;
    seed_chat(&fx.data_dir, "chat_missing");
    let wake = Arc::new(CountingWake::default());
    fx.app.set_wake_runner(Some(wake.clone()));

    let job_id = seed_plugin_job(&fx, "chat_missing", "call_missing", Some("task_gone1"));
    let _ = fx.app.list_jobs("chat_missing");

    let store = lh_store::JobStore::new(&fx.data_dir);
    let job = store.get_job(&job_id).expect("job");
    assert_eq!(job.status(), "error");
    let error = job.error().expect("error text");
    assert_eq!(
        error,
        "Plugin job recovery failed: Canonical worker task is missing; no task was replayed"
    );
    assert_eq!(job.activity(), "delivery failed");
    let delivery = job.delivery().expect("delivery");
    assert_eq!(delivery.kind, lh_core::jobs::DeliveryKind::Failure);
    assert_eq!(delivery.status, lh_core::jobs::DeliveryStatus::Pending);

    let wake_steers = wake.clone();
    let job_id_wait = job_id.clone();
    wait_until("failure steer reached wake runner", move || {
        wake_steers.steers.lock().unwrap().iter().any(|s| {
            s.get("details")
                .and_then(|d| d.get("jobId"))
                .and_then(Value::as_str)
                == Some(job_id_wait.as_str())
        })
    })
    .await;
}
