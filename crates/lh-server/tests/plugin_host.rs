//! Plugin host skeleton (P1b): discovery/revision, enable lifecycle,
//! community gate, corrupt-state refusal, contributions snapshots,
//! learning/inference facades, and the worker submit_result loop.
//! Parity: learnharness/src/server/plugin-host.ts (discovery :165-190,
//! state :103-145, activate :447-457, handle :376-384, contributions
//! :607-712, setEnabled :552-579/:828-863, call :865-880),
//! src/server/plugin-learning.ts, src/server/plugin-inference.ts,
//! src/core/plugin-workers.ts + src/agent/plugin-workers.ts — spec 05
//! §2.1-2.4. Temp dirs only; no network, no real keys.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lh_agent::plugin_contributions::PluginToolContribution;
use lh_agent::AgentKind;
use lh_core::chat::ChatRecord;
use lh_core::ids::now_iso;
use lh_core::plugins::{PluginInfo, PluginStatus};
use lh_pi_client::SidecarConfig;
use lh_pi_protocol::{FauxScript, FauxStep, ModelSpec, ToolDecl, ToolResult};
use lh_server::*;
use serde_json::{json, Value};

// ─── faux native plugin fixture ─────────────────────────────────────────────

#[derive(Clone, Default)]
struct Captures {
    workers: Arc<Mutex<Option<Arc<WorkerRegistry>>>>,
    learning: Arc<Mutex<Option<Arc<LearningFacade>>>>,
    inference: Arc<Mutex<Option<Arc<InferenceFacade>>>>,
    agents: Arc<Mutex<Option<Arc<AgentsStub>>>>,
    cleaned: Arc<Mutex<Vec<String>>>,
}

struct FauxPlugin {
    id: String,
    tool_name: String,
    instruction: String,
    worker: bool,
    captures: Captures,
}

impl FauxPlugin {
    fn new(id: &str) -> Self {
        Self {
            id: id.to_string(),
            tool_name: "echo".to_string(),
            instruction: "Be neat.".to_string(),
            worker: false,
            captures: Captures::default(),
        }
    }

    fn bad_tool(id: &str) -> Self {
        let mut p = Self::new(id);
        p.tool_name = "quiz".to_string();
        p.instruction = "Bad instruction.".to_string();
        p
    }

    fn with_worker(mut self, enabled: bool) -> Self {
        self.worker = enabled;
        self
    }
}

impl NativePlugin for FauxPlugin {
    fn id(&self) -> &str {
        &self.id
    }

    fn activate(
        &self,
        ctx: PluginCtx,
    ) -> Pin<Box<dyn Future<Output = Result<CleanupFn, String>> + Send>> {
        let tool_name = self.tool_name.clone();
        let instruction = self.instruction.clone();
        let worker = self.worker;
        let captures = self.captures.clone();
        Box::pin(async move {
            *captures.workers.lock().unwrap() = Some(ctx.workers.clone());
            *captures.learning.lock().unwrap() = Some(ctx.learning.clone());
            *captures.inference.lock().unwrap() = Some(ctx.inference.clone());
            *captures.agents.lock().unwrap() = Some(ctx.agents.clone());
            ctx.register_instructions(&[AgentKind::Teacher], &instruction)?;
            let decl = ToolDecl {
                name: tool_name.clone(),
                label: tool_name.clone(),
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
            ctx.handle(
                "ping",
                Arc::new(|input: Value| Box::pin(async move { Ok(json!({"pong": input})) })),
            )?;
            let cleaned = captures.cleaned.clone();
            ctx.cleanup(Arc::new(move || {
                let cleaned = cleaned.clone();
                Box::pin(async move {
                    cleaned.lock().unwrap().push("cleanup".to_string());
                })
            }));
            if worker {
                ctx.workers.register_def(WorkerDef {
                    id: "echo-worker".to_string(),
                    instructions: "Echo the input as an integer.".to_string(),
                    result_schema: Some(json!({
                        "type": "object",
                        "required": ["echo"],
                        "properties": {"echo": {"type": "integer"}},
                        "additionalProperties": false,
                    })),
                    tools: vec![],
                    validate: Some(Arc::new(|v: &Value| {
                        if v.get("echo").is_some_and(Value::is_number) {
                            Ok(())
                        } else {
                            Err("echo must be a number".to_string())
                        }
                    })),
                })?;
            }
            Ok(noop_cleanup())
        })
    }
}

// ─── setup helpers ──────────────────────────────────────────────────────────

struct Fixture {
    app: App,
    #[allow(dead_code)]
    dir: tempfile::TempDir,
    data_dir: PathBuf,
    core_dir: PathBuf,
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
    std::fs::write(root.join("backend.cjs"), "// faux backend v1\n").unwrap();
}

fn write_community_package(data_dir: &Path, id: &str) {
    let dist = data_dir.join("plugins").join(id).join("dist");
    std::fs::create_dir_all(&dist).unwrap();
    std::fs::write(
        dist.join("manifest.json"),
        serde_json::to_string_pretty(&manifest_json(id)).unwrap(),
    )
    .unwrap();
    std::fs::write(dist.join("main.js"), "// faux frontend\n").unwrap();
    std::fs::write(dist.join("backend.cjs"), "// faux backend v1\n").unwrap();
}

async fn setup() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let core_dir = dir.path().join("core-plugins");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&core_dir).unwrap();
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
    let roots = HostRoots {
        core_dir: core_dir.clone(),
        community_dir: data_dir.join("plugins"),
        data_dir: data_dir.clone(),
        core_data_dir: data_dir.join("core-plugin-data"),
        app_version: "1.0.0".to_string(),
        core_ids: vec![
            "faux-core".to_string(),
            "faux-plugin".to_string(),
            "bad-tool".to_string(),
        ],
    };
    app.install_plugin_host(Arc::new(PluginHost::new(app.clone(), roots)));
    Fixture {
        app,
        dir,
        data_dir,
        core_dir,
    }
}

fn find<'a>(infos: &'a [PluginInfo], id: &str) -> &'a PluginInfo {
    infos.iter().find(|i| i.id == id).expect("plugin listed")
}

// parity: plugin-host.ts snapshot/discovery (:165-190,:472-522) — spec 05 §2.1
#[tokio::test]
async fn discovery_revision_conflicts_missing_entry_and_symlink() {
    let fx = setup().await;
    write_core_package(&fx.core_dir, "faux-core");
    write_community_package(&fx.data_dir, "cool-plugin");
    // Community folder colliding with a reserved Core id: skipped +
    // reported, files untouched.
    write_community_package(&fx.data_dir, "faux-core");
    // Missing declared entry file.
    let broken = fx.data_dir.join("plugins/broken-plugin/dist");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(
        broken.join("manifest.json"),
        serde_json::to_string_pretty(&manifest_json("broken-plugin")).unwrap(),
    )
    .unwrap();
    std::fs::write(broken.join("main.js"), "// only frontend\n").unwrap();
    // Symlinked package file (unix).
    #[cfg(unix)]
    {
        let linky = fx.data_dir.join("plugins/linky-plugin/dist");
        std::fs::create_dir_all(&linky).unwrap();
        std::fs::write(
            linky.join("manifest.json"),
            serde_json::to_string_pretty(&manifest_json("linky-plugin")).unwrap(),
        )
        .unwrap();
        std::fs::write(linky.join("main.js"), "// faux frontend\n").unwrap();
        std::fs::write(linky.join("backend.cjs"), "// faux backend v1\n").unwrap();
        std::os::unix::fs::symlink("/etc/hosts", linky.join("evil.js")).unwrap();
    }

    let infos = fx.app.list_plugins().await.expect("list");
    let core = find(&infos, "faux-core");
    assert_eq!(core.origin, lh_core::plugins::PluginOrigin::Core);
    assert_eq!(
        core.revision.len(),
        64,
        "sha256 revision: {}",
        core.revision
    );
    assert!(core.revision.bytes().all(|b| b.is_ascii_hexdigit()));
    // No native implementation registered in this test: discovered
    // and reported, never executed (P1b deviation).
    assert!(!core.enabled);
    assert!(core
        .error
        .as_deref()
        .is_some_and(|e| e.contains("not executable in this build")));

    let conflicts = fx.app.plugin_host().conflicts();
    assert!(
        conflicts
            .iter()
            .any(|c| c.id == "faux-core" && c.error.contains("reserved for a Core plugin")),
        "conflicts: {conflicts:?}"
    );
    assert_eq!(
        infos.iter().filter(|i| i.id == "faux-core").count(),
        1,
        "community faux-core is skipped, core one listed once"
    );

    let broken_info = find(&infos, "broken-plugin");
    assert_eq!(broken_info.status, PluginStatus::Error);
    assert_eq!(
        broken_info.error.as_deref(),
        Some("Missing plugin entry: backend.cjs")
    );

    #[cfg(unix)]
    {
        let linky_info = find(&infos, "linky-plugin");
        assert_eq!(linky_info.status, PluginStatus::Error);
        assert!(linky_info.error.as_deref().is_some_and(
            |e| e.contains("Symlinks are not allowed in plugin package files: evil.js")
        ));
    }

    // Revision is stable across rescans.
    let again = fx.app.list_plugins().await.expect("list again");
    assert_eq!(find(&again, "faux-core").revision, core.revision);
    assert_eq!(
        find(&again, "cool-plugin").revision,
        find(&infos, "cool-plugin").revision
    );
}

// parity: plugin-host.ts setEnabled/call (:828-880) — spec 05 §2.1, §2.2
#[tokio::test]
async fn enable_call_disable_and_restart_required() {
    let fx = setup().await;
    write_core_package(&fx.core_dir, "faux-plugin");
    let faux = FauxPlugin::new("faux-plugin");
    let captures = faux.captures.clone();
    fx.app.register_native_plugin(Arc::new(faux));

    let infos = fx.app.list_plugins().await.expect("list");
    assert!(
        !find(&infos, "faux-plugin").enabled,
        "new plugins start disabled"
    );

    let info = fx
        .app
        .set_plugin_enabled("faux-plugin", true)
        .await
        .expect("enable");
    assert!(info.enabled);
    assert_eq!(info.status, PluginStatus::Active);

    let pong = fx
        .app
        .call_plugin("faux-plugin", "ping", Some(json!({"x": 1})))
        .await
        .expect("ping");
    assert_eq!(pong, json!({"pong": {"x": 1}}));
    let pong_null = fx
        .app
        .call_plugin("faux-plugin", "ping", None)
        .await
        .expect("ping null");
    assert_eq!(pong_null, json!({"pong": null}));

    let err = fx
        .app
        .call_plugin("faux-plugin", "nope", None)
        .await
        .expect_err("unknown op");
    assert_eq!(err.status, 404);
    assert_eq!(err.message, "Unknown plugin operation: nope");
    let err = fx
        .app
        .call_plugin("faux-plugin", "bad op", None)
        .await
        .expect_err("bad op id");
    assert_eq!(err.status, 400);
    let err = fx
        .app
        .call_plugin("ghost-plugin", "ping", None)
        .await
        .expect_err("unknown plugin");
    assert_eq!(err.status, 404);
    assert_eq!(err.message, "Unknown plugin: ghost-plugin");

    let info = fx
        .app
        .set_plugin_enabled("faux-plugin", false)
        .await
        .expect("disable");
    assert!(!info.enabled);
    assert_eq!(info.status, PluginStatus::Disabled);
    assert!(
        captures
            .cleaned
            .lock()
            .unwrap()
            .contains(&"cleanup".to_string()),
        "ctx.cleanup ran on disable"
    );
    let err = fx
        .app
        .call_plugin("faux-plugin", "ping", None)
        .await
        .expect_err("disabled call");
    assert_eq!(err.status, 409);
    assert_eq!(err.message, "Plugin is disabled or unavailable");

    // Re-enable, then change the package on disk: restart required
    // and enabling the changed build is a 409.
    fx.app
        .set_plugin_enabled("faux-plugin", true)
        .await
        .expect("re-enable");
    std::fs::write(
        fx.core_dir.join("faux-plugin/backend.cjs"),
        "// faux backend v2\n",
    )
    .unwrap();
    let infos = fx.app.list_plugins().await.expect("list after change");
    let changed = find(&infos, "faux-plugin");
    assert_eq!(changed.restart_required, Some(true));
    assert!(changed
        .error
        .as_deref()
        .is_some_and(|e| e.contains("Restart required: plugin package changed")));
    let err = fx
        .app
        .set_plugin_enabled("faux-plugin", true)
        .await
        .expect_err("restart-required enable");
    assert_eq!(err.status, 409);
    assert!(err.message.contains("Restart required"));
}

// parity: plugin-host.ts community gate (:552-579,:839) — spec 05 §2.1
#[tokio::test]
async fn community_gate_blocks_and_off_fences() {
    let fx = setup().await;
    write_community_package(&fx.data_dir, "cool-plugin");
    fx.app
        .register_native_plugin(Arc::new(FauxPlugin::new("cool-plugin")));

    // communityEnabled defaults false: enabling is a 409.
    let err = fx
        .app
        .set_plugin_enabled("cool-plugin", true)
        .await
        .expect_err("community off");
    assert_eq!(err.status, 409);
    assert_eq!(err.message, "Community plugins are off.");

    fx.app
        .set_community_plugins_enabled(true)
        .await
        .expect("community on");
    assert!(fx.app.plugin_community_enabled());
    let info = fx
        .app
        .set_plugin_enabled("cool-plugin", true)
        .await
        .expect("enable community");
    assert_eq!(info.status, PluginStatus::Active);
    assert!(fx
        .app
        .call_plugin("cool-plugin", "ping", None)
        .await
        .is_ok());

    // Turning Community mode off fences the live plugin and persists.
    fx.app
        .set_community_plugins_enabled(false)
        .await
        .expect("community off");
    assert!(!fx.app.plugin_community_enabled());
    let err = fx
        .app
        .call_plugin("cool-plugin", "ping", None)
        .await
        .expect_err("fenced call");
    assert_eq!(err.status, 409);
    let state: Value = serde_json::from_str(
        &std::fs::read_to_string(fx.data_dir.join("plugins-state.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(state["communityEnabled"], json!(false));
    assert_eq!(
        state["enabled"]["cool-plugin"],
        json!(true),
        "explicit choice survives the mode toggle"
    );

    // Turning Community mode back on resumes the persisted-enabled
    // plugin without another explicit enable (resumeCommunity).
    fx.app
        .set_community_plugins_enabled(true)
        .await
        .expect("community back on");
    assert!(fx
        .app
        .call_plugin("cool-plugin", "ping", None)
        .await
        .is_ok());
}

// parity: plugin-host.ts readState (:117-137) — corrupt state is
// refused, never reset (bytes unchanged).
#[tokio::test]
async fn corrupt_state_file_refuses_and_is_preserved() {
    let fx = setup().await;
    write_core_package(&fx.core_dir, "faux-core");
    let state_file = fx.data_dir.join("plugins-state.json");
    std::fs::write(&state_file, "not json{").unwrap();
    let before = std::fs::read(&state_file).unwrap();
    let err = fx
        .app
        .list_plugins()
        .await
        .expect_err("corrupt state refuses");
    assert_eq!(err.status, 500);
    assert!(err.message.contains("plugins-state.json"), "{err}");
    assert_eq!(std::fs::read(&state_file).unwrap(), before, "never reset");
}

// parity: plugin-host.ts agentContributions (:607-712) — spec 05 §2.5
#[tokio::test]
async fn contributions_filter_reserved_drop_and_warning() {
    let fx = setup().await;
    write_core_package(&fx.core_dir, "faux-plugin");
    write_core_package(&fx.core_dir, "bad-tool");
    fx.app
        .register_native_plugin(Arc::new(FauxPlugin::new("faux-plugin")));
    fx.app
        .register_native_plugin(Arc::new(FauxPlugin::bad_tool("bad-tool")));
    fx.app
        .set_plugin_enabled("faux-plugin", true)
        .await
        .expect("enable faux");
    fx.app
        .set_plugin_enabled("bad-tool", true)
        .await
        .expect("enable bad");

    let reserved: HashSet<String> = ["quiz".to_string()].into_iter().collect();
    let snapshot = fx.app.plugin_contributions(AgentKind::Teacher, &reserved);
    assert_eq!(snapshot.instructions, vec!["Be neat.".to_string()]);
    let names: Vec<&str> = snapshot
        .tools
        .iter()
        .map(|t| t.decl.name.as_str())
        .collect();
    assert_eq!(names, vec!["echo"]);
    let infos = fx.app.list_plugins().await.expect("list");
    let bad = find(&infos, "bad-tool");
    assert!(bad.error.as_deref().is_some_and(
        |e| e.contains("Agent contributions (teacher): Plugin tool name collision: quiz")
    ));

    // The admitted echo tool executes through its contribution.
    let echo = &snapshot.tools[0];
    let result = (echo.execute)("call_1".to_string(), json!({"text": "hi"})).await;
    assert!(!result.is_error);
    assert_eq!(result.content[0]["text"], "hi");

    // Teacher-only registrations do not leak into other kinds.
    let prober = fx
        .app
        .plugin_contributions(AgentKind::Prober, &HashSet::new());
    assert!(prober.instructions.is_empty());
    assert!(prober.tools.is_empty());
    let practice = fx
        .app
        .plugin_contributions(AgentKind::Practice, &HashSet::new());
    assert!(practice.instructions.is_empty());
    assert!(practice.tools.is_empty());
}

// parity: plugin-learning.ts (:17-41) + plugin-inference.ts validation
// (:40-48) — spec 05 §2.4.
#[tokio::test]
async fn learning_and_inference_facades_and_agents_stub() {
    let fx = setup().await;
    write_core_package(&fx.core_dir, "faux-plugin");
    let faux = FauxPlugin::new("faux-plugin");
    let captures = faux.captures.clone();
    fx.app.register_native_plugin(Arc::new(faux));
    fx.app
        .set_plugin_enabled("faux-plugin", true)
        .await
        .expect("enable");

    // Seed one saved session; the facade reads fresh.
    let record = ChatRecord::new(
        "chat_facade".to_string(),
        "Facade chat".to_string(),
        now_iso(),
    );
    lh_store::ChatStore::new(&fx.data_dir)
        .save(&record)
        .unwrap();

    let learning = captures
        .learning
        .lock()
        .unwrap()
        .clone()
        .expect("learning captured");
    assert_eq!(learning.directory(), fx.data_dir);
    let sessions = learning.list_sessions().expect("sessions");
    assert!(sessions.iter().any(|s| s.id == "chat_facade"
        && s.title == "Facade chat"
        && s.kind == "teach"
        && !s.busy
        && !s.compacting));
    assert_eq!(
        learning.get_session("bad id!").expect_err("bad id"),
        "Invalid learning session id"
    );
    let got = learning
        .get_session("chat_facade")
        .expect("get")
        .expect("present");
    assert_eq!(got["id"], "chat_facade");
    assert!(learning
        .get_session("chat_missing")
        .expect("absent")
        .is_none());
    assert_eq!(
        learning
            .read_graph_file("bogus.json")
            .expect_err("unknown file"),
        "Unknown learning-data file"
    );
    assert_eq!(
        learning.read_graph_file("nodes.jsonl").expect("nodes"),
        json!([])
    );
    let graph = learning.graph().expect("graph");
    assert!(graph["propositions"].is_array());

    let inference = captures
        .inference
        .lock()
        .unwrap()
        .clone()
        .expect("inference captured");
    let err = inference
        .complete(InferenceRequest::new(
            PluginModelSpec::new(" ", "x"),
            vec![],
            "user",
        ))
        .await
        .expect_err("blank model");
    assert_eq!(err, "An explicit model provider and id are required");
    let err = inference
        .complete(InferenceRequest::new(
            PluginModelSpec::new("faux", "faux"),
            vec![],
            "sideways",
        ))
        .await
        .expect_err("bad purpose");
    assert_eq!(err, "Explicit inference purpose must be user or background");

    let agents = captures
        .agents
        .lock()
        .unwrap()
        .clone()
        .expect("agents captured");
    // P2a replaced the P1b stub with the real agents service: an
    // unknown definition refuses with the TS wording.
    let err = agents
        .create("missing-def")
        .expect_err("unknown definition");
    assert_eq!(err, "Plugin agent definition unavailable: missing-def");
}

// parity: agent/plugin-workers.ts acceptance-first start + submit +
// dedupe (:259-290,:176-188,:236-240) — spec 05 §2.4/§2.4b.
#[tokio::test]
async fn worker_e2e_submit_dedupe_and_records() {
    let fx = setup().await;
    write_core_package(&fx.core_dir, "faux-plugin");
    fx.app
        .register_native_plugin(Arc::new(FauxPlugin::new("faux-plugin").with_worker(true)));
    fx.app
        .set_plugin_enabled("faux-plugin", true)
        .await
        .expect("enable");

    let workers = fx
        .app
        .plugin_worker_registry("faux-plugin")
        .expect("worker registry");
    let statuses: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let statuses = statuses.clone();
        workers.add_on_change(Arc::new(move |record: &Value| {
            if let Some(status) = record.get("status").and_then(Value::as_str) {
                statuses.lock().unwrap().push(status.to_string());
            }
        }));
    }
    // Engine seam: faux script submits {echo: 1} through submit_result.
    let script = FauxScript {
        steps: vec![FauxStep {
            content: vec![json!({
                "type": "toolCall",
                "id": "call_submit",
                "name": "submit_result",
                "arguments": {"result": {"echo": 1}},
            })],
            ..Default::default()
        }],
    };
    workers.set_engine_resolver_override(Some(Arc::new(move |spec: &PluginModelSpec| {
        Some(ModelSpec {
            provider: "faux".to_string(),
            id: "faux".to_string(),
            thinking_level: spec.thinking_level.clone(),
            faux: Some(script.clone()),
            custom_provider: None,
        })
    })));

    let options = || WorkerStartOptions {
        request_id: "req-1".to_string(),
        input: json!({"x": 1}),
        prompt: "echo it".to_string(),
        model: PluginModelSpec::new("faux", "faux"),
        purpose: "background".to_string(),
        max_turns: None,
        options: None,
        timeout_ms: None,
    };
    let queued = workers.start("echo-worker", options()).expect("start");
    assert_eq!(queued["status"], "queued");
    let task_id = queued["id"].as_str().expect("task id").to_string();

    // Same requestId + same options returns the same task; conflicting
    // reuse throws (agent/plugin-workers.ts:262-266).
    let again = workers.start("echo-worker", options()).expect("dedupe");
    assert_eq!(again["id"].as_str(), Some(task_id.as_str()));
    let mut conflicting = options();
    conflicting.prompt = "something else".to_string();
    let err = workers
        .start("echo-worker", conflicting)
        .expect_err("conflicting reuse");
    assert_eq!(
        err,
        "requestId was already used for a different worker request"
    );

    let outcome = tokio::time::timeout(Duration::from_secs(20), workers.wait(&task_id))
        .await
        .expect("wait within deadline")
        .expect("wait outcome");
    assert_eq!(outcome["status"], "succeeded");
    assert_eq!(outcome["result"], json!({"echo": 1}));

    // Durable record: tab-indented JSON, no trailing newline.
    let task_file = fx
        .data_dir
        .join("core-plugin-data/faux-plugin/tasks")
        .join(format!("{task_id}.json"));
    let bytes = std::fs::read(&task_file).expect("task record on disk");
    assert!(bytes.starts_with(b"{\n\t"), "tab-indented record");
    assert!(!bytes.ends_with(b"\n"), "no trailing newline");
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.contains("\"status\": \"succeeded\""), "{text}");

    // Usage appended to the plugin data dir (plugin-inference.ts:112-117).
    let usage_file = fx.data_dir.join("core-plugin-data/faux-plugin/usage.jsonl");
    let usage_text = std::fs::read_to_string(&usage_file).expect("usage line");
    let row: Value = serde_json::from_str(usage_text.lines().next().expect("one line")).unwrap();
    assert_eq!(row["model"]["provider"], "faux");
    assert!(row["usage"].is_object());

    // on_change observed queued -> running -> succeeded.
    let seen = statuses.lock().unwrap().clone();
    let pos = |needle: &str| seen.iter().position(|s| s == needle);
    assert!(pos("queued").is_some(), "statuses {seen:?}");
    assert!(pos("running").is_some(), "statuses {seen:?}");
    assert!(pos("succeeded").is_some(), "statuses {seen:?}");
    assert!(pos("queued") < pos("running") && pos("running") < pos("succeeded"));

    // get/list agree with the settled record.
    let got = workers.get(&task_id).expect("get");
    assert_eq!(got["status"], "succeeded");
    assert_eq!(got["result"], json!({"echo": 1}));
    assert!(!workers.list().is_empty());
}
