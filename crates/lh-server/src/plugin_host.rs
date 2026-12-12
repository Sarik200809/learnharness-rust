//! The plugin host (P1b skeleton): discovery, enable state, activation
//! lifecycle for compile-time native plugins, the backend context
//! services (learning / inference / workers), per-turn contributions
//! snapshots, operation calls and asset serving.
//!
//! TS: `src/server/plugin-host.ts` (discovery :165-190, state
//! :103-145, activate :447-457, handle :376-384, contributions
//! :607-712, setEnabled :552-579/:828-863, call :865-880, assets
//! :892-907), `src/server/plugins.ts:59-88` (per-activation service
//! composition), `src/core/plugins.ts:141-196` (backend ctx contract),
//! `src/server/plugin-learning.ts`, `src/server/plugin-inference.ts`,
//! `src/core/plugin-workers.ts` + `src/agent/plugin-workers.ts`.
//! Spec 05 §2.1-2.4; PORT-PLAN G8 (delegated: no `lh-plugin` crate v1,
//! JS community packages discovered/reported, never executed).
//!
//! Deliberate boundaries (reported, not silent):
//! - Only compile-time *native* plugins (registered via
//!   [`PluginHost::register_native`]) activate. A discovered package
//!   with no native implementation is reported disabled with an error;
//!   TS would execute its JS backend/frontend (deviation).
//! - P2a fills `ctx.agents` with the real persistent-agents service
//!   (`crate::plugin_agents`), the worker schema validation, the
//!   synthesized question/problem descriptors, and the
//!   background-tool job linkage. There is no `documents` field: that
//!   service is frontend-context-only in TS.
//! - Question/problem turn execution (pose executors, settlement
//!   stamping, answer grading, dismissal) is wired in `crate::turn`
//!   (P2b) over the snapshot descriptors built here; problem
//!   *submissions* (processSubmission on thinking submit) are not
//!   wired yet — there is no practice-thinking submission entry in
//!   Rust (TS `plugin-problem-submission` input) — pose-only.
//! - Native tools are collected at activation (factory-at-activate)
//!   instead of TS's fresh per-turn factories (structural deviation
//!   for in-process Rust plugins).
//! - Inference consent/subscription cycles are not ported (no
//!   subscription request cycle in Rust yet): both purposes are
//!   accepted and usage is taken as reported (D14 family).

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use lh_agent::plugin_contributions::{
    agent_kind_str, build_synthesized_problem_tool, build_synthesized_question_tool,
    is_valid_plugin_operation_id, is_valid_plugin_tool_name, PluginContributions,
    PluginProblemTypeDef, PluginQuestionTypeDef, PluginToolContribution, QuestionVariant,
    SynthesizedProblemTool, SynthesizedQuestionTool,
};
use lh_agent::AgentKind;
use lh_core::chat::ChatKind;
use lh_core::ids::{new_id, now_iso, now_ms, uuid_v4};
use lh_core::plugins::{
    is_plugin_id, parse_plugin_manifest, PluginInfo, PluginManifest, PluginOrigin, PluginStatus,
};
use lh_pi_client::RunHandler;
use lh_pi_protocol::{
    AgentRunParams, Hooks, ModelInfo, ModelSpec, ToolDecl, ToolExecuteParams, ToolResult,
};
use lh_store::plugin_task_records::{is_safe_task_id, PluginTaskRecord, PluginTaskStore};
use lh_store::{CorePluginDataLocation, PluginDataOrigin, PluginsStateStore};
use serde_json::{json, Map, Value};
use tokio::sync::{broadcast, Notify};
use tokio_util::sync::CancellationToken;

use crate::app::Inner;
use crate::app::{App, AppEvent};

// ─── errors & shared fn types ───────────────────────────────────────────────

/// Host/transport failure with its TS HTTP status. TS: `PluginHostError`
/// (`src/server/plugin-host.ts:22-27`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostError {
    pub status: u16,
    pub message: String,
}

impl HostError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(400, message)
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(404, message)
    }
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(409, message)
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(500, message)
    }
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(503, message)
    }
}

impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for HostError {}

/// One cleanup registration: sync-or-async teardown, awaited on
/// deactivation. TS: `PluginCleanup` (`src/core/plugins.ts:29`).
pub type CleanupFn = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// An empty cleanup (activate returns one when nothing needs teardown).
pub fn noop_cleanup() -> CleanupFn {
    Arc::new(|| Box::pin(async {}))
}

/// A backend operation handler (`ctx.handle`). TS: plugin-host.ts:378.
pub type PluginHandler =
    Arc<dyn Fn(Value) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send>> + Send + Sync>;

/// The unregister callable every `register_*` sink returns (TS returns
/// a closure). Call it to remove that one registration.
pub type UnregisterFn = Arc<dyn Fn() + Send + Sync>;

static TOKEN_COUNTER: AtomicU64 = AtomicU64::new(1);

fn next_token() -> u64 {
    TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed)
}

fn app_from_weak(inner: &Weak<Inner>) -> Option<App> {
    inner.upgrade().map(|inner| App { inner })
}

// ─── CleanupStack ───────────────────────────────────────────────────────────

#[derive(Default)]
struct CleanupInner {
    stack: Vec<CleanupFn>,
    expired: bool,
    late: Vec<tokio::task::JoinHandle<()>>,
}

/// Ordered cleanup registrations for one activation. Live registrations
/// run in reverse order at deactivation; a registration arriving after
/// expiry still runs (spawned immediately and awaited by
/// [`CleanupStack::run_all`]). TS: `cleanup()` + `runCleanups`
/// (plugin-host.ts:241-247,309-319).
#[derive(Clone, Default)]
pub struct CleanupStack {
    inner: Arc<Mutex<CleanupInner>>,
}

impl std::fmt::Debug for CleanupStack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CleanupStack").finish_non_exhaustive()
    }
}

impl CleanupStack {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register one cleanup. Late (post-expiry) registrations run now.
    pub fn register(&self, f: CleanupFn) {
        {
            let mut inner = self.inner.lock().unwrap();
            if !inner.expired {
                inner.stack.push(f);
                return;
            }
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let task = handle.spawn(async move {
                f().await;
            });
            self.inner.lock().unwrap().late.push(task);
        }
    }

    /// Expire the stack, run registered cleanups newest-first, then
    /// await any late cleanups (including ones registered while
    /// running). Failures are impossible in the typed contract
    /// (`Output = ()`), so the returned list is always empty; it keeps
    /// the TS `runCleanups` shape for callers.
    pub async fn run_all(&self) -> Vec<String> {
        {
            self.inner.lock().unwrap().expired = true;
        }
        loop {
            let batch: Vec<CleanupFn> = {
                let mut inner = self.inner.lock().unwrap();
                inner.stack.drain(..).rev().collect()
            };
            for f in batch {
                f().await;
            }
            let late: Vec<tokio::task::JoinHandle<()>> =
                std::mem::take(&mut self.inner.lock().unwrap().late);
            if late.is_empty() {
                let pending = {
                    let inner = self.inner.lock().unwrap();
                    !inner.stack.is_empty() || !inner.late.is_empty()
                };
                if !pending {
                    break;
                }
                continue;
            }
            for task in late {
                let _ = task.await;
            }
        }
        Vec::new()
    }

    pub fn is_expired(&self) -> bool {
        self.inner.lock().unwrap().expired
    }
}

// ─── activation state (registration collectors) ─────────────────────────────

#[derive(Clone)]
struct InstructionEntry {
    token: u64,
    agents: Vec<AgentKind>,
    text: String,
}

#[derive(Clone)]
struct ToolEntry {
    token: u64,
    agents: Vec<AgentKind>,
    tools: Vec<PluginToolContribution>,
}

#[derive(Clone)]
struct HandlerEntry {
    token: u64,
    name: String,
    handler: PluginHandler,
}

#[derive(Clone)]
struct QuestionEntry {
    token: u64,
    def: PluginQuestionTypeDef,
}

#[derive(Clone)]
struct ProblemEntry {
    token: u64,
    def: PluginProblemTypeDef,
}

/// Per-activation registration collectors, shared between the context
/// handed to the plugin and the host's loaded-package record.
/// TS: `Activation` (plugin-host.ts:75-86).
#[derive(Default)]
pub(crate) struct ActivationState {
    instructions: Mutex<Vec<InstructionEntry>>,
    tools: Mutex<Vec<ToolEntry>>,
    handlers: Mutex<Vec<HandlerEntry>>,
    questions: Mutex<Vec<QuestionEntry>>,
    problems: Mutex<Vec<ProblemEntry>>,
    invalidated: AtomicBool,
}

impl ActivationState {
    fn new() -> Self {
        Self::default()
    }

    /// TS `invalidateActivation` (plugin-host.ts:231-240): callbacks are
    /// fenced before cleanups run. The signal abort is the caller's job.
    fn invalidate(&self) {
        self.invalidated.store(true, Ordering::SeqCst);
        self.instructions.lock().unwrap().clear();
        self.tools.lock().unwrap().clear();
        self.handlers.lock().unwrap().clear();
        self.questions.lock().unwrap().clear();
        self.problems.lock().unwrap().clear();
    }

    fn is_invalidated(&self) -> bool {
        self.invalidated.load(Ordering::SeqCst)
    }

    fn add_instruction(&self, agents: Vec<AgentKind>, text: String) -> u64 {
        let token = next_token();
        self.instructions.lock().unwrap().push(InstructionEntry {
            token,
            agents,
            text,
        });
        token
    }

    fn remove_instruction(&self, token: u64) {
        self.instructions
            .lock()
            .unwrap()
            .retain(|e| e.token != token);
    }

    fn add_tools(&self, agents: Vec<AgentKind>, tools: Vec<PluginToolContribution>) -> u64 {
        let token = next_token();
        self.tools.lock().unwrap().push(ToolEntry {
            token,
            agents,
            tools,
        });
        token
    }

    fn remove_tools(&self, token: u64) {
        self.tools.lock().unwrap().retain(|e| e.token != token);
    }

    fn add_handler(&self, name: String, handler: PluginHandler) -> u64 {
        let token = next_token();
        self.handlers.lock().unwrap().push(HandlerEntry {
            token,
            name,
            handler,
        });
        token
    }

    fn remove_handler(&self, token: u64) {
        self.handlers.lock().unwrap().retain(|e| e.token != token);
    }

    fn has_handler(&self, name: &str) -> bool {
        self.handlers.lock().unwrap().iter().any(|e| e.name == name)
    }

    fn handler(&self, name: &str) -> Option<PluginHandler> {
        self.handlers
            .lock()
            .unwrap()
            .iter()
            .find(|e| e.name == name)
            .map(|e| e.handler.clone())
    }

    fn instructions_snapshot(&self) -> Vec<InstructionEntry> {
        self.instructions.lock().unwrap().clone()
    }

    fn tools_snapshot(&self) -> Vec<ToolEntry> {
        self.tools.lock().unwrap().clone()
    }

    fn add_question(&self, def: PluginQuestionTypeDef) -> u64 {
        let token = next_token();
        self.questions
            .lock()
            .unwrap()
            .push(QuestionEntry { token, def });
        token
    }

    fn remove_question(&self, token: u64) {
        self.questions.lock().unwrap().retain(|e| e.token != token);
    }

    fn has_question(&self, id: &str) -> bool {
        self.questions
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.def.id == id)
    }

    fn question_by_id(&self, id: &str) -> Option<(u64, PluginQuestionTypeDef)> {
        self.questions
            .lock()
            .unwrap()
            .iter()
            .find(|e| e.def.id == id)
            .map(|e| (e.token, e.def.clone()))
    }

    fn questions_snapshot(&self) -> Vec<QuestionEntry> {
        self.questions.lock().unwrap().clone()
    }

    fn add_problem(&self, def: PluginProblemTypeDef) -> u64 {
        let token = next_token();
        self.problems
            .lock()
            .unwrap()
            .push(ProblemEntry { token, def });
        token
    }

    fn remove_problem(&self, token: u64) {
        self.problems.lock().unwrap().retain(|e| e.token != token);
    }

    fn has_problem(&self, id: &str) -> bool {
        self.problems.lock().unwrap().iter().any(|e| e.def.id == id)
    }

    fn problem_by_id(&self, id: &str) -> Option<(u64, PluginProblemTypeDef)> {
        self.problems
            .lock()
            .unwrap()
            .iter()
            .find(|e| e.def.id == id)
            .map(|e| (e.token, e.def.clone()))
    }

    fn problems_snapshot(&self) -> Vec<ProblemEntry> {
        self.problems.lock().unwrap().clone()
    }
}

// ─── live notifications & events ────────────────────────────────────────────

/// One live plugin notification. TS: `PluginNotification`
/// (`src/core/plugins.ts:58-62`); not durable, never replayed.
#[derive(Debug, Clone)]
pub struct PluginNotification {
    pub plugin_id: String,
    pub topic: String,
    pub data: Option<Value>,
}

/// The `ctx.events` service: `on` observes live app events, `emit`
/// delivers a live-only notification to this plugin's frontend
/// listeners. TS: plugin-host.ts:385-402.
#[derive(Clone)]
pub struct EventsService {
    plugin_id: String,
    signal: CancellationToken,
    notifications: broadcast::Sender<PluginNotification>,
    app_events: broadcast::Sender<AppEvent>,
}

impl std::fmt::Debug for EventsService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventsService")
            .field("plugin_id", &self.plugin_id)
            .finish_non_exhaustive()
    }
}

impl EventsService {
    /// Deliver a live notification to this plugin's frontend listeners.
    /// Expired activations emit nothing; invalid topics throw while
    /// active. TS: plugin-host.ts:397-401.
    pub fn emit(&self, topic: &str, data: Option<Value>) -> Result<(), String> {
        if self.signal.is_cancelled() {
            return Ok(());
        }
        if !is_valid_plugin_operation_id(topic) {
            return Err("Invalid plugin notification topic".to_string());
        }
        let _ = self.notifications.send(PluginNotification {
            plugin_id: self.plugin_id.clone(),
            topic: topic.to_string(),
            data,
        });
        Ok(())
    }

    /// Observe live app events until unsubscribe or activation expiry.
    /// Listener failures cannot escape (typed closures). TS:
    /// plugin-host.ts:386-396.
    pub fn on(
        &self,
        listener: Arc<dyn Fn(AppEvent) + Send + Sync>,
    ) -> Result<UnregisterFn, String> {
        if self.signal.is_cancelled() {
            return Err("Plugin activation is no longer active".to_string());
        }
        let child = self.signal.child_token();
        let mut rx = self.app_events.subscribe();
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                let spawn_child = child.clone();
                handle.spawn(async move {
                    loop {
                        tokio::select! {
                            biased;
                            _ = spawn_child.cancelled() => break,
                            event = rx.recv() => match event {
                                Ok(event) => listener(event),
                                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                                Err(broadcast::error::RecvError::Closed) => break,
                            }
                        }
                    }
                });
            }
            Err(_) => {
                return Err("Plugin activation is no longer active".to_string());
            }
        }
        Ok(Arc::new(move || child.cancel()))
    }

    /// Observe this plugin's live notifications (the frontend
    /// `onNotification` counterpart on the Rust side).
    pub fn on_notification(
        &self,
        listener: Arc<dyn Fn(PluginNotification) + Send + Sync>,
    ) -> Result<UnregisterFn, String> {
        if self.signal.is_cancelled() {
            return Err("Plugin activation is no longer active".to_string());
        }
        let child = self.signal.child_token();
        let mut rx = self.notifications.subscribe();
        let plugin_id = self.plugin_id.clone();
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                let spawn_child = child.clone();
                handle.spawn(async move {
                    loop {
                        tokio::select! {
                            biased;
                            _ = spawn_child.cancelled() => break,
                            event = rx.recv() => match event {
                                Ok(note) => {
                                    if note.plugin_id == plugin_id {
                                        listener(note);
                                    }
                                }
                                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                                Err(broadcast::error::RecvError::Closed) => break,
                            }
                        }
                    }
                });
            }
            Err(_) => {
                return Err("Plugin activation is no longer active".to_string());
            }
        }
        Ok(Arc::new(move || child.cancel()))
    }
}

// ─── agents facade (P2a) ────────────────────────────────────────────────────

/// `ctx.agents`: the persistent-conversations service. TS:
/// `PluginAgentService` (`src/core/plugin-agents.ts`, composed in
/// plugins.ts:61-65); the implementation is
/// [`crate::plugin_agents::AgentService`] (register/create/list/get/
/// send/answer/run/abort/subscribe/dispose, with `status` reading the
/// persisted status).
///
/// `AgentsStub` remains as a compatibility alias for the P1b name.
pub type AgentsStub = crate::plugin_agents::AgentService;

// ─── learning facade ────────────────────────────────────────────────────────

/// One saved-session summary row. TS: `ChatListItem` fields the P1b
/// contract names (`src/core/contracts/chat.ts:318-323`): id, title,
/// kind, busy, compacting.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SessionInfo {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub busy: bool,
    pub compacting: bool,
}

/// Read-only learning-data facade. TS: `createPluginLearningData`
/// (`src/server/plugin-learning.ts:17-41`). Every read is fresh; no
/// cross-file transaction. Holds only a weak App handle (no cycle
/// through the host slot in `Inner`).
pub struct LearningFacade {
    app_inner: Weak<Inner>,
}

impl std::fmt::Debug for LearningFacade {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LearningFacade").finish_non_exhaustive()
    }
}

fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

impl LearningFacade {
    fn app(&self) -> Result<App, String> {
        app_from_weak(&self.app_inner).ok_or_else(|| "app is gone".to_string())
    }

    /// The learning-data root (`LH_DATA_DIR`). TS: `directory`
    /// (plugin-learning.ts:29).
    pub fn directory(&self) -> PathBuf {
        self.app()
            .map(|a| a.inner.config.data_dir.clone())
            .unwrap_or_default()
    }

    /// Saved session summaries with live busy/compacting flags.
    /// TS: plugin-learning.ts:30.
    pub fn list_sessions(&self) -> Result<Vec<SessionInfo>, String> {
        let app = self.app()?;
        let records = app.inner.chats.list().map_err(|e| e.to_string())?;
        Ok(records
            .iter()
            .map(|record| {
                let id = record.id().to_string();
                let title = {
                    let t = record.title();
                    if t.is_empty() {
                        id.clone()
                    } else {
                        t.to_string()
                    }
                };
                SessionInfo {
                    busy: app.is_running(&id),
                    compacting: app.compaction_in_flight(&id),
                    kind: match record.kind() {
                        ChatKind::Practice => "practice".to_string(),
                        ChatKind::Teach => "teach".to_string(),
                    },
                    id,
                    title,
                }
            })
            .collect())
    }

    /// A complete saved session record, or `None` when absent. Bad ids
    /// throw. TS: plugin-learning.ts:31-34 (record as-is).
    pub fn get_session(&self, id: &str) -> Result<Option<Value>, String> {
        if !valid_session_id(id) {
            return Err("Invalid learning session id".to_string());
        }
        let app = self.app()?;
        let record = app
            .inner
            .chats
            .load(id)
            .map_err(|e| e.to_string())?
            .map(|r| Value::Object(r.0));
        Ok(record)
    }

    /// The current graph snapshot, fresh from the stores. TS:
    /// `graphSnapshot` via plugin-learning.ts:35 — the same payload
    /// `App::graph_view` builds.
    pub fn graph(&self) -> Result<Value, String> {
        let app = self.app()?;
        app.graph_view().map_err(|e| e.to_string())
    }

    /// One graph ledger/metadata file, parsed, via the host's current
    /// interpretation. TS: plugin-learning.ts:18-27,36-39; metadata
    /// files live under `<data>/graph/` (config.ts:93,100) with the
    /// format-stamp assert (plugins.ts:47-51).
    pub fn read_graph_file(&self, name: &str) -> Result<Value, String> {
        let app = self.app()?;
        let graph = &app.inner.graph;
        let value = |v: Value| Ok(v);
        match name {
            "nodes.jsonl" => value(
                serde_json::to_value(graph.read_nodes().map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?,
            ),
            "chains.jsonl" => value(
                serde_json::to_value(graph.read_chains().map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?,
            ),
            "sessions.jsonl" => value(
                serde_json::to_value(graph.read_checkpoints().map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?,
            ),
            "coverage.jsonl" => value(
                serde_json::to_value(graph.read_coverage().map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?,
            ),
            "sources.json" => value(
                serde_json::to_value(graph.read_sources().map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?,
            ),
            "positions.json" => value(Value::Object(graph.read_positions())),
            "render-settings.json" | "format.json" => {
                graph.assert_format().map_err(|e| e.to_string())?;
                let file = graph.graph_dir().join(name);
                match std::fs::read_to_string(&file) {
                    Ok(text) => serde_json::from_str(&text).map_err(|e| e.to_string()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Null),
                    Err(e) => Err(e.to_string()),
                }
            }
            _ => Err("Unknown learning-data file".to_string()),
        }
    }
}

// ─── model specs, inference facade ──────────────────────────────────────────

/// An explicit model pin. TS: `PluginModelSpec`
/// (`src/core/plugin-agents.ts`); thinking levels are the TS seven.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginModelSpec {
    pub provider: String,
    pub id: String,
    #[serde(
        rename = "thinkingLevel",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub thinking_level: Option<String>,
}

impl PluginModelSpec {
    pub fn new(provider: impl Into<String>, id: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            id: id.into(),
            thinking_level: None,
        }
    }

    pub fn with_thinking(mut self, level: impl Into<String>) -> Self {
        self.thinking_level = Some(level.into());
        self
    }

    fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("provider".into(), Value::String(self.provider.clone()));
        m.insert("id".into(), Value::String(self.id.clone()));
        if let Some(level) = &self.thinking_level {
            m.insert("thinkingLevel".into(), Value::String(level.clone()));
        }
        Value::Object(m)
    }
}

pub const THINKING_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// TS `modelSpec` validation (plugin-inference.ts:40-44), exact errors.
fn validate_inference_model(spec: &PluginModelSpec) -> Result<(), String> {
    if spec.provider.trim().is_empty() || spec.id.trim().is_empty() {
        return Err("An explicit model provider and id are required".to_string());
    }
    if let Some(level) = &spec.thinking_level {
        if !THINKING_LEVELS.contains(&level.as_str()) {
            return Err("Invalid model thinkingLevel".to_string());
        }
    }
    Ok(())
}

/// TS `purposeOf` (plugin-inference.ts:45-48), exact error.
fn validate_purpose(purpose: &str) -> Result<(), String> {
    if purpose != "user" && purpose != "background" {
        return Err("Explicit inference purpose must be user or background".to_string());
    }
    Ok(())
}

/// One host-authenticated model request. TS: `PluginInferenceRequest`
/// (`src/core/plugins.ts:96-103`): `context` is the Pi context messages
/// array passed through verbatim.
#[derive(Debug, Clone)]
pub struct InferenceRequest {
    pub model: PluginModelSpec,
    pub context: Vec<Value>,
    pub purpose: String,
    pub options: Option<Value>,
    pub signal: Option<CancellationToken>,
}

impl InferenceRequest {
    pub fn new(model: PluginModelSpec, context: Vec<Value>, purpose: &str) -> Self {
        Self {
            model,
            context,
            purpose: purpose.to_string(),
            options: None,
            signal: None,
        }
    }
}

/// Test seam slot type: resolve a plugin model pin to a concrete pi
/// spec directly (mirrors TS's injected `engineFor` seam).
pub type EngineResolverOverride = Arc<dyn Fn(&PluginModelSpec) -> Option<ModelSpec> + Send + Sync>;

/// Resolve a plugin model pin to a runnable spec: catalog lookup
/// (`provider:id`), the key gate, and the custom-provider attach.
/// TS: `available` + `engineFor` (plugin-inference.ts:95-106,119-125).
/// The faux provider spends one queued script (test seam, like the
/// side answerer). An override resolver wins before the catalog.
pub(crate) async fn resolve_plugin_model(
    app: &App,
    spec: &PluginModelSpec,
    override_resolver: Option<&EngineResolverOverride>,
) -> Result<ModelSpec, String> {
    if let Some(resolver) = override_resolver {
        if let Some(resolved) = resolver(spec) {
            return Ok(resolved);
        }
    }
    if spec.provider == "faux" {
        let script = app
            .inner
            .config
            .faux_scripts
            .as_ref()
            .and_then(|q| q.lock().unwrap().pop_front())
            .unwrap_or_default();
        return Ok(ModelSpec {
            provider: "faux".to_string(),
            id: spec.id.clone(),
            thinking_level: spec.thinking_level.clone(),
            faux: Some(script),
            custom_provider: None,
        });
    }
    let models = app.models().await.map_err(|e| e.to_string())?;
    if !models.iter().any(|m| m.provider == spec.provider) {
        return Err(format!("Unknown model provider: {}", spec.provider));
    }
    if !crate::jobs::provider_key_present(app, &spec.provider) {
        return Err(crate::jobs::provider_key_missing_error(&spec.provider));
    }
    if !models
        .iter()
        .any(|m| m.provider == spec.provider && m.id == spec.id)
    {
        return Err(format!(
            "Selected model unavailable in host catalog: {}/{}",
            spec.provider, spec.id
        ));
    }
    let mut model = ModelSpec {
        provider: spec.provider.clone(),
        id: spec.id.clone(),
        thinking_level: spec.thinking_level.clone(),
        faux: None,
        custom_provider: None,
    };
    crate::turn::attach_custom(app, &mut model);
    Ok(model)
}

/// Append one usage row to `<plugin data>/usage.jsonl`. TS: `onUsage`
/// (plugin-inference.ts:107-118): explicit projection only, compact
/// JSON + newline, file mode 0600. Shared by inference and workers.
pub(crate) fn append_plugin_usage(
    data_directory: &Path,
    spec: &PluginModelSpec,
    usage: &Value,
) -> Result<(), String> {
    let num = |key: &str| usage.get(key).cloned().unwrap_or_else(|| Value::from(0));
    let cost = usage.get("cost").cloned().unwrap_or_else(|| json!({}));
    let cost_num = |key: &str| cost.get(key).cloned().unwrap_or_else(|| Value::from(0));
    let row = json!({
        "timestamp": now_iso(),
        "model": spec.to_value(),
        "usage": {
            "input": num("input"),
            "output": num("output"),
            "cacheRead": num("cacheRead"),
            "cacheWrite": num("cacheWrite"),
            "totalTokens": num("totalTokens"),
            "cost": {
                "input": cost_num("input"),
                "output": cost_num("output"),
                "cacheRead": cost_num("cacheRead"),
                "cacheWrite": cost_num("cacheWrite"),
                "total": cost_num("total"),
            },
        },
    });
    std::fs::create_dir_all(data_directory).map_err(|e| e.to_string())?;
    let file = data_directory.join("usage.jsonl");
    let mut handle = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file)
        .map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if handle.metadata().is_ok() {
            let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600));
        }
    }
    handle
        .write_all(format!("{row}\n").as_bytes())
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Stream callbacks for one inference run: full text so far on every
/// assistant `message_update` (the side-answerer replace-slot law).
struct InferenceHandler {
    on_text: Option<Arc<dyn Fn(String) + Send + Sync>>,
    last_text: Arc<Mutex<String>>,
    /// DD-2 unadmitted assistant ids captured at `message_end` (S2c);
    /// captured even without `on_text` (TS `usageWasAdmitted`,
    /// plugin-inference.ts:210).
    unadmitted_ids: Arc<Mutex<HashSet<String>>>,
}

#[async_trait::async_trait]
impl RunHandler for InferenceHandler {
    async fn execute_tool(&self, _params: ToolExecuteParams) -> ToolResult {
        ToolResult::error("the inference service runs with no tools", json!({}))
    }

    async fn convert_to_llm(&self, messages: Vec<Value>) -> Vec<Value> {
        lh_agent::to_llm_messages(&messages)
    }

    fn on_event(&self, event: Value) {
        if event.get("type").and_then(Value::as_str) == Some("message_end") {
            if let Some(message) = event.get("message") {
                if message.get("usage").is_some()
                    && !crate::turn::message_usage_admitted(message)
                {
                    if let Some(id) = lh_core::messages::id(message) {
                        self.unadmitted_ids.lock().unwrap().insert(id.to_string());
                    }
                }
            }
        }
        let Some(on_text) = &self.on_text else {
            return;
        };
        if event.get("type").and_then(Value::as_str) == Some("message_update") {
            let msg = &event["message"];
            if lh_core::messages::role(msg) == "assistant" {
                let text = lh_core::messages::text_of(msg);
                let mut last = self.last_text.lock().unwrap();
                if text != *last {
                    *last = text.clone();
                    on_text(text);
                }
            }
        }
    }
}

/// Host-authenticated one-shot model calls, scoped to one activation.
/// TS: `createPluginInference` (`src/server/plugin-inference.ts`).
pub struct InferenceFacade {
    app_inner: Weak<Inner>,
    data_directory: PathBuf,
    signal: CancellationToken,
    engine_override: Arc<Mutex<Option<EngineResolverOverride>>>,
}

impl std::fmt::Debug for InferenceFacade {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InferenceFacade")
            .field("data_directory", &self.data_directory)
            .finish_non_exhaustive()
    }
}

impl InferenceFacade {
    fn app(&self) -> Result<App, String> {
        app_from_weak(&self.app_inner).ok_or_else(|| "app is gone".to_string())
    }

    /// The last-known host catalog, no account refresh. TS:
    /// `catalog()` (plugin-inference.ts:91-94) over `piModels()`
    /// (model-catalog.ts:222-238); Rust reads the listing through
    /// `App::models` (the same startup listing the price catalog
    /// retains; the call also syncs the custom provider, as TS's
    /// `piModels()` access does).
    pub async fn catalog(&self) -> Vec<ModelInfo> {
        match self.app() {
            Ok(app) => app.models().await.unwrap_or_default(),
            Err(_) => Vec::new(),
        }
    }

    /// Consume one request and return its terminal native assistant
    /// message (including error/aborted stop reasons). Setup and
    /// validation failures are `Err`s. TS: plugin-inference.ts:216-224.
    pub async fn complete(&self, req: InferenceRequest) -> Result<Value, String> {
        self.run_one(req, None).await
    }

    /// Like [`Self::complete`], invoking `on_text` with the full text
    /// so far on every assistant update. TS: `stream`
    /// (plugin-inference.ts:196-214).
    pub async fn stream(
        &self,
        req: InferenceRequest,
        on_text: Arc<dyn Fn(String) + Send + Sync>,
    ) -> Result<Value, String> {
        self.run_one(req, Some(on_text)).await
    }

    async fn run_one(
        &self,
        req: InferenceRequest,
        on_text: Option<Arc<dyn Fn(String) + Send + Sync>>,
    ) -> Result<Value, String> {
        validate_inference_model(&req.model)?;
        validate_purpose(&req.purpose)?;
        let combined = req.signal.clone().unwrap_or_else(|| self.signal.clone());
        if combined.is_cancelled() || self.signal.is_cancelled() {
            return Err("Plugin inference cancelled or disabled".to_string());
        }
        let app = self.app()?;
        let override_slot = self.engine_override.lock().unwrap().clone();
        let model = resolve_plugin_model(&app, &req.model, override_slot.as_ref()).await?;
        let _ = &override_slot;
        let unadmitted_ids = Arc::new(Mutex::new(HashSet::new()));
        let handler: Arc<dyn RunHandler> = Arc::new(InferenceHandler {
            on_text,
            last_text: Arc::new(Mutex::new(String::new())),
            unadmitted_ids: unadmitted_ids.clone(),
        });
        let params = AgentRunParams {
            run_id: new_id("run"),
            model,
            system_prompt: String::new(),
            tools: vec![],
            messages: req.context.clone(),
            prompt: None,
            hooks: Hooks {
                finish_turn: false,
                prepare_arguments: false,
                context_updates: false,
                validate_context: false,
            },
            tool_execution: None,
            // One routing identity per invocation (plugin-inference.ts:
            // 202-206); Claude Code gets none.
            session_id: (req.model.provider != "claude-code").then(|| new_id("run")),
            worker_concurrency: None,
            bypass_worker_admission: true,
            background: false,
        };
        let result = app
            .inner
            .pi
            .run_agent(params, handler)
            .await
            .map_err(|e| e.to_string())?;
        let assistants: Vec<&Value> = result
            .messages
            .iter()
            .filter(|m| lh_core::messages::role(m) == "assistant")
            .collect();
        let Some(final_message) = assistants.last() else {
            return Err("Inference stream ended without a final assistant message".to_string());
        };
        let final_message = (*final_message).clone();
        // Usage accounting (plugin-inference.ts:208-212): billed,
        // non-aborted terminals append to the plugin's usage log.
        // DD-2 (S2c): unadmitted terminals never append (:210).
        let final_unadmitted = unadmitted_ids
            .lock()
            .unwrap()
            .contains(lh_core::messages::id(&final_message).unwrap_or_default());
        if !final_unadmitted
            && final_message.get("stopReason").and_then(Value::as_str) != Some("aborted")
        {
            if let Some(usage) = final_message.get("usage") {
                if usage.is_object() {
                    append_plugin_usage(&self.data_directory, &req.model, usage)?;
                }
            }
        }
        Ok(final_message)
    }
}

// ─── JSON-schema subset validation & small helpers ──────────────────────────

/// Validate a value against a JSON-schema subset (type/const/enum,
/// numeric and string bounds, items, required/properties/
/// additionalProperties, allOf/anyOf/oneOf, local $ref). The single
/// implementation lives in `lh_core::plugin_questions` (P2a) so the
/// host, the agents service, and the question/problem contract all
/// share one verdict; error strings read `{path}: {message}` there.
/// TS: `validatePluginSchema` + `checkPluginSchema`
/// (`src/core/plugin-validation.ts`) as used at
/// `src/agent/plugin-workers.ts:165,184`.
pub(crate) fn validate_against_schema(value: &Value, schema: &Value) -> Result<(), String> {
    lh_core::plugin_questions::validate_against_schema(schema, value)
}

/// Canonical JSON string (object keys sorted recursively) for the
/// worker `requestId` reuse compare. TS: `canonical`
/// (`src/agent/plugin-workers.ts:53`).
pub(crate) fn canonical_json(value: &Value) -> String {
    fn normalized(v: &Value) -> Value {
        match v {
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                let mut out = Map::new();
                for k in keys {
                    out.insert(k.clone(), normalized(&map[k]));
                }
                Value::Object(out)
            }
            Value::Array(items) => Value::Array(items.iter().map(normalized).collect()),
            other => other.clone(),
        }
    }
    serde_json::to_string(&normalized(value)).unwrap_or_default()
}

/// Parse an ISO-8601 UTC timestamp (`now_iso` shape, fractional
/// seconds optional) to epoch milliseconds. `None` on any mismatch.
pub(crate) fn parse_iso8601_ms(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    let digits = |at: usize, len: usize| -> Option<i64> {
        let slice = bytes.get(at..at + len)?;
        if !slice.iter().all(u8::is_ascii_digit) {
            return None;
        }
        slice
            .iter()
            .try_fold(0i64, |acc, b| Some(acc * 10 + i64::from(b - b'0')))
    };
    let year = digits(0, 4)?;
    if bytes.get(4) != Some(&b'-') || bytes.get(7) != Some(&b'-') {
        return None;
    }
    let month = digits(5, 2)?;
    let day = digits(8, 2)?;
    if !(1..=12).contains(&month) || day == 0 || day > 31 {
        return None;
    }
    let (mut hour, mut minute, mut second, mut frac_ms) = (0i64, 0i64, 0i64, 0i64);
    if bytes.len() > 10 {
        if !matches!(bytes.get(10), Some(b'T') | Some(b't')) {
            return None;
        }
        hour = digits(11, 2)?;
        if bytes.get(13) != Some(&b':') {
            return None;
        }
        minute = digits(14, 2)?;
        let mut at = 16;
        if bytes.get(at) == Some(&b':') {
            second = digits(at + 1, 2)?;
            at += 3;
        }
        if bytes.get(at) == Some(&b'.') {
            at += 1;
            let start = at;
            let mut scale = 100i64;
            while bytes.get(at).is_some_and(u8::is_ascii_digit) {
                if scale > 0 {
                    frac_ms += i64::from(bytes[at] - b'0') * scale;
                    scale /= 10;
                }
                at += 1;
            }
            if at == start {
                return None;
            }
        }
        match bytes.get(at) {
            None | Some(b'Z') | Some(b'z') => {}
            Some(b'+') | Some(b'-') => {
                // Offset handling: `now_iso` always writes Z; accept and
                // ignore trailing offsets only in the exact `Z` case
                // above, so other offsets refuse rather than misjudge.
                return None;
            }
            _ => return None,
        }
    }
    // Days from civil (Howard Hinnant's algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(((days * 86_400 + hour * 3600 + minute * 60 + second) * 1000) + frac_ms)
}

// ─── workers ────────────────────────────────────────────────────────────────

/// Execute one worker-defined tool call. TS: `PluginWorkerDefinition
/// .tools` (`src/core/plugin-workers.ts:23`).
pub type WorkerToolExecute =
    Arc<dyn Fn(String, Value) -> Pin<Box<dyn Future<Output = ToolResult> + Send>> + Send + Sync>;

/// Optional synchronous result refinement; `Err` text is fed back to
/// the model as correction feedback. TS: `validateResult`
/// (`src/core/plugin-workers.ts:25`, `src/agent/plugin-workers.ts:181-182`).
pub type WorkerValidate = Arc<dyn Fn(&Value) -> Result<(), String> + Send + Sync>;

/// One tool a worker definition offers its run.
#[derive(Clone)]
pub struct WorkerToolDef {
    pub decl: ToolDecl,
    pub execute: WorkerToolExecute,
}

impl std::fmt::Debug for WorkerToolDef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerToolDef")
            .field("name", &self.decl.name)
            .finish_non_exhaustive()
    }
}

/// A registered worker definition. TS: `PluginWorkerDefinition`
/// (`src/core/plugin-workers.ts:17-26`): `result_schema: None` admits
/// any JSON result (TS requires a schema; permissiveness is a P1b
/// minimization, closed when schema revalidation lands in P2).
#[derive(Clone)]
pub struct WorkerDef {
    pub id: String,
    pub instructions: String,
    pub result_schema: Option<Value>,
    pub tools: Vec<WorkerToolDef>,
    pub validate: Option<WorkerValidate>,
}

impl std::fmt::Debug for WorkerDef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerDef")
            .field("id", &self.id)
            .field(
                "tools",
                &self
                    .tools
                    .iter()
                    .map(|t| t.decl.name.as_str())
                    .collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

/// Accepted start options (persisted verbatim into the record).
/// TS: `PluginWorkerStartOptions` (`src/core/plugin-workers.ts:27-39`).
#[derive(Debug, Clone)]
pub struct WorkerStartOptions {
    pub request_id: String,
    pub input: Value,
    pub prompt: String,
    pub model: PluginModelSpec,
    pub purpose: String,
    pub max_turns: Option<i64>,
    pub options: Option<Value>,
    pub timeout_ms: Option<i64>,
}

impl WorkerStartOptions {
    /// The normalized accepted-options object (TS `acceptedOptions`,
    /// agent/plugin-workers.ts:54-66) used for the record head and the
    /// requestId reuse compare.
    fn accepted_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("requestId".into(), Value::String(self.request_id.clone()));
        m.insert("input".into(), self.input.clone());
        m.insert("prompt".into(), Value::String(self.prompt.clone()));
        m.insert("model".into(), self.model.to_value());
        m.insert("purpose".into(), Value::String(self.purpose.clone()));
        if let Some(max_turns) = self.max_turns {
            m.insert("maxTurns".into(), Value::from(max_turns));
        }
        if let Some(options) = &self.options {
            if options.is_object() && !options.as_object().unwrap().is_empty() {
                m.insert("options".into(), options.clone());
            }
        }
        if let Some(timeout) = self.timeout_ms {
            m.insert("timeoutMs".into(), Value::from(timeout));
        }
        Value::Object(m)
    }
}

/// TS `acceptedOptions` validation (agent/plugin-workers.ts:54-66),
/// exact messages.
fn validate_worker_start(options: &WorkerStartOptions) -> Result<(), String> {
    if options.request_id.is_empty() {
        return Err("Invalid worker requestId".to_string());
    }
    if let Some(max_turns) = options.max_turns {
        if max_turns < 1 {
            return Err("Invalid worker maxTurns".to_string());
        }
    }
    if let Some(timeout) = options.timeout_ms {
        if timeout < 1 {
            return Err("Invalid worker timeoutMs".to_string());
        }
    }
    validate_purpose(&options.purpose).map_err(|_| "Invalid worker purpose".to_string())?;
    if options.model.provider.trim().is_empty() || options.model.id.trim().is_empty() {
        return Err("Explicit worker model required".to_string());
    }
    if let Some(level) = &options.model.thinking_level {
        if !THINKING_LEVELS.contains(&level.as_str()) {
            return Err("Invalid worker thinkingLevel".to_string());
        }
    }
    if let Some(options_value) = &options.options {
        if !options_value.is_object() {
            return Err("Invalid worker options".to_string());
        }
    }
    Ok(())
}

fn valid_worker_id(id: &str) -> bool {
    is_safe_task_id(id)
}

/// One subscribed task listener (snapshot observer).
pub(crate) type TaskListener = Arc<dyn Fn(Value) + Send + Sync>;

/// One registry activity observer (called with the record after
/// every durable save).
pub(crate) type ChangeListener = Arc<dyn Fn(&Value) + Send + Sync>;

/// One package's admitted contributions mid-snapshot: instruction
/// texts, generic tools, synthesized question/problem descriptors,
/// the package's claimed tool names, and `(name) → (plugin_id,
/// generation)` for every admitted tool.
type ContributionOutcome = Result<
    (
        Vec<String>,
        Vec<PluginToolContribution>,
        Vec<SynthesizedQuestionTool>,
        Vec<SynthesizedProblemTool>,
        HashSet<String>,
        Vec<(String, String, u64)>,
    ),
    String,
>;

/// One turn's contributions snapshot plus the activation generation
/// each admitted tool belongs to (the `requireActive` token: an
/// execution must refuse when the plugin's current loaded generation
/// no longer matches). TS: the `requireActive` closures in
/// `agentContributions` (plugin-host.ts:647,674,685).
#[derive(Clone, Default)]
pub struct PluginTurnContributions {
    pub contributions: PluginContributions,
    /// Tool name → (plugin_id, activation generation).
    pub generations: HashMap<String, (String, u64)>,
}

impl std::fmt::Debug for PluginTurnContributions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginTurnContributions")
            .field("contributions", &self.contributions)
            .field("generations", &self.generations.len())
            .finish()
    }
}

/// One saved question type resolved against the live host. TS:
/// `QuestionTypeResolution` (`src/server/plugin-questions.ts:16-18`,
/// built by `resolveQuestionType`, plugin-host.ts:717-730).
pub enum QuestionResolution {
    Available {
        def: Box<PluginQuestionTypeDef>,
        generation: u64,
        token: u64,
    },
    Incompatible,
    Unavailable,
}

/// One saved problem type resolved against the live host. TS:
/// `resolveProblemType` (plugin-host.ts:731-744).
pub enum ProblemResolution {
    Available {
        def: Box<PluginProblemTypeDef>,
        generation: u64,
        token: u64,
    },
    Incompatible,
    Unavailable,
}

/// One live (or settled) task row: the persisted record plus its
/// runtime slots. TS: `Task` (agent/plugin-workers.ts:67-79).
struct TaskState {
    record: Mutex<PluginTaskRecord>,
    cancel: CancellationToken,
    done: Notify,
    finished: AtomicBool,
    partial: Mutex<Option<Value>>,
    poisoned: Mutex<Option<String>>,
    closed: AtomicBool,
    fatal: Mutex<Option<String>>,
    listeners: Mutex<Vec<(u64, TaskListener)>>,
    created_ms: i64,
    batch_start: Mutex<usize>,
    last_partial_notify: Mutex<Option<std::time::Instant>>,
    partial_flush_pending: AtomicBool,
    partial_gen: AtomicU64,
}

impl TaskState {
    fn new(record: PluginTaskRecord) -> Self {
        let created_ms = parse_iso8601_ms(record.created_at()).unwrap_or_else(now_ms);
        let batch_start = record
            .0
            .get("messages")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(1);
        Self {
            record: Mutex::new(record),
            cancel: CancellationToken::new(),
            done: Notify::new(),
            finished: AtomicBool::new(false),
            partial: Mutex::new(None),
            poisoned: Mutex::new(None),
            closed: AtomicBool::new(false),
            fatal: Mutex::new(None),
            listeners: Mutex::new(Vec::new()),
            created_ms,
            batch_start: Mutex::new(batch_start),
            last_partial_notify: Mutex::new(None),
            partial_flush_pending: AtomicBool::new(false),
            partial_gen: AtomicU64::new(0),
        }
    }

    fn record_map(&self) -> Map<String, Value> {
        self.record.lock().unwrap().0.clone()
    }

    fn status(&self) -> String {
        self.record.lock().unwrap().status().to_string()
    }

    fn is_terminal(&self) -> bool {
        let status = self.status();
        status != "queued" && status != "running"
    }

    fn snapshot(&self) -> Value {
        let mut value = Value::Object(self.record_map());
        if let Some(partial) = self.partial.lock().unwrap().clone() {
            if let Value::Object(map) = &mut value {
                map.insert("partial".into(), partial);
            }
        }
        value
    }

    fn outcome(&self) -> Value {
        let record = self.record.lock().unwrap().clone();
        let mut m = Map::new();
        m.insert("id".into(), Value::String(record.id().to_string()));
        m.insert("status".into(), Value::String(record.status().to_string()));
        if record.status() == "succeeded" {
            m.insert(
                "result".into(),
                record.result().cloned().unwrap_or(Value::Null),
            );
        } else if let Some(error) = record.error() {
            m.insert("error".into(), error.clone());
        }
        Value::Object(m)
    }
}

const TIMEOUT_ERROR: (&str, &str) = ("timeout", "Worker task timed out");

/// Metadata-only live-task projection. TS:
/// `PluginWorkerActivityMetadata` (`src/agent/plugin-workers.ts:16-17`)
/// as retained by `pluginWorkerActivities` (`src/server/
/// plugin-worker-activity.ts:60-63`): queued/running rows only, never
/// prompts, inputs, transcripts or results.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkerActivity {
    pub task_id: String,
    pub definition_id: String,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
    pub activity: Option<String>,
    pub model: Option<Value>,
    pub usage: Option<Value>,
}

/// The per-plugin worker service: definition registry, durable task
/// records (`<plugin data>/tasks/`), acceptance-first start, and the
/// `submit_result` execution loop. One registry per plugin activation
/// (TS composes one service per activation, plugins.ts:70-74); the
/// host additionally owns one global registry as the P2
/// background-tool seam ([`PluginHost::global_workers`]).
///
/// TS: `createPluginWorkerService` (`src/agent/plugin-workers.ts`).
pub struct WorkerRegistry {
    app_inner: Weak<Inner>,
    plugin_id: String,
    data_directory: PathBuf,
    store: PluginTaskStore,
    signal: CancellationToken,
    definitions: Mutex<HashMap<String, Arc<WorkerDef>>>,
    tasks: Mutex<HashMap<String, Arc<TaskState>>>,
    order: Mutex<Vec<String>>,
    acceptance_error: Mutex<Option<String>>,
    disposed: AtomicBool,
    engine_override: Mutex<Option<EngineResolverOverride>>,
    on_change: Mutex<Vec<ChangeListener>>,
}

impl std::fmt::Debug for WorkerRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerRegistry")
            .field("plugin_id", &self.plugin_id)
            .finish_non_exhaustive()
    }
}

impl WorkerRegistry {
    fn empty(
        app_inner: Weak<Inner>,
        plugin_id: &str,
        data_directory: PathBuf,
        signal: CancellationToken,
    ) -> Arc<Self> {
        Arc::new(Self {
            store: PluginTaskStore::for_package_data_dir(&data_directory),
            app_inner,
            plugin_id: plugin_id.to_string(),
            data_directory,
            signal,
            definitions: Mutex::new(HashMap::new()),
            tasks: Mutex::new(HashMap::new()),
            order: Mutex::new(Vec::new()),
            acceptance_error: Mutex::new(None),
            disposed: AtomicBool::new(false),
            engine_override: Mutex::new(None),
            on_change: Mutex::new(Vec::new()),
        })
    }

    /// Construct (and load) one plugin's registry. Non-terminal
    /// persisted tasks are interrupted, never replayed. TS: service
    /// construction load (agent/plugin-workers.ts:136-143).
    pub fn new(
        app: App,
        plugin_id: &str,
        data_directory: PathBuf,
        signal: CancellationToken,
    ) -> Result<Arc<Self>, String> {
        let registry = Self::empty(
            Arc::downgrade(&app.inner),
            plugin_id,
            data_directory,
            signal,
        );
        let loaded = registry.store.list().map_err(|e| e.to_string())?;
        let mut seen_requests: Vec<String> = Vec::new();
        for record in loaded {
            if !valid_worker_id(record.id()) {
                return Err("Invalid task id".to_string());
            }
            if !valid_worker_id(record.definition_id()) {
                return Err("Invalid worker id".to_string());
            }
            if record.request_id().is_empty() {
                return Err("Invalid persisted worker requestId".to_string());
            }
            if seen_requests.iter().any(|r| r == record.request_id()) {
                return Err("Duplicate persisted task identity".to_string());
            }
            seen_requests.push(record.request_id().to_string());
            if registry.tasks.lock().unwrap().contains_key(record.id()) {
                return Err("Duplicate persisted task identity".to_string());
            }
            let task = Arc::new(TaskState::new(record));
            registry
                .tasks
                .lock()
                .unwrap()
                .insert(task.record.lock().unwrap().id().to_string(), task.clone());
            registry
                .order
                .lock()
                .unwrap()
                .push(task.record.lock().unwrap().id().to_string());
            if !task.is_terminal() {
                registry.finish(
                    &task,
                    "interrupted",
                    "interrupted",
                    "Task interrupted by restart; no work was replayed",
                )?;
            }
        }
        Ok(registry)
    }

    /// The host-global registry (background-tool seam, P2). It skips
    /// the per-plugin load sweep.
    pub(crate) fn new_global(app: App, data_directory: PathBuf) -> Arc<Self> {
        Self::empty(
            Arc::downgrade(&app.inner),
            "",
            data_directory,
            CancellationToken::new(),
        )
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    /// Inject a model resolver for worker runs (tests). Mirrors the
    /// TS `engineFor` seam; production resolves through the catalog.
    pub fn set_engine_resolver_override(&self, resolver: Option<EngineResolverOverride>) {
        *self.engine_override.lock().unwrap() = resolver;
    }

    /// Register an activity observer called with the full record after
    /// every durable save (persist-before-notify). TS: `onChange`
    /// (agent/plugin-workers.ts:94-98; the metadata projection is the
    /// observer's job).
    pub fn add_on_change(&self, listener: Arc<dyn Fn(&Value) + Send + Sync>) {
        self.on_change.lock().unwrap().push(listener);
    }

    fn app(&self) -> Result<App, String> {
        app_from_weak(&self.app_inner).ok_or_else(|| "app is gone".to_string())
    }

    /// Announce a worker-row projection change on the app event bus.
    /// parity: `activity-changed` emissions of the TS activity
    /// registration (src/server/plugin-worker-activity.ts:38,47,56 —
    /// row set / row delete / activation clear). The Rust projection
    /// is derived from live task records (`worker_activity`), so the
    /// emit rides the commits that change it; a gone app drops it.
    fn emit_activity_changed(&self) {
        if let Some(app) = app_from_weak(&self.app_inner) {
            app.emit(AppEvent::ActivityChanged);
        }
    }

    fn open_check(&self) -> Result<(), String> {
        if let Some(error) = self.acceptance_error.lock().unwrap().clone() {
            return Err(error);
        }
        if self.disposed.load(Ordering::SeqCst) || self.signal.is_cancelled() {
            return Err("Plugin workers are disabled or disposed".to_string());
        }
        Ok(())
    }

    fn notify(&self, task: &TaskState) {
        // A durable commit supersedes any coalesced partial flush
        // (TS `notify` clears the flush timer, agent/plugin-workers.ts:92).
        task.partial_gen.fetch_add(1, Ordering::SeqCst);
        *task.last_partial_notify.lock().unwrap() = Some(std::time::Instant::now());
        task.done.notify_waiters();
        let snapshot = task.snapshot();
        for listener in self.on_change.lock().unwrap().iter() {
            listener(&snapshot);
        }
        for (_, listener) in task.listeners.lock().unwrap().iter() {
            listener(snapshot.clone());
        }
    }

    /// 100 ms-coalesced partial-progress notification (TS: the flush
    /// timer set once per window on `message_update`,
    /// agent/plugin-workers.ts:206-208). Status commits notify
    /// immediately via [`Self::notify`]; only partial streaming
    /// progress rides this window.
    fn notify_partial(self: &Arc<Self>, task: &Arc<TaskState>) {
        if self.disposed.load(Ordering::SeqCst) || task.closed.load(Ordering::SeqCst) {
            return;
        }
        let now = std::time::Instant::now();
        let due = {
            let mut last = task.last_partial_notify.lock().unwrap();
            match *last {
                Some(t) if now.duration_since(t) < std::time::Duration::from_millis(100) => false,
                _ => {
                    *last = Some(now);
                    true
                }
            }
        };
        if due {
            task.done.notify_waiters();
            let snapshot = task.snapshot();
            for (_, listener) in task.listeners.lock().unwrap().iter() {
                listener(snapshot.clone());
            }
            // parity: agent/plugin-workers.ts:208 flushes through
            // `notify`, whose metadata callback re-sets the activity
            // row and emits (plugin-worker-activity.ts:56).
            self.emit_activity_changed();
            return;
        }
        if !task.partial_flush_pending.swap(true, Ordering::SeqCst) {
            if tokio::runtime::Handle::try_current().is_err() {
                task.partial_flush_pending.store(false, Ordering::SeqCst);
                return;
            }
            let gen = task.partial_gen.load(Ordering::SeqCst);
            let registry = self.clone();
            let task = task.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                task.partial_flush_pending.store(false, Ordering::SeqCst);
                if task.partial_gen.load(Ordering::SeqCst) != gen {
                    return; // a commit already notified.
                }
                if registry.disposed.load(Ordering::SeqCst) || task.closed.load(Ordering::SeqCst) {
                    return;
                }
                registry.notify_partial(&task);
            });
        }
    }

    /// Durably commit one record snapshot (TS `commit`,
    /// agent/plugin-workers.ts:107-130): stamp `updatedAt`, save, then
    /// notify. Storage failure poisons the task.
    fn commit(&self, task: &Arc<TaskState>, mut map: Map<String, Value>) -> Result<(), String> {
        if self.disposed.load(Ordering::SeqCst) || task.closed.load(Ordering::SeqCst) {
            return Err("Task writer is closed".to_string());
        }
        // Whether this task currently projects an activity row; the
        // terminal transition below deletes it (TS rows.delete,
        // plugin-worker-activity.ts:47 — emit only when a row went).
        let prev_live = matches!(task.status().as_str(), "queued" | "running");
        if let Some(poison) = task.poisoned.lock().unwrap().clone() {
            return Err(poison);
        }
        map.insert("updatedAt".into(), Value::String(now_iso()));
        let record = PluginTaskRecord(map);
        match self.store.save(&record) {
            Ok(()) => {}
            Err(e) => {
                let poison = format!("Plugin task storage failed: {e}");
                *task.poisoned.lock().unwrap() = Some(poison.clone());
                task.cancel.cancel();
                let next_status = record.status().to_string();
                let current_terminal = task.is_terminal();
                if !current_terminal {
                    let uncertain_success = next_status == "succeeded"
                        && self
                            .store
                            .get(record.id())
                            .map(|o| o.is_some_and(|r| r.status() == "succeeded"))
                            .unwrap_or(true);
                    if !uncertain_success {
                        let mut failed = task.record_map();
                        failed.insert("status".into(), Value::String("failed".to_string()));
                        failed.insert("completedAt".into(), Value::String(now_iso()));
                        let mut error = Map::new();
                        error.insert("code".into(), Value::String("storage_error".to_string()));
                        error.insert("message".into(), Value::String(poison.clone()));
                        failed.insert("error".into(), Value::Object(error));
                        if self.store.save(&PluginTaskRecord(failed.clone())).is_ok() {
                            *task.record.lock().unwrap() = PluginTaskRecord(failed);
                        }
                    }
                }
                self.notify(task);
                if prev_live {
                    self.emit_activity_changed();
                }
                return Err(poison);
            }
        }
        let terminal = {
            let status = record.status();
            status != "queued" && status != "running"
        };
        *task.record.lock().unwrap() = record;
        if terminal {
            task.finished.store(true, Ordering::SeqCst);
        }
        self.notify(task);
        // parity: plugin-worker-activity.ts:56 (queued/running row
        // set emits on every metadata notification) and :47
        // (terminal delete emits only when a row was present).
        if !terminal || prev_live {
            self.emit_activity_changed();
        }
        if terminal {
            task.done.notify_waiters();
        }
        Ok(())
    }

    /// TS `finish` (agent/plugin-workers.ts:131-135).
    fn finish(
        &self,
        task: &Arc<TaskState>,
        status: &str,
        code: &str,
        message: &str,
    ) -> Result<(), String> {
        if task.is_terminal() {
            return Ok(());
        }
        let mut map = task.record_map();
        map.insert("status".into(), Value::String(status.to_string()));
        let mut error = Map::new();
        error.insert("code".into(), Value::String(code.to_string()));
        error.insert("message".into(), Value::String(message.to_string()));
        map.insert("error".into(), Value::Object(error));
        map.insert("completedAt".into(), Value::String(now_iso()));
        self.commit(task, map)?;
        task.cancel.cancel();
        *task.partial.lock().unwrap() = None;
        Ok(())
    }

    fn expired(&self, task: &TaskState) -> bool {
        let record = task.record.lock().unwrap().clone();
        match record.0.get("timeoutMs").and_then(Value::as_i64) {
            Some(timeout) => now_ms() - task.created_ms >= timeout,
            None => false,
        }
    }

    /// TS `active()` (agent/plugin-workers.ts:154-157).
    fn active_check(&self, task: &Arc<TaskState>) -> Result<(), String> {
        let poisoned = task.poisoned.lock().unwrap().clone();
        if self.disposed.load(Ordering::SeqCst)
            || task.closed.load(Ordering::SeqCst)
            || poisoned.is_some()
            || task.cancel.is_cancelled()
            || task.status() != "running"
        {
            return Err(poisoned.unwrap_or_else(|| "Task is no longer running".to_string()));
        }
        if self.expired(task) {
            let _ = self.finish(task, "failed", TIMEOUT_ERROR.0, TIMEOUT_ERROR.1);
            return Err(TIMEOUT_ERROR.1.to_string());
        }
        Ok(())
    }

    fn task_by_id(&self, id: &str) -> Result<Arc<TaskState>, String> {
        if !valid_worker_id(id) {
            return Err("Invalid task id".to_string());
        }
        self.tasks
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| format!("Plugin task not found: {id}"))
    }

    /// Register a worker definition. TS: `register`
    /// (agent/plugin-workers.ts:251-258). The returned unregister
    /// interrupts unfinished tasks for the definition; records are
    /// retained, never replayed.
    pub fn register_def(self: &Arc<Self>, def: WorkerDef) -> Result<UnregisterFn, String> {
        self.open_check()?;
        if !valid_worker_id(&def.id) {
            return Err("Invalid worker id".to_string());
        }
        if self.definitions.lock().unwrap().contains_key(&def.id) {
            return Err(format!("Worker already registered: {}", def.id));
        }
        if let Some(schema) = &def.result_schema {
            // TS register runs `validatePluginSchema(resultSchema)`
            // (agent/plugin-workers.ts:255): malformed known keywords
            // throw `Malformed native schema at $…` at registration.
            lh_agent::plugin_contributions::validate_plugin_schema(schema)?;
        }
        let def = Arc::new(def);
        let id = def.id.clone();
        self.definitions
            .lock()
            .unwrap()
            .insert(id.clone(), def.clone());
        let registry = self.clone();
        Ok(Arc::new(move || {
            registry.unregister_def(&id, &def);
        }))
    }

    fn unregister_def(&self, id: &str, def: &Arc<WorkerDef>) {
        {
            let mut definitions = self.definitions.lock().unwrap();
            let same = definitions
                .get(id)
                .is_some_and(|current| Arc::ptr_eq(current, def));
            if !same {
                return;
            }
            definitions.remove(id);
        }
        let tasks: Vec<Arc<TaskState>> = self
            .tasks
            .lock()
            .unwrap()
            .values()
            .filter(|t| t.record.lock().unwrap().definition_id() == id && !t.is_terminal())
            .cloned()
            .collect();
        for task in tasks {
            if let Err(e) = self.finish(
                &task,
                "interrupted",
                "interrupted",
                "Worker definition unregistered",
            ) {
                tracing::warn!(plugin_id = %self.plugin_id, worker = %id, error = %e, "interrupting worker tasks on unregister failed");
            }
        }
    }

    /// Accept and persist one task (acceptance-first), then spawn its
    /// execution. Returns the queued record snapshot. TS: `start`
    /// (agent/plugin-workers.ts:259-290).
    pub fn start(
        self: &Arc<Self>,
        definition_id: &str,
        options: WorkerStartOptions,
    ) -> Result<Value, String> {
        self.open_check()?;
        if !valid_worker_id(definition_id) {
            return Err("Invalid worker id".to_string());
        }
        validate_worker_start(&options)?;
        // Dedupe by requestId across this registry's tasks.
        {
            let tasks = self.tasks.lock().unwrap();
            let existing = tasks
                .values()
                .find(|t| t.record.lock().unwrap().request_id() == options.request_id)
                .cloned();
            if let Some(existing) = existing {
                let record = existing.record.lock().unwrap().clone();
                let same_def = record.definition_id() == definition_id;
                let existing_options = accepted_from_record(&record);
                if !same_def
                    || canonical_json(&existing_options)
                        != canonical_json(&options.accepted_value())
                {
                    return Err(
                        "requestId was already used for a different worker request".to_string()
                    );
                }
                if existing.poisoned.lock().unwrap().is_some() && !existing.is_terminal() {
                    return Err(existing.poisoned.lock().unwrap().clone().unwrap());
                }
                return Ok(existing.snapshot());
            }
        }
        let def = self
            .definitions
            .lock()
            .unwrap()
            .get(definition_id)
            .cloned()
            .ok_or_else(|| format!("Worker definition unavailable: {definition_id}"))?;
        let now = now_iso();
        let mut map = options.accepted_value().as_object().unwrap().clone();
        map.insert("version".into(), Value::from(1));
        let id = uuid_v4();
        map.insert("id".into(), Value::String(id));
        map.insert(
            "definitionId".into(),
            Value::String(definition_id.to_string()),
        );
        map.insert("createdAt".into(), Value::String(now.clone()));
        map.insert("updatedAt".into(), Value::String(now));
        map.insert("status".into(), Value::String("queued".to_string()));
        map.insert(
            "messages".into(),
            Value::Array(vec![json!({
                "role": "user",
                "content": options.prompt,
                "timestamp": now_ms(),
            })]),
        );
        map.insert("turns".into(), Value::from(0));
        let record = PluginTaskRecord(map);
        // Acceptance storage failure latches: no further acceptance
        // (agent/plugin-workers.ts:271-274).
        if let Err(e) = self.store.save(&record) {
            let message = format!("Plugin task acceptance storage failed: {e}");
            *self.acceptance_error.lock().unwrap() = Some(message.clone());
            return Err(message);
        }
        let task = Arc::new(TaskState::new(record));
        self.tasks
            .lock()
            .unwrap()
            .insert(task.record.lock().unwrap().id().to_string(), task.clone());
        self.order
            .lock()
            .unwrap()
            .push(task.record.lock().unwrap().id().to_string());
        // Wall-clock timeout from acceptance (re-armed here; the
        // execution loop also checks expiry at every gate).
        if let Some(timeout) = options.timeout_ms {
            let registry = self.clone();
            let timed = task.clone();
            tokio::spawn(async move {
                loop {
                    if timed.is_terminal() || registry.disposed.load(Ordering::SeqCst) {
                        break;
                    }
                    let remaining = timeout - (now_ms() - timed.created_ms);
                    if remaining <= 0 {
                        let _ = registry.finish(&timed, "failed", TIMEOUT_ERROR.0, TIMEOUT_ERROR.1);
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(
                        remaining.min(60_000) as u64
                    ))
                    .await;
                }
            });
        }
        self.notify(&task);
        // parity: plugin-worker-activity.ts:56 — acceptance notifies
        // with `queued` metadata, which sets the row and emits.
        self.emit_activity_changed();
        let registry = self.clone();
        let execute_task = task.clone();
        tokio::spawn(async move {
            registry.execute(execute_task, def).await;
        });
        Ok(task.snapshot())
    }

    /// Live metadata rows for queued/running tasks (the activity
    /// dock projection; terminal tasks drop out). TS:
    /// `pluginWorkerActivities` (plugin-worker-activity.ts:60-63)
    /// over the metadata picked at agent/plugin-workers.ts:94-98.
    pub fn worker_activity(&self) -> Vec<WorkerActivity> {
        let order = self.order.lock().unwrap().clone();
        let tasks = self.tasks.lock().unwrap();
        let mut out = Vec::new();
        for id in &order {
            let Some(task) = tasks.get(id) else {
                continue;
            };
            let record = task.record.lock().unwrap().clone();
            let status = record.status().to_string();
            if status != "queued" && status != "running" {
                continue;
            }
            out.push(WorkerActivity {
                task_id: record.id().to_string(),
                definition_id: record.definition_id().to_string(),
                status,
                created_at: record.created_at().to_string(),
                updated_at: record.updated_at().to_string(),
                activity: record
                    .0
                    .get("activity")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                model: record.0.get("model").cloned(),
                usage: record.0.get("usage").cloned(),
            });
        }
        out
    }

    /// Detached snapshots of owned tasks, oldest first. TS: `list`.
    pub fn list(&self) -> Vec<Value> {
        let order = self.order.lock().unwrap().clone();
        let tasks = self.tasks.lock().unwrap();
        order
            .iter()
            .filter_map(|id| tasks.get(id))
            .map(|t| t.snapshot())
            .collect()
    }

    /// One detached snapshot. TS: `get`.
    pub fn get(&self, id: &str) -> Result<Value, String> {
        Ok(self.task_by_id(id)?.snapshot())
    }

    /// Subscribe to one task: immediate snapshot, then every commit.
    /// TS: `subscribe` (agent/plugin-workers.ts:293).
    pub fn subscribe(
        &self,
        id: &str,
        listener: Arc<dyn Fn(Value) + Send + Sync>,
    ) -> Result<UnregisterFn, String> {
        let task = self.task_by_id(id)?;
        if self.disposed.load(Ordering::SeqCst) {
            return Err("Plugin workers disposed".to_string());
        }
        let token = next_token();
        task.listeners
            .lock()
            .unwrap()
            .push((token, listener.clone()));
        listener(task.snapshot());
        Ok(Arc::new(move || {
            task.listeners.lock().unwrap().retain(|(t, _)| *t != token);
        }))
    }

    /// Resolve the terminal outcome (task failure is not an error).
    /// TS: `wait` (agent/plugin-workers.ts:294-303).
    pub async fn wait(&self, id: &str) -> Result<Value, String> {
        let task = self.task_by_id(id)?;
        loop {
            let notified = task.done.notified();
            tokio::pin!(notified);
            let _ = notified.as_mut().enable();
            if task.is_terminal() {
                return Ok(task.outcome());
            }
            if let Some(poison) = task.poisoned.lock().unwrap().clone() {
                if task.is_terminal() {
                    return Ok(task.outcome());
                }
                return Err(poison);
            }
            notified.await;
        }
    }

    /// Persist `cancelled` for unfinished work. TS: `cancel`.
    pub fn cancel(&self, id: &str) -> Result<(), String> {
        let task = self.task_by_id(id)?;
        if !task.is_terminal() {
            self.finish(&task, "cancelled", "cancelled", "Task cancelled")?;
        }
        Ok(())
    }

    /// Interrupt unfinished tasks, clear definitions, retain records.
    /// TS: `dispose` (agent/plugin-workers.ts:305-315).
    pub async fn dispose(&self) -> Result<(), String> {
        if self.disposed.load(Ordering::SeqCst) {
            return Ok(());
        }
        let mut failure: Option<String> = None;
        let tasks: Vec<Arc<TaskState>> = self.tasks.lock().unwrap().values().cloned().collect();
        for task in &tasks {
            if !task.is_terminal() {
                if let Err(e) = self.finish(
                    task,
                    "interrupted",
                    "interrupted",
                    "Task interrupted by plugin disposal",
                ) {
                    failure.get_or_insert(e);
                }
            }
            task.cancel.cancel();
            task.closed.store(true, Ordering::SeqCst);
            *task.partial.lock().unwrap() = None;
            task.listeners.lock().unwrap().clear();
            task.done.notify_waiters();
        }
        self.disposed.store(true, Ordering::SeqCst);
        self.definitions.lock().unwrap().clear();
        match failure {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Host shutdown hook: stop every unfinished task (see `dispose`).
    pub async fn stop_all(&self) {
        let _ = self.dispose().await;
    }

    async fn resolve_engine(
        &self,
        app: &App,
        model: &PluginModelSpec,
    ) -> Result<ModelSpec, String> {
        if let Some(resolver) = self.engine_override.lock().unwrap().clone() {
            if let Some(resolved) = resolver(model) {
                return Ok(resolved);
            }
        }
        resolve_plugin_model(app, model, None).await
    }

    async fn execute(self: Arc<Self>, task: Arc<TaskState>, def: Arc<WorkerDef>) {
        let outcome = self.execute_inner(&task, &def).await;
        if let Err(e) = outcome {
            if !task.is_terminal()
                && task.poisoned.lock().unwrap().is_none()
                && !self.disposed.load(Ordering::SeqCst)
            {
                let (code, message) = if self.expired(&task) {
                    TIMEOUT_ERROR
                } else {
                    ("run_error", e.as_str())
                };
                let _ = self.finish(&task, "failed", code, message);
            }
        }
        task.closed.store(true, Ordering::SeqCst);
        *task.partial.lock().unwrap() = None;
        self.notify(&task);
    }

    async fn execute_inner(
        self: &Arc<Self>,
        task: &Arc<TaskState>,
        def: &Arc<WorkerDef>,
    ) -> Result<(), String> {
        if self.disposed.load(Ordering::SeqCst) || task.is_terminal() {
            return Ok(());
        }
        {
            let mut map = task.record_map();
            map.insert("status".into(), Value::String("running".to_string()));
            map.insert("activity".into(), Value::String("starting".to_string()));
            self.commit(task, map)?;
        }
        self.active_check(task)?;
        let app = self.app()?;
        let record_model = {
            let record = task.record.lock().unwrap().clone();
            model_spec_from_record(&record)
        };
        let engine = self.resolve_engine(&app, &record_model).await?;
        self.active_check(task)?;
        // Definition tool admission (agent/plugin-workers.ts:166-175).
        let mut names: HashSet<String> = HashSet::from(["submit_result".to_string()]);
        let mut decls: Vec<ToolDecl> = Vec::new();
        for tool in &def.tools {
            if tool.decl.name.is_empty() {
                return Err("Worker tool name is required".to_string());
            }
            if !names.insert(tool.decl.name.clone()) {
                return Err(format!(
                    "Duplicate/reserved worker tool name: {}",
                    tool.decl.name
                ));
            }
            if !tool.decl.parameters.is_object() {
                return Err(format!(
                    "Invalid native plugin tool schema ({}): parameters must be an object",
                    tool.decl.name
                ));
            }
            decls.push(tool.decl.clone());
        }
        // Host-owned submit_result (agent/plugin-workers.ts:176-188).
        let mut submit_params = Map::new();
        submit_params.insert(
            "result".into(),
            def.result_schema
                .clone()
                .unwrap_or_else(|| Value::Bool(true)),
        );
        let mut submit_schema = Map::new();
        submit_schema.insert("type".into(), Value::String("object".to_string()));
        submit_schema.insert(
            "required".into(),
            Value::Array(vec![Value::String("result".to_string())]),
        );
        submit_schema.insert("properties".into(), Value::Object(submit_params));
        submit_schema.insert("additionalProperties".into(), Value::Bool(false));
        decls.push(ToolDecl {
            name: "submit_result".to_string(),
            label: "Submit result".to_string(),
            description: "Submit the final task result. Correct schema/semantic errors and retry if the result is rejected.".to_string(),
            parameters: Value::Object(submit_schema),
            execution_mode: Some("sequential".to_string()),
        });
        // Keep the batch cursor at the current transcript tail.
        {
            let count = task
                .record
                .lock()
                .unwrap()
                .0
                .get("messages")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(1);
            *task.batch_start.lock().unwrap() = count;
        }
        let messages = task
            .record
            .lock()
            .unwrap()
            .0
            .get("messages")
            .cloned()
            .unwrap_or_else(|| Value::Array(vec![]));
        let messages = messages.as_array().cloned().unwrap_or_default();
        let settings = app.inner.settings.load().unwrap_or_default();
        let concurrency = u32::try_from(settings.worker_request_concurrency()).unwrap_or(8);
        let params = AgentRunParams {
            run_id: new_id("run"),
            model: engine,
            system_prompt: def.instructions.clone(),
            tools: decls,
            messages,
            prompt: None,
            hooks: Hooks {
                finish_turn: false,
                prepare_arguments: true,
                context_updates: false,
                validate_context: false,
            },
            tool_execution: Some("sequential".to_string()),
            session_id: Some(new_id("run")),
            worker_concurrency: Some(concurrency),
            bypass_worker_admission: false,
            background: false,
        };
        let handler: Arc<dyn RunHandler> = Arc::new(WorkerHandler {
            registry: self.clone(),
            task: task.clone(),
            def: def.clone(),
        });
        let run_result = app.inner.pi.run_agent(params, handler).await;
        if let Some(fatal) = task.fatal.lock().unwrap().clone() {
            if !task.is_terminal() {
                let _ = self.finish(task, "failed", "run_error", &fatal);
            }
            return Ok(());
        }
        match run_result {
            Err(e) => Err(e.to_string()),
            Ok(_) => {
                if task.is_terminal() {
                    return Ok(());
                }
                self.active_check(task)?;
                let record = task.record.lock().unwrap().clone();
                // Provider error: pi-run throws the errored message's
                // text ("Subagent provider error" fallback), which the
                // worker catch surfaces as failed/run_error
                // (pi-run.ts:136-171; plugin-workers.ts:241-244).
                let provider_error = record
                    .0
                    .get("messages")
                    .and_then(Value::as_array)
                    .and_then(|messages| {
                        messages
                            .iter()
                            .rev()
                            .find(|m| m.get("role").and_then(Value::as_str) == Some("assistant"))
                    })
                    .filter(|m| m.get("stopReason").and_then(Value::as_str) == Some("error"))
                    .map(|m| {
                        m.get("errorMessage")
                            .and_then(Value::as_str)
                            .unwrap_or("Subagent provider error")
                            .to_string()
                    });
                if let Some(message) = provider_error {
                    self.finish(task, "failed", "run_error", &message)?;
                    return Ok(());
                }
                let max_turns = record.0.get("maxTurns").and_then(Value::as_i64);
                let turns = record.turns().unwrap_or(0);
                let exhausted = max_turns.is_some_and(|m| turns >= m);
                let (code, message) = if exhausted {
                    (
                        "max_turns",
                        "Worker exhausted maxTurns without an accepted result",
                    )
                } else {
                    ("no_result", "Worker finished without submitting a result")
                };
                self.finish(task, "failed", code, message)?;
                Ok(())
            }
        }
    }

    fn save_tool_result(&self, task: &Arc<TaskState>, message: Value) {
        let batch_start = *task.batch_start.lock().unwrap();
        let mut map = task.record_map();
        let mut messages = map
            .get("messages")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let tool_call_id = message
            .get("toolCallId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let existing = messages.iter().position(|m| {
            m.get("role").and_then(Value::as_str) == Some("toolResult")
                && m.get("toolCallId").and_then(Value::as_str) == Some(tool_call_id.as_str())
        });
        let existing = existing.filter(|idx| *idx > batch_start);
        match existing {
            Some(idx) => messages[idx] = message,
            None => messages.push(message),
        }
        map.insert("messages".into(), Value::Array(messages));
        let committed = match self.commit(task, map) {
            Ok(()) => true,
            Err(e) => {
                *task.fatal.lock().unwrap() = Some(e);
                task.cancel.cancel();
                false
            }
        };
        if committed {
            self.maybe_finish_max_turns(task);
        }
    }

    /// TS `finishTurn` maxTurns end (pi-run.ts:105-110): once the
    /// persisted turn count reaches `maxTurns` and the turn's tool
    /// batch is fully answered (or the turn made no calls), the task
    /// fails `max_turns` — unless a valid submit already succeeded
    /// the task inside that turn.
    fn maybe_finish_max_turns(&self, task: &Arc<TaskState>) {
        if task.is_terminal() {
            return;
        }
        let record = task.record.lock().unwrap().clone();
        let Some(max_turns) = record.0.get("maxTurns").and_then(Value::as_i64) else {
            return;
        };
        if record.turns().unwrap_or(0) < max_turns {
            return;
        }
        let messages = record
            .0
            .get("messages")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let Some(assistant_idx) = messages
            .iter()
            .rposition(|m| m.get("role").and_then(Value::as_str) == Some("assistant"))
        else {
            return;
        };
        let calls: Vec<String> = messages[assistant_idx]
            .get("content")
            .and_then(Value::as_array)
            .map(|content| {
                content
                    .iter()
                    .filter(|c| c.get("type").and_then(Value::as_str) == Some("toolCall"))
                    .filter_map(|c| c.get("id").and_then(Value::as_str).map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let batch_complete = calls.iter().all(|id| {
            messages[assistant_idx + 1..].iter().any(|m| {
                m.get("role").and_then(Value::as_str) == Some("toolResult")
                    && m.get("toolCallId").and_then(Value::as_str) == Some(id.as_str())
            })
        });
        if batch_complete {
            let _ = self.finish(
                task,
                "failed",
                "max_turns",
                "Worker exhausted maxTurns without an accepted result",
            );
        }
    }
}

/// The normalized accepted-options object read back from a persisted
/// record (for the requestId reuse compare).
fn accepted_from_record(record: &PluginTaskRecord) -> Value {
    let get = |key: &str| record.0.get(key).cloned().unwrap_or(Value::Null);
    let mut options = WorkerStartOptions {
        request_id: record.request_id().to_string(),
        input: get("input"),
        prompt: record.prompt().to_string(),
        model: model_spec_from_record(record),
        purpose: record
            .0
            .get("purpose")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        max_turns: record.0.get("maxTurns").and_then(Value::as_i64),
        options: record.0.get("options").cloned(),
        timeout_ms: record.0.get("timeoutMs").and_then(Value::as_i64),
    };
    // accepted_value drops an empty options object; mirror that here.
    if options
        .options
        .as_ref()
        .is_some_and(|o| o.as_object().is_some_and(|m| m.is_empty()))
    {
        options.options = None;
    }
    options.accepted_value()
}

fn model_spec_from_record(record: &PluginTaskRecord) -> PluginModelSpec {
    let model = record.0.get("model");
    PluginModelSpec {
        provider: model
            .and_then(|m| m.get("provider"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        id: model
            .and_then(|m| m.get("id"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        thinking_level: model
            .and_then(|m| m.get("thinkingLevel"))
            .and_then(Value::as_str)
            .map(str::to_string),
    }
}

/// Run handler for one worker execution: routes def tools and the
/// host-owned `submit_result`, and folds Pi events into the durable
/// record. TS: the execute/onEvent halves of plugin-workers.ts.
struct WorkerHandler {
    registry: Arc<WorkerRegistry>,
    task: Arc<TaskState>,
    def: Arc<WorkerDef>,
}

impl WorkerHandler {
    async fn execute_submit(&self, args: &Value) -> ToolResult {
        let Some(result) = args.get("result").cloned() else {
            return ToolResult::error("Task input/result must be finite JSON data", Value::Null);
        };
        if let Some(validate) = &self.def.validate {
            if let Err(e) = validate(&result) {
                // TS: the catch re-runs `active()` before returning the
                // correction feedback (agent/plugin-workers.ts:182).
                if let Err(active) = self.registry.active_check(&self.task) {
                    return ToolResult::error(active, Value::Null);
                }
                let mut r = ToolResult::text(e);
                r.details = Value::Null;
                r.is_error = true;
                return r;
            }
        }
        if let Some(schema) = &self.def.result_schema {
            if validate_against_schema(&result, schema).is_err() {
                return ToolResult::error("Result no longer satisfies its schema", Value::Null);
            }
        }
        if let Err(e) = self.registry.active_check(&self.task) {
            return ToolResult::error(e, Value::Null);
        }
        let mut map = self.task.record_map();
        map.insert("status".into(), Value::String("succeeded".to_string()));
        map.insert("result".into(), result);
        map.insert("completedAt".into(), Value::String(now_iso()));
        map.insert(
            "activity".into(),
            Value::String("result accepted".to_string()),
        );
        match self.registry.commit(&self.task, map) {
            Ok(()) => {
                let mut r = ToolResult::text("Task result accepted");
                r.details = Value::Null;
                r.terminate = Some(true);
                r
            }
            Err(e) => ToolResult::error(e, Value::Null),
        }
    }
}

#[async_trait::async_trait]
impl RunHandler for WorkerHandler {
    async fn execute_tool(&self, params: ToolExecuteParams) -> ToolResult {
        if let Err(e) = self.registry.active_check(&self.task) {
            return ToolResult::error(e, Value::Null);
        }
        if params.tool_name == "submit_result" {
            return self.execute_submit(&params.args).await;
        }
        let Some(tool) = self
            .def
            .tools
            .iter()
            .find(|t| t.decl.name == params.tool_name)
        else {
            return ToolResult::error(
                format!("Unknown tool: {}", params.tool_name),
                json!({"tool": params.tool_name, "toolCallId": params.tool_call_id}),
            );
        };
        (tool.execute)(params.tool_call_id.clone(), params.args.clone()).await
    }

    async fn convert_to_llm(&self, messages: Vec<Value>) -> Vec<Value> {
        lh_agent::to_llm_messages(&messages)
    }

    fn on_event(&self, event: Value) {
        let registry = &self.registry;
        let task = &self.task;
        if registry.disposed.load(Ordering::SeqCst)
            || task.closed.load(Ordering::SeqCst)
            || task.poisoned.lock().unwrap().is_some()
        {
            if let Some(poison) = task.poisoned.lock().unwrap().clone() {
                *task.fatal.lock().unwrap() = Some(poison);
            }
            return;
        }
        let ty = event.get("type").and_then(Value::as_str).unwrap_or("");
        match ty {
            "message_update" => {
                let message = event.get("message").cloned().unwrap_or(Value::Null);
                if lh_core::messages::role(&message) == "assistant" {
                    *task.partial.lock().unwrap() = Some(message);
                    registry.notify_partial(task);
                }
            }
            "message_end" => {
                let mut message = event.get("message").cloned().unwrap_or(Value::Null);
                // DD-2 (S2c): read admission, then strip before this
                // message is committed into the persisted task record.
                // parity: plugin-workers.ts:212 — spec DD-2 §5
                let usage_admitted = crate::turn::message_usage_admitted(&message);
                crate::turn::strip_usage_annotation_message(&mut message);
                match lh_core::messages::role(&message) {
                    "assistant" => {
                        *task.partial.lock().unwrap() = None;
                        {
                            let count = task
                                .record
                                .lock()
                                .unwrap()
                                .0
                                .get("messages")
                                .and_then(Value::as_array)
                                .map(Vec::len)
                                .unwrap_or(0);
                            *task.batch_start.lock().unwrap() = count;
                        }
                        // Duplicate tool-call ids fail the run.
                        let mut ids: Vec<String> = Vec::new();
                        let mut duplicate = false;
                        if let Some(blocks) = message.get("content").and_then(Value::as_array) {
                            for block in blocks {
                                if block.get("type").and_then(Value::as_str) == Some("toolCall") {
                                    let cid = block
                                        .get("id")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_string();
                                    if ids.contains(&cid) {
                                        duplicate = true;
                                    }
                                    ids.push(cid);
                                }
                            }
                        }
                        let stop_reason = message
                            .get("stopReason")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let usage = message.get("usage").cloned();
                        let admitted = stop_reason != "aborted"
                            && usage_admitted
                            && usage.as_ref().is_some_and(Value::is_object);
                        let mut map = task.record_map();
                        let mut messages = map
                            .get("messages")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        messages.push(message.clone());
                        map.insert("messages".into(), Value::Array(messages));
                        let turns = task.record.lock().unwrap().turns().unwrap_or(0) + 1;
                        map.insert("turns".into(), Value::from(turns));
                        if admitted {
                            if let Some(usage_value) = &usage {
                                let step = lh_core::jobs::pi_usage_to_step(usage_value);
                                let existing: Option<lh_core::jobs::JobUsage> = task
                                    .record
                                    .lock()
                                    .unwrap()
                                    .0
                                    .get("usage")
                                    .and_then(|u| serde_json::from_value(u.clone()).ok());
                                let stamp = format!(
                                    "{}:{}",
                                    message
                                        .get("provider")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default(),
                                    message
                                        .get("model")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                );
                                let accumulated =
                                    lh_core::jobs::accumulate_job_usage(existing, &stamp, &step);
                                if let Ok(value) = serde_json::to_value(&accumulated) {
                                    map.insert("usage".into(), value);
                                }
                            }
                        }
                        if let Err(e) = registry.commit(task, map) {
                            *task.fatal.lock().unwrap() = Some(e);
                            task.cancel.cancel();
                            return;
                        }
                        if admitted {
                            if let Some(usage_value) = &usage {
                                let record = task.record.lock().unwrap().clone();
                                let spec = model_spec_from_record(&record);
                                if let Err(e) = append_plugin_usage(
                                    &registry.data_directory,
                                    &spec,
                                    usage_value,
                                ) {
                                    let failure =
                                        format!("Plugin task accounting storage failed: {e}");
                                    let _ =
                                        registry.finish(task, "failed", "storage_error", &failure);
                                    *task.poisoned.lock().unwrap() = Some(failure.clone());
                                    *task.fatal.lock().unwrap() = Some(failure);
                                    task.cancel.cancel();
                                    registry.notify(task);
                                    return;
                                }
                            }
                        }
                        if duplicate {
                            let message_text = "Duplicate tool call IDs in response".to_string();
                            let _ = registry.finish(task, "failed", "run_error", &message_text);
                            *task.fatal.lock().unwrap() = Some(message_text);
                        } else {
                            // A call-less turn at the cap ends here; a
                            // tool turn ends when its batch completes
                            // (see save_tool_result).
                            registry.maybe_finish_max_turns(task);
                        }
                    }
                    "toolResult" => registry.save_tool_result(task, message),
                    _ => {}
                }
            }
            "tool_execution_start" => {
                if !task.is_terminal() {
                    let name = event
                        .get("toolName")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let mut map = task.record_map();
                    map.insert("activity".into(), Value::String(format!("tool: {name}")));
                    if let Err(e) = registry.commit(task, map) {
                        *task.fatal.lock().unwrap() = Some(e);
                        task.cancel.cancel();
                    }
                }
            }
            "tool_execution_end" => {
                let result = event.get("result").cloned().unwrap_or(Value::Null);
                let mut msg = Map::new();
                msg.insert("role".into(), Value::String("toolResult".to_string()));
                msg.insert(
                    "toolCallId".into(),
                    event.get("toolCallId").cloned().unwrap_or(Value::Null),
                );
                msg.insert(
                    "toolName".into(),
                    event.get("toolName").cloned().unwrap_or(Value::Null),
                );
                msg.insert(
                    "content".into(),
                    result
                        .get("content")
                        .cloned()
                        .unwrap_or_else(|| Value::Array(vec![])),
                );
                msg.insert(
                    "details".into(),
                    result.get("details").cloned().unwrap_or(Value::Null),
                );
                if let Some(u) = result.get("usage") {
                    if !u.is_null() {
                        msg.insert("usage".into(), u.clone());
                    }
                }
                msg.insert(
                    "isError".into(),
                    Value::Bool(
                        event
                            .get("isError")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    ),
                );
                if let Some(d) = event.get("durationMs") {
                    msg.insert("durationMs".into(), d.clone());
                }
                msg.insert("timestamp".into(), Value::from(now_ms()));
                registry.save_tool_result(task, Value::Object(msg));
            }
            _ => {}
        }
    }
}

// ─── background tools (P2a) ─────────────────────────────────────────────────
// parity: learnharness/src/server/plugin-background-tools.ts (whole file) —
// ack-now/result-steer-later over the worker service + the job store.
// `prepare`/`format` are synchronous in the native Rust model (TS allows
// promises; a native plugin's closures are plain fns here).

/// A formatted background presentation. TS:
/// `PluginBackgroundPresentation` (core/plugin-workers.ts:80-83).
#[derive(Debug, Clone, PartialEq)]
pub struct BackgroundPresentation {
    pub text: String,
    pub data: Option<Value>,
}

/// Derive worker start options from one tool call's input
/// (side-effect-free; the host supplies requestId and forces the
/// background purpose). TS: `prepare` (plugin-workers.ts:73-74).
pub type BackgroundPrepare = Arc<dyn Fn(Value) -> Result<WorkerStartOptions, String> + Send + Sync>;

/// Turn a terminal outcome into presentation text/data
/// (side-effect-free). TS: `format` (plugin-workers.ts:78).
pub type BackgroundFormat =
    Arc<dyn Fn(&Value) -> Result<BackgroundPresentation, String> + Send + Sync>;

/// A background-tool definition. TS: `PluginBackgroundTool`
/// (core/plugin-workers.ts:69-79) split into the native decl plus
/// host-owned linkage fields.
#[derive(Clone)]
pub struct BackgroundToolDef {
    pub plugin_id: String,
    pub tool_name: String,
    pub worker_id: String,
    pub label: Option<String>,
    pub decl: ToolDecl,
    pub prepare: BackgroundPrepare,
    pub format: BackgroundFormat,
}

impl std::fmt::Debug for BackgroundToolDef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackgroundToolDef")
            .field("plugin_id", &self.plugin_id)
            .field("tool_name", &self.tool_name)
            .field("worker_id", &self.worker_id)
            .finish_non_exhaustive()
    }
}

fn bg_patch(pairs: Vec<(&str, Value)>) -> Map<String, Value> {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    m
}

/// TS `requestId` derivation (plugin-background-tools.ts:95):
/// `"background_" + sha256hex(JSON.stringify([chatId, toolCallId]))`.
pub fn background_request_id(chat_id: &str, tool_call_id: &str) -> String {
    let serialized = serde_json::to_string(&json!([chat_id, tool_call_id])).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(serialized.as_bytes());
    format!("background_{}", hasher.hex_digest())
}

/// TS `acknowledge` (plugin-background-tools.ts:66-68).
fn background_acknowledge(job: &lh_core::jobs::JobRecord) -> ToolResult {
    let tool_name = job
        .plugin()
        .map(|m| m.tool_name)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "background tool".to_string());
    let mut r = ToolResult::text(format!(
        "Dispatched {tool_name} \u{2014} continue your turn. The result will arrive separately."
    ));
    r.details = json!({"jobId": job.id(), "dispatched": true});
    r
}

/// TS `taskOutcome` (plugin-background-tools.ts:52-56): the canonical
/// outcome of a terminal task snapshot, `None` while queued/running.
fn bg_task_outcome(snapshot: &Value) -> Option<Value> {
    let status = snapshot.get("status").and_then(Value::as_str).unwrap_or("");
    let id = snapshot.get("id").cloned().unwrap_or(Value::Null);
    match status {
        "succeeded" => Some(json!({
            "id": id,
            "status": "succeeded",
            "result": snapshot.get("result").cloned().unwrap_or(Value::Null),
        })),
        "queued" | "running" | "" => None,
        _ => {
            let error = snapshot.get("error").cloned().unwrap_or_else(|| {
                json!({
                    "code": if status == "failed" { "run_error" } else { status },
                    "message": format!("Worker {status}"),
                })
            });
            Some(json!({"id": id, "status": status, "error": error}))
        }
    }
}

/// TS `fallback` (plugin-background-tools.ts:57-65): the persisted
/// generic result, before (and independently of) author formatting.
fn bg_fallback_result(job: &lh_core::jobs::JobRecord, outcome: &Value) -> Value {
    let meta = job.plugin();
    let plugin_id = meta
        .as_ref()
        .map(|m| m.plugin_id.clone())
        .unwrap_or_default();
    let tool_name = meta
        .as_ref()
        .map(|m| m.tool_name.clone())
        .unwrap_or_default();
    let input = meta
        .as_ref()
        .and_then(|m| m.input.clone())
        .or_else(|| job.input().cloned())
        .unwrap_or(Value::Null);
    let status = outcome
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let text = if status == "succeeded" {
        format!(
            "Background tool {tool_name} completed successfully. Result:\n{}",
            serde_json::to_string(&outcome.get("result").cloned().unwrap_or(Value::Null))
                .unwrap_or_default()
        )
    } else {
        let message = outcome
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        format!("Background tool {tool_name} {status}: {message}")
    };
    let mut result = Map::new();
    result.insert("pluginId".into(), Value::String(plugin_id));
    result.insert("toolName".into(), Value::String(tool_name));
    result.insert("input".into(), input);
    result.insert("outcome".into(), outcome.clone());
    result.insert("text".into(), Value::String(text));
    Value::Object(result)
}

/// TS `deliver` (plugin-background-tools.ts:69-77): queue the result
/// steer only while the job's delivery is result/pending.
fn bg_deliver_result(app: &App, job: &lh_core::jobs::JobRecord, result: &Value) {
    let Some(current) = app.inner.jobs.get_job(job.id()) else {
        return;
    };
    let pending = current.delivery().is_some_and(|d| {
        d.kind == lh_core::jobs::DeliveryKind::Result
            && d.status == lh_core::jobs::DeliveryStatus::Pending
    });
    if !pending {
        return;
    }
    crate::jobs::deliver(app, lh_core::jobs::build_subagent_steer(&current, result));
}

/// TS `notifyFailure` (plugin-background-tools.ts:78-84).
fn bg_notify_failure(app: &App, job: &lh_core::jobs::JobRecord, error: &str) {
    let Some(current) = app.inner.jobs.get_job(job.id()) else {
        return;
    };
    if current.status() != "running" {
        return;
    }
    app.job_update(
        job.id(),
        &bg_patch(vec![
            ("status", json!("error")),
            ("error", json!(error)),
            ("activity", json!("delivery failed")),
            ("delivery", json!({"kind": "failure", "status": "pending"})),
        ]),
    );
    crate::jobs::deliver(app, lh_core::jobs::build_job_failure_steer(job, error));
}

struct BackgroundLink {
    finished: AtomicBool,
    unsubscribe: Mutex<Option<UnregisterFn>>,
}

/// The native background tool: acknowledges at once, links a durable
/// plugin job to a worker task, and delivers the formatted outcome
/// through the job steer path when the task settles. TS:
/// `createPluginBackgroundTool` (plugin-background-tools.ts:86-194).
pub struct BackgroundToolExecutor {
    app: App,
    workers: Arc<WorkerRegistry>,
    def: BackgroundToolDef,
    signal: CancellationToken,
    is_active: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl std::fmt::Debug for BackgroundToolExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackgroundToolExecutor")
            .field("tool_name", &self.def.tool_name)
            .field("worker_id", &self.def.worker_id)
            .finish_non_exhaustive()
    }
}

impl BackgroundToolExecutor {
    pub fn new(
        app: App,
        workers: Arc<WorkerRegistry>,
        def: BackgroundToolDef,
        signal: CancellationToken,
        is_active: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        Self {
            app,
            workers,
            def,
            signal,
            is_active,
        }
    }

    /// The native tool declaration to register for this tool.
    pub fn decl(&self) -> ToolDecl {
        self.def.decl.clone()
    }

    fn active(&self) -> bool {
        (self.is_active)() && !self.signal.is_cancelled()
    }

    fn cleanup_abort(&self, job_id: &str, done: &CancellationToken) {
        self.app.inner.job_runs.lock().unwrap().remove(job_id);
        done.cancel();
    }

    fn spawn_finish(
        self: &Arc<Self>,
        job: lh_core::jobs::JobRecord,
        outcome: Value,
        link: Arc<BackgroundLink>,
        abort_token: CancellationToken,
        done_token: CancellationToken,
    ) {
        let executor = self.clone();
        tokio::spawn(async move {
            executor
                .finish_outcome(&job, &outcome, &link, &abort_token, &done_token)
                .await;
        });
    }

    /// TS `finish` (plugin-background-tools.ts:124-167): persist the
    /// generic outcome BEFORE formatting, then format, persist the
    /// presentation, and deliver — exactly once.
    async fn finish_outcome(
        &self,
        job: &lh_core::jobs::JobRecord,
        outcome: &Value,
        link: &BackgroundLink,
        abort_token: &CancellationToken,
        done_token: &CancellationToken,
    ) {
        if link.finished.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Some(unsubscribe) = link.unsubscribe.lock().unwrap().take() {
            unsubscribe();
        }
        let app = &self.app;
        let job_id = job.id().to_string();
        let mut result = bg_fallback_result(job, outcome);
        let succeeded = outcome.get("status").and_then(Value::as_str) == Some("succeeded");
        let current = app.inner.jobs.get_job(&job_id);
        if current.as_ref().is_some_and(|j| j.status() != "running") {
            // Learner abort owns its separate durable notice; carry the
            // real outcome without replacing it or invoking authors.
            app.job_update(&job_id, &bg_patch(vec![("result", result.clone())]));
            self.cleanup_abort(&job_id, done_token);
            return;
        }
        let error_text = if succeeded {
            Value::Null
        } else {
            Value::String(
                outcome
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            )
        };
        let applied = app.job_update(
            &job_id,
            &bg_patch(vec![
                ("result", result.clone()),
                ("status", json!(if succeeded { "done" } else { "error" })),
                ("error", error_text),
                (
                    "activity",
                    json!(if succeeded { "finished" } else { "failed" }),
                ),
                ("delivery", json!({"kind": "result", "status": "pending"})),
            ]),
        );
        if applied.is_none() {
            bg_notify_failure(
                app,
                job,
                "Background result persistence failed: job update failed",
            );
            self.cleanup_abort(&job_id, done_token);
            return;
        }
        if self.signal.is_cancelled() || !self.active() {
            result.as_object_mut().unwrap().insert(
                "formatError".into(),
                Value::String("Plugin is disabled; using the persisted worker outcome".to_string()),
            );
        } else if !abort_token.is_cancelled() {
            match (self.def.format)(outcome) {
                Ok(presentation) => {
                    if presentation.text.trim().is_empty() {
                        result.as_object_mut().unwrap().insert(
                            "formatError".into(),
                            Value::String(
                                "Background formatter must return nonempty text".to_string(),
                            ),
                        );
                    } else {
                        let obj = result.as_object_mut().unwrap();
                        obj.insert("text".into(), Value::String(presentation.text));
                        if let Some(data) = presentation.data {
                            obj.insert("data".into(), data);
                        }
                    }
                }
                Err(e) => {
                    result
                        .as_object_mut()
                        .unwrap()
                        .insert("formatError".into(), Value::String(e));
                }
            }
        }
        let applied = app.job_update(&job_id, &bg_patch(vec![("result", result.clone())]));
        if applied.is_none() {
            // TS: the generic outcome is already committed; deliver it.
            if let Some(saved) = app.inner.jobs.get_job(&job_id) {
                if saved.result().is_some()
                    && saved
                        .delivery()
                        .is_some_and(|d| d.kind == lh_core::jobs::DeliveryKind::Result)
                {
                    let saved_result = saved.result().cloned().unwrap_or(Value::Null);
                    bg_deliver_result(app, &saved, &saved_result);
                }
            }
            self.cleanup_abort(&job_id, done_token);
            return;
        }
        if !abort_token.is_cancelled() {
            bg_deliver_result(app, job, &result);
        }
        self.cleanup_abort(&job_id, done_token);
    }

    /// Execute one background tool call: known-job ack, acceptance
    /// (never replaying `prepare` for a known requestId), durable
    /// job linkage, then the ack. TS execute (:89-193).
    pub async fn execute(
        self: &Arc<Self>,
        chat_id: &str,
        tool_call_id: &str,
        input: Value,
    ) -> Result<ToolResult, String> {
        let app = &self.app;
        if let Some(known) = app
            .inner
            .jobs
            .find_job_by_tool_call_id(chat_id, tool_call_id)
        {
            return Ok(background_acknowledge(&known));
        }
        if self.signal.is_cancelled() {
            return Err(
                "Background tool call aborted: plugin disabled or operation cancelled".to_string(),
            );
        }
        if !self.active() {
            return Err("Plugin is disabled".to_string());
        }
        let request_id = background_request_id(chat_id, tool_call_id);
        let mut snapshot = self
            .workers
            .list()
            .into_iter()
            .find(|t| t.get("requestId").and_then(Value::as_str) == Some(request_id.as_str()));
        if let Some(existing) = &snapshot {
            let wrong_worker = existing
                .get("definitionId")
                .and_then(Value::as_str)
                .is_some_and(|d| d != self.def.worker_id);
            let wrong_purpose =
                existing.get("purpose").and_then(Value::as_str) != Some("background");
            if wrong_worker || wrong_purpose {
                return Err(
                    "Background request identity belongs to a different worker or purpose"
                        .to_string(),
                );
            }
        }
        let options = match &snapshot {
            Some(_) => None,
            None => Some((self.def.prepare)(input.clone())?),
        };
        if let Some(accepted) = app
            .inner
            .jobs
            .find_job_by_tool_call_id(chat_id, tool_call_id)
        {
            return Ok(background_acknowledge(&accepted));
        }
        if self.signal.is_cancelled() {
            return Err(
                "Background tool call aborted before worker dispatch: plugin disabled or operation cancelled"
                    .to_string(),
            );
        }
        if !self.active() {
            return Err("Plugin disabled before worker dispatch".to_string());
        }
        let snapshot = match snapshot.take() {
            Some(existing) => existing,
            None => {
                let mut fresh = options.expect("prepare ran when no snapshot exists");
                fresh.request_id = request_id.clone();
                fresh.purpose = "background".to_string();
                self.workers.start(&self.def.worker_id, fresh)?
            }
        };
        let task_id = snapshot
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let activity = snapshot
            .get("activity")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                snapshot
                    .get("status")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            });
        let label = self
            .def
            .label
            .clone()
            .unwrap_or_else(|| self.def.decl.label.clone());
        let job = match app.job_create(lh_core::jobs::CreateJobInit {
            kind: "plugin".to_string(),
            chat_id: chat_id.to_string(),
            tool_call_id: tool_call_id.to_string(),
            input: Some(input.clone()),
            activity,
            plugin: Some(lh_core::jobs::PluginJobMetadata {
                plugin_id: self.def.plugin_id.clone(),
                tool_name: self.def.tool_name.clone(),
                worker_id: self.def.worker_id.clone(),
                request_id: request_id.clone(),
                task_id: Some(task_id.clone()),
                input: Some(input.clone()),
                label: (!label.is_empty()).then_some(label),
                extra: Map::new(),
            }),
        }) {
            Ok(job) => job,
            Err(e) => {
                let _ = self.workers.cancel(&task_id);
                return Err(e.to_string());
            }
        };
        // Register the abort controller (TS registerAbort): a learner
        // abort cancels the worker task cooperatively.
        let abort_token = CancellationToken::new();
        let done_token = CancellationToken::new();
        app.inner.job_runs.lock().unwrap().insert(
            job.id().to_string(),
            crate::jobs::JobRunEntry {
                run_id: new_id("run"),
                cancel: abort_token.clone(),
            },
        );
        {
            let workers = self.workers.clone();
            let task_id = task_id.clone();
            let abort_token = abort_token.clone();
            let done_token = done_token.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = abort_token.cancelled() => {
                        let _ = workers.cancel(&task_id);
                    }
                    _ = done_token.cancelled() => {}
                }
            });
        }
        let link = Arc::new(BackgroundLink {
            finished: AtomicBool::new(false),
            unsubscribe: Mutex::new(None),
        });
        // Linkage: subscription progress + terminal finish, with the
        // canonical waiter as the disposal-proof backstop (TS :168-191).
        let job_for_listener = job.clone();
        let listener_link = link.clone();
        let abort_for_listener = abort_token.clone();
        let done_for_listener = done_token.clone();
        let executor = self.clone();
        let subscribed = self.workers.subscribe(
            &task_id,
            Arc::new(move |snapshot: Value| {
                if listener_link.finished.load(Ordering::SeqCst) {
                    return;
                }
                // Progress: usage + activity while the job runs.
                let mut pairs: Vec<(&str, Value)> = Vec::new();
                if let Some(usage) = snapshot.get("usage") {
                    if !usage.is_null() {
                        pairs.push(("usage", usage.clone()));
                    }
                }
                let running = executor
                    .app
                    .inner
                    .jobs
                    .get_job(job_for_listener.id())
                    .is_some_and(|j| j.status() == "running");
                if running {
                    let activity = snapshot
                        .get("activity")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or_else(|| {
                            snapshot
                                .get("status")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                        });
                    if let Some(activity) = activity {
                        pairs.push(("activity", Value::String(activity)));
                    }
                }
                if !pairs.is_empty() {
                    executor
                        .app
                        .job_update(job_for_listener.id(), &bg_patch(pairs));
                }
                if let Some(outcome) = bg_task_outcome(&snapshot) {
                    executor.spawn_finish(
                        job_for_listener.clone(),
                        outcome,
                        listener_link.clone(),
                        abort_for_listener.clone(),
                        done_for_listener.clone(),
                    );
                }
            }),
        );
        match subscribed {
            Ok(unsubscribe) => {
                *link.unsubscribe.lock().unwrap() = Some(unsubscribe);
            }
            Err(e) => {
                bg_notify_failure(app, &job, &format!("Worker dispatch linkage failed: {e}"));
                self.cleanup_abort(job.id(), &done_token);
                return Ok(background_acknowledge(&job));
            }
        }
        {
            let executor = self.clone();
            let job = job.clone();
            let task_id = task_id.clone();
            let link = link.clone();
            let abort_token = abort_token.clone();
            let done_token = done_token.clone();
            tokio::spawn(async move {
                match executor.workers.wait(&task_id).await {
                    Ok(outcome) => {
                        executor
                            .finish_outcome(&job, &outcome, &link, &abort_token, &done_token)
                            .await;
                    }
                    Err(e) => {
                        if link.finished.swap(true, Ordering::SeqCst) {
                            return;
                        }
                        if let Some(unsubscribe) = link.unsubscribe.lock().unwrap().take() {
                            unsubscribe();
                        }
                        bg_notify_failure(
                            &executor.app,
                            &job,
                            &format!("Worker outcome unavailable: {e}"),
                        );
                        executor.cleanup_abort(job.id(), &done_token);
                    }
                }
            });
        }
        Ok(background_acknowledge(&job))
    }
}

/// Build a background tool executor. TS: `createPluginBackgroundTool`
/// (plugin-background-tools.ts:86), composed per activation in
/// plugins.ts:76-82 (pluginId bound from the manifest).
pub fn create_background_tool(
    app: App,
    workers: Arc<WorkerRegistry>,
    def: BackgroundToolDef,
    signal: CancellationToken,
    is_active: Arc<dyn Fn() -> bool + Send + Sync>,
) -> BackgroundToolExecutor {
    BackgroundToolExecutor::new(app, workers, def, signal, is_active)
}

/// Read the canonical task record for recovery, without activating
/// plugin code or creating data. TS `readPluginTaskRecord`
/// (plugin-task-records.ts:137-152) via plugins.ts:93.
fn bg_read_canonical_task(
    app: &App,
    meta: &lh_core::jobs::PluginJobMetadata,
) -> Result<Option<PluginTaskRecord>, String> {
    if !is_plugin_id(&meta.plugin_id) {
        return Ok(None);
    }
    let host = app.plugin_host();
    let roots = host.roots();
    let data_dir = if roots.core_ids.iter().any(|id| id == &meta.plugin_id) {
        roots.core_data_dir.join(&meta.plugin_id)
    } else {
        roots.community_dir.join(&meta.plugin_id).join("data")
    };
    let store = PluginTaskStore::for_package_data_dir(&data_dir);
    match &meta.task_id {
        Some(task_id) => store
            .read_by_task_id(task_id, Some(meta.request_id.as_str()))
            .map_err(|e| e.to_string()),
        None => {
            if meta.request_id.is_empty() {
                return Err("A task id or request id is required".to_string());
            }
            store
                .read_by_request_id(&meta.request_id)
                .map_err(|e| e.to_string())
        }
    }
}

/// Plugin job recovery: never calls the plugin, never prepares,
/// never respawns, never re-formats. TS `recoverPluginBackgroundJob`
/// (plugin-background-tools.ts:196-228). Wired into the jobs
/// recovery sweep's plugin branch (jobs.rs).
pub(crate) fn recover_plugin_background_job(app: &App, job: &lh_core::jobs::JobRecord) {
    if job.kind() != "plugin" {
        return;
    }
    let needs = job.status() == "running"
        || job.delivery().is_some_and(|d| {
            d.kind == lh_core::jobs::DeliveryKind::Result
                && d.status == lh_core::jobs::DeliveryStatus::Pending
        });
    if !needs {
        return;
    }
    let abort_token = CancellationToken::new();
    app.inner.job_runs.lock().unwrap().insert(
        job.id().to_string(),
        crate::jobs::JobRunEntry {
            run_id: new_id("run"),
            cancel: abort_token,
        },
    );
    let outcome = recover_plugin_background_inner(app, job);
    if let Err(message) = outcome {
        bg_notify_failure(app, job, &format!("Plugin job recovery failed: {message}"));
    }
    app.inner.job_runs.lock().unwrap().remove(job.id());
}

fn recover_plugin_background_inner(
    app: &App,
    job: &lh_core::jobs::JobRecord,
) -> Result<(), String> {
    let mut result: Option<Value> = job.result().cloned();
    if result.is_none() {
        let Some(meta) = job.plugin() else {
            return Err("Plugin job has no durable worker linkage".to_string());
        };
        let Some(task) = bg_read_canonical_task(app, &meta)? else {
            return Err("Canonical worker task is missing; no task was replayed".to_string());
        };
        let snapshot = task.as_value();
        let Some(outcome) = bg_task_outcome(&snapshot) else {
            return Err(format!(
                "Canonical worker task is unexpectedly {}; no task was replayed",
                task.status()
            ));
        };
        let fallback = bg_fallback_result(job, &outcome);
        let Some(current) = app.inner.jobs.get_job(job.id()) else {
            return Ok(());
        };
        if current.status() != "running" {
            return Ok(());
        }
        let mut patch = bg_patch(vec![]);
        if let Some(usage) = snapshot.get("usage") {
            patch.insert("usage".into(), usage.clone());
        }
        let mut next_meta = serde_json::to_value(&meta).unwrap_or(Value::Null);
        if let Value::Object(map) = &mut next_meta {
            map.insert("taskId".into(), Value::String(task.id().to_string()));
        }
        patch.insert("plugin".into(), next_meta);
        app.job_update(job.id(), &patch);
        result = Some(fallback);
    }
    let result = result.unwrap_or(Value::Null);
    let Some(current) = app.inner.jobs.get_job(job.id()) else {
        return Ok(());
    };
    if current.status() == "running" {
        let outcome = result.get("outcome").cloned().unwrap_or(Value::Null);
        let succeeded = outcome.get("status").and_then(Value::as_str) == Some("succeeded");
        let error_text = if succeeded {
            Value::Null
        } else {
            Value::String(
                outcome
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            )
        };
        app.job_update(
            job.id(),
            &bg_patch(vec![
                ("result", result.clone()),
                ("status", json!(if succeeded { "done" } else { "error" })),
                ("error", error_text),
                (
                    "activity",
                    json!(if succeeded { "finished" } else { "failed" }),
                ),
                ("delivery", json!({"kind": "result", "status": "pending"})),
            ]),
        );
    }
    bg_deliver_result(app, job, &result);
    Ok(())
}

// ─── native plugin trait & backend context ──────────────────────────────────

/// A compile-time native plugin. TS: `PluginBackendModule`
/// (`src/core/plugins.ts:197-202`): `activate` may return a cleanup
/// (here always a [`CleanupFn`]; use [`noop_cleanup`] when there is
/// none — the Rust analogue of TS's `void | PluginCleanup`).
pub trait NativePlugin: Send + Sync {
    fn id(&self) -> &str;
    fn activate(
        &self,
        ctx: PluginCtx,
    ) -> Pin<Box<dyn Future<Output = Result<CleanupFn, String>> + Send>>;
}

/// The backend activation context. TS: `PluginBackendContext`
/// (`src/core/plugins.ts:141-196`), composed per activation like
/// `createServices` (plugins.ts:59-88): inference, learning, workers
/// and the agents stub are created fresh for this activation and
/// scoped to its cancellation signal. The frontend-only `documents`
/// service has no backend counterpart and is omitted (P1b).
#[derive(Clone)]
pub struct PluginCtx {
    pub manifest: PluginManifest,
    pub directory: PathBuf,
    pub data_directory: PathBuf,
    pub signal: CancellationToken,
    pub learning: Arc<LearningFacade>,
    pub inference: Arc<InferenceFacade>,
    /// The persistent-conversations service for this activation.
    pub agents: Arc<crate::plugin_agents::AgentService>,
    /// This plugin's worker service for this activation.
    pub workers: Arc<WorkerRegistry>,
    pub events: EventsService,
    /// Cleanup registrations (field form of `cleanup()`; see
    /// [`PluginCtx::cleanup`]).
    pub cleanup_stack: CleanupStack,
    pub(crate) state: Arc<ActivationState>,
    pub(crate) app_inner: Weak<Inner>,
}

impl std::fmt::Debug for PluginCtx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginCtx")
            .field("id", &self.manifest.id)
            .finish_non_exhaustive()
    }
}

fn targets_validation(agents: &[AgentKind]) -> Result<(), String> {
    if agents.is_empty() {
        return Err(
            "Plugin contributions require explicit nonempty prober/teacher/practice targets"
                .to_string(),
        );
    }
    Ok(())
}

/// TS `localId` (`core/plugin-questions.ts:183`): `^[A-Za-z0-9_-]{1,128}$`.
fn local_type_id_ok(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// TS `prepareDefinition` (`core/plugin-questions.ts:329-358`):
/// definition laws with exact error strings, incompatible versions
/// deduplicated (`[...new Set(...)]`), and both schemas run through
/// `preparePluginQuestionSchema`. The Rust def carries typed hooks,
/// so the TS synchronous-function checks (validateQuestion /
/// validateAnswer must not be async/generator) have no analogue.
fn prepare_question_def(mut def: PluginQuestionTypeDef) -> Result<PluginQuestionTypeDef, String> {
    if !local_type_id_ok(&def.id) {
        return Err("Invalid plugin question type id".to_string());
    }
    if def.label.trim().is_empty() || def.contract_version == 0 {
        return Err("Invalid plugin question label, contractVersion or showThinking".to_string());
    }
    if def.probe.is_none() && def.teach.is_none() {
        return Err("Plugin question requires a probe or teach variant".to_string());
    }
    for (variant, spec) in [("probe", &def.probe), ("teach", &def.teach)] {
        if let Some(tool) = spec {
            if !is_valid_plugin_tool_name(&tool.tool_name) || tool.description.trim().is_empty() {
                return Err(format!("Invalid plugin question {variant} tool"));
            }
        }
    }
    if def
        .incompatible_contract_versions
        .iter()
        .any(|v| *v == 0 || *v == def.contract_version)
    {
        return Err("Invalid incompatibleContractVersions".to_string());
    }
    let mut seen: Vec<u64> = Vec::with_capacity(def.incompatible_contract_versions.len());
    def.incompatible_contract_versions.retain(|v| {
        if seen.contains(v) {
            false
        } else {
            seen.push(*v);
            true
        }
    });
    lh_core::plugin_questions::prepare_plugin_question_schema(&def.question_schema)?;
    lh_core::plugin_questions::prepare_plugin_question_schema(&def.answer_schema)?;
    Ok(def)
}

/// TS `preparePluginProblemType` (`core/plugin-problems.ts:118-126`)
/// over the question adapter (`questionAdapter`, :111-117): the
/// problem definition is validated as a question definition with
/// `showThinking: true`, `probe: tool`, validate/grade hooks mapped.
fn prepare_problem_def(mut def: PluginProblemTypeDef) -> Result<PluginProblemTypeDef, String> {
    let adapter = PluginQuestionTypeDef {
        id: def.id.clone(),
        label: def.label.clone(),
        contract_version: def.contract_version,
        incompatible_contract_versions: def.incompatible_contract_versions.clone(),
        show_thinking: true,
        question_schema: def.problem_schema.clone(),
        answer_schema: def.submission_schema.clone(),
        probe: Some(def.tool.clone()),
        teach: None,
        validate_question: def.validate_problem.clone(),
        validate_answer: def.validate_submission.clone(),
        grade_answer: def.process_submission.clone(),
    };
    let prepared = prepare_question_def(adapter)?;
    let mut seen: Vec<u64> = Vec::with_capacity(prepared.incompatible_contract_versions.len());
    def.incompatible_contract_versions = prepared
        .incompatible_contract_versions
        .into_iter()
        .filter(|v| {
            if seen.contains(v) {
                false
            } else {
                seen.push(*v);
                true
            }
        })
        .collect();
    Ok(def)
}

impl PluginCtx {
    fn require_live(&self) -> Result<(), String> {
        if self.signal.is_cancelled() || self.state.is_invalidated() {
            return Err("Plugin activation is no longer active".to_string());
        }
        Ok(())
    }

    /// Register resource cleanup for deactivation. A cleanup
    /// registered after expiry still runs. TS: plugin-host.ts:309-319.
    pub fn cleanup(&self, f: CleanupFn) {
        self.cleanup_stack.register(f);
    }

    /// Add system-prompt text for selected agent kinds. TS:
    /// plugin-host.ts:330-337.
    pub fn register_instructions(
        &self,
        agents: &[AgentKind],
        text: &str,
    ) -> Result<UnregisterFn, String> {
        self.require_live()?;
        targets_validation(agents)?;
        if text.trim().is_empty() {
            return Err("Plugin instructions must contain nonempty text".to_string());
        }
        let token = self
            .state
            .add_instruction(agents.to_vec(), text.to_string());
        let state = self.state.clone();
        Ok(Arc::new(move || state.remove_instruction(token)))
    }

    /// Register native tools for selected agent kinds (collected at
    /// activation; see the module deviation note). TS:
    /// plugin-host.ts:338-345 (factory checked per turn there).
    pub fn register_tools(
        &self,
        agents: &[AgentKind],
        tools: Vec<PluginToolContribution>,
    ) -> Result<UnregisterFn, String> {
        self.require_live()?;
        targets_validation(agents)?;
        for tool in &tools {
            if !is_valid_plugin_tool_name(&tool.decl.name) {
                return Err("Invalid native plugin tool name (letter/underscore first, letters/digits/_/-, max 64 characters)".to_string());
            }
        }
        let token = self.state.add_tools(agents.to_vec(), tools);
        let state = self.state.clone();
        Ok(Arc::new(move || state.remove_tools(token)))
    }

    /// Register one plugin question type. The definition laws are
    /// TS `preparePluginQuestionType` (core/plugin-questions.ts:
    /// 329-358) with its exact error strings; a duplicate id throws
    /// `Duplicate plugin question type: {id}` (plugin-host.ts:349).
    /// TS: `registerQuestionType` (plugin-host.ts:346-360).
    pub fn register_question_type(
        &self,
        def: PluginQuestionTypeDef,
    ) -> Result<UnregisterFn, String> {
        self.require_live()?;
        let def = prepare_question_def(def)?;
        if self.state.has_question(&def.id) {
            return Err(format!("Duplicate plugin question type: {}", def.id));
        }
        let token = self.state.add_question(def);
        let state = self.state.clone();
        Ok(Arc::new(move || state.remove_question(token)))
    }

    /// Register one plugin problem type. TS prepare runs the
    /// question adapter (`preparePluginProblemType`,
    /// core/plugin-problems.ts:118-126), so definition errors keep
    /// the question wording; a duplicate id throws
    /// `Duplicate plugin problem type: {id}` (plugin-host.ts:364).
    /// TS: `registerProblemType` (plugin-host.ts:361-375).
    pub fn register_problem_type(&self, def: PluginProblemTypeDef) -> Result<UnregisterFn, String> {
        self.require_live()?;
        let prepared = prepare_problem_def(def)?;
        if self.state.has_problem(&prepared.id) {
            return Err(format!("Duplicate plugin problem type: {}", prepared.id));
        }
        let token = self.state.add_problem(prepared);
        let state = self.state.clone();
        Ok(Arc::new(move || state.remove_problem(token)))
    }

    /// Register a named operation for the frontend call bridge.
    /// Invalid/duplicate names throw. TS: plugin-host.ts:376-384.
    pub fn handle(&self, name: &str, handler: PluginHandler) -> Result<UnregisterFn, String> {
        self.require_live()?;
        if !is_valid_plugin_operation_id(name) {
            return Err("Invalid plugin operation id or handler".to_string());
        }
        if self.state.has_handler(name) {
            return Err(format!("Duplicate plugin operation: {name}"));
        }
        let token = self.state.add_handler(name.to_string(), handler);
        let state = self.state.clone();
        Ok(Arc::new(move || state.remove_handler(token)))
    }

    /// The background-tool factory for this activation. TS:
    /// `createServices.createBackgroundTool` (plugins.ts:76-82) —
    /// pluginId is bound from the manifest (any `def.plugin_id` is
    /// replaced), `isActive` is the activation signal.
    pub fn create_background_tool(
        &self,
        mut def: BackgroundToolDef,
    ) -> Result<BackgroundToolExecutor, String> {
        self.require_live()?;
        def.plugin_id = self.manifest.id.clone();
        let app = app_from_weak(&self.app_inner).ok_or_else(|| "app is gone".to_string())?;
        let signal = self.signal.clone();
        let active_signal = self.signal.clone();
        Ok(BackgroundToolExecutor::new(
            app,
            self.workers.clone(),
            def,
            signal,
            Arc::new(move || !active_signal.is_cancelled()),
        ))
    }
}

// ─── host roots & package records ───────────────────────────────────────────

/// The four reserved Core plugin ids. TS: `core-plugins.json`
/// (spec 05 §2.6).
pub const CORE_PLUGIN_IDS: [&str; 4] = [
    "flashcards",
    "coding-questions",
    "drawing-pad",
    "rich-code-blocks",
];

/// App version for the manifest compatibility gate. TS reads
/// `packageJson.version` (`src/server/plugins.ts:55`); the gate must
/// compare against the TS app's version (0.8.0 at the pinned oracle),
/// NOT this crate's version. Bump in lockstep with oracle bumps.
pub const APP_VERSION: &str = "0.8.0";

/// Where the host looks for packages and data. TS: `PluginHost
/// Dependencies` (plugin-host.ts:39-55) + `plugins.ts:27-34`.
#[derive(Debug, Clone)]
pub struct HostRoots {
    /// App-bundled flat built packages (`core-plugins/<id>/`).
    pub core_dir: PathBuf,
    /// Community packages root (`<data>/plugins/`; each package's
    /// code lives in `<id>/dist/`).
    pub community_dir: PathBuf,
    /// The learning-data root (parent of `plugins/`, holder of
    /// `plugins-state.json`).
    pub data_dir: PathBuf,
    /// Core plugin data root (`<data>/core-plugin-data/`).
    pub core_data_dir: PathBuf,
    pub app_version: String,
    pub core_ids: Vec<String>,
}

impl HostRoots {
    /// Production roots for a data dir: core code beside the
    /// executable (`<exe dir>/core-plugins`), community and core-data
    /// under the data dir.
    pub fn for_data_dir(data_dir: &Path) -> Self {
        let core_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("core-plugins")))
            .unwrap_or_else(|| PathBuf::from("core-plugins"));
        Self {
            core_dir,
            community_dir: data_dir.join("plugins"),
            data_dir: data_dir.to_path_buf(),
            core_data_dir: data_dir.join("core-plugin-data"),
            app_version: APP_VERSION.to_string(),
            core_ids: CORE_PLUGIN_IDS.iter().map(|s| s.to_string()).collect(),
        }
    }
}

/// A skipped community package colliding with a reserved Core id.
/// TS: `conflicts` (plugin-host.ts:745).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PluginConflict {
    pub id: String,
    pub error: String,
}

/// One served plugin asset. TS: `asset()` return (plugin-host.ts:892-907).
#[derive(Debug, Clone)]
pub struct AssetData {
    pub bytes: Vec<u8>,
    pub content_type: String,
}

struct LoadedPlugin {
    state: Arc<ActivationState>,
    cleanup: Arc<CleanupStack>,
    signal: CancellationToken,
    generation: u64,
    workers: Arc<WorkerRegistry>,
    agents: Arc<crate::plugin_agents::AgentService>,
}

struct Package {
    info: PluginInfo,
    /// Kept for audit/parity with TS `Package.rootDirectory`; the
    /// snapshot files are what serving reads this wave.
    #[allow(dead_code)]
    root_directory: PathBuf,
    directory: PathBuf,
    files: Arc<Vec<(String, Vec<u8>)>>,
    loaded: Option<Arc<LoadedPlugin>>,
    ever_activated: bool,
    restart: Option<String>,
    blocked: bool,
    contribution_warning: Option<String>,
}

const COMMUNITY_STAGE_PREFIX: &str = ".catalog-stage-";
const NO_NATIVE_MESSAGE: &str =
    "Plugin backend is not executable in this build (no native implementation registered)";

/// The plugin host. TS: `createPluginHost` (plugin-host.ts:198-921)
/// narrowed to the P1b native skeleton (see module docs).
pub struct PluginHost {
    app_inner: Weak<Inner>,
    roots: HostRoots,
    state_store: PluginsStateStore,
    native: Mutex<HashMap<String, Arc<dyn NativePlugin>>>,
    packages: Mutex<HashMap<String, Package>>,
    conflicts: Mutex<Vec<PluginConflict>>,
    community_enabled: Mutex<bool>,
    community_mode_error: Mutex<Option<String>>,
    initialized: AtomicBool,
    management: tokio::sync::Mutex<()>,
    generation: AtomicU64,
    notifications: broadcast::Sender<PluginNotification>,
    engine_override: Arc<Mutex<Option<EngineResolverOverride>>>,
    global_workers: Arc<WorkerRegistry>,
    /// Per-package bootstrap task-sweep failures (`Task recovery
    /// failed: …`), surfaced on the package's info error. TS:
    /// `installationErrors` (plugins.ts:53,98-100).
    installation_errors: Mutex<HashMap<String, String>>,
}

impl std::fmt::Debug for PluginHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginHost")
            .field("community_dir", &self.roots.community_dir)
            .finish_non_exhaustive()
    }
}

impl PluginHost {
    pub fn new(app: App, roots: HostRoots) -> Self {
        let state_store = PluginsStateStore::new(&roots.data_dir);
        let global_workers =
            WorkerRegistry::new_global(app.clone(), roots.community_dir.join(".host-workers"));
        let (notifications, _) = broadcast::channel(256);
        let host = Self {
            app_inner: Arc::downgrade(&app.inner),
            roots,
            state_store,
            native: Mutex::new(HashMap::new()),
            packages: Mutex::new(HashMap::new()),
            conflicts: Mutex::new(Vec::new()),
            community_enabled: Mutex::new(false),
            community_mode_error: Mutex::new(None),
            initialized: AtomicBool::new(false),
            management: tokio::sync::Mutex::new(()),
            generation: AtomicU64::new(0),
            notifications,
            engine_override: Arc::new(Mutex::new(None)),
            global_workers,
            installation_errors: Mutex::new(HashMap::new()),
        };
        // Exclusive bootstrap task sweep BEFORE any activation,
        // including disabled packages (plugins.ts:96-100): every
        // queued/running task record is interrupted with the
        // server-restart wording (the store sweep's own message —
        // distinct from the per-activation service wording). Runs
        // once here because `new` is the host construction point;
        // per-package failures are recorded, never fatal.
        host.bootstrap_task_sweep();
        host
    }

    /// The exclusive server-bootstrap task sweep. TS:
    /// `recoverPluginTaskRecords` (plugin-task-records.ts:157-184)
    /// via plugins.ts:98-100 — community folder ids plus the core
    /// ids; each package's whole store validates before any rewrite.
    fn bootstrap_task_sweep(&self) {
        let core_ids: HashSet<String> = self.roots.core_ids.iter().cloned().collect();
        let mut ids: Vec<String> = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&self.roots.community_dir) {
            for entry in entries.flatten() {
                let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                    continue;
                };
                if name.starts_with(COMMUNITY_STAGE_PREFIX) || core_ids.contains(&name) {
                    continue;
                }
                let is_dir_or_link = entry
                    .file_type()
                    .map(|t| t.is_dir() || t.is_symlink())
                    .unwrap_or(false);
                if is_dir_or_link {
                    ids.push(name);
                }
            }
        }
        ids.extend(self.roots.core_ids.iter().cloned());
        let now = now_iso();
        for id in ids {
            if !is_plugin_id(&id) {
                continue;
            }
            let tasks_dir = if core_ids.contains(&id) {
                self.roots.core_data_dir.join(&id).join("tasks")
            } else {
                self.roots
                    .community_dir
                    .join(&id)
                    .join("data")
                    .join("tasks")
            };
            let store = PluginTaskStore::new(&tasks_dir);
            if let Err(e) = store.recovery_sweep(&now) {
                self.installation_errors
                    .lock()
                    .unwrap()
                    .insert(id, format!("Task recovery failed: {e}"));
            }
        }
    }

    /// Bootstrap task-recovery failures by plugin id (empty when the
    /// sweep was clean).
    pub fn installation_errors(&self) -> HashMap<String, String> {
        self.installation_errors.lock().unwrap().clone()
    }

    fn app(&self) -> App {
        app_from_weak(&self.app_inner).expect("plugin host outlived its app")
    }

    pub fn roots(&self) -> &HostRoots {
        &self.roots
    }

    /// Register one compile-time native plugin implementation.
    pub fn register_native(&self, plugin: Arc<dyn NativePlugin>) {
        let id = plugin.id().to_string();
        self.native.lock().unwrap().insert(id, plugin);
    }

    /// Whether a native implementation is registered for `id`
    /// (the P1b executable gate).
    pub fn native_registered(&self, id: &str) -> bool {
        self.native.lock().unwrap().contains_key(id)
    }

    /// Inject the inference/worker model resolver seam (tests).
    pub fn set_engine_resolver_override(&self, resolver: Option<EngineResolverOverride>) {
        *self.engine_override.lock().unwrap() = resolver;
    }

    /// The host-global worker registry (P2 background-tool seam).
    pub fn global_workers(&self) -> Arc<WorkerRegistry> {
        self.global_workers.clone()
    }

    /// The live per-plugin agents service for a loaded plugin.
    pub fn agent_service_for(
        &self,
        plugin_id: &str,
    ) -> Option<Arc<crate::plugin_agents::AgentService>> {
        self.packages
            .lock()
            .unwrap()
            .get(plugin_id)
            .and_then(|p| p.loaded.as_ref().map(|l| l.agents.clone()))
    }

    /// The live per-plugin worker registry for a loaded plugin.
    pub fn worker_registry_for(&self, plugin_id: &str) -> Option<Arc<WorkerRegistry>> {
        self.packages
            .lock()
            .unwrap()
            .get(plugin_id)
            .and_then(|p| p.loaded.as_ref().map(|l| l.workers.clone()))
    }

    pub fn community_enabled(&self) -> bool {
        *self.community_enabled.lock().unwrap()
    }

    pub fn community_mode_error(&self) -> Option<String> {
        self.community_mode_error.lock().unwrap().clone()
    }

    pub fn conflicts(&self) -> Vec<PluginConflict> {
        self.conflicts.lock().unwrap().clone()
    }

    /// Sorted current package infos (no rescan). TS: `list`
    /// (plugin-host.ts:746-749).
    pub fn list_cached(&self) -> Vec<PluginInfo> {
        let packages = self.packages.lock().unwrap();
        let mut infos: Vec<PluginInfo> = packages.values().map(|p| p.info.clone()).collect();
        infos.sort_by(|a, b| a.id.cmp(&b.id));
        infos
    }

    fn read_state(&self) -> Result<lh_core::plugins::PluginsState, HostError> {
        self.state_store
            .read()
            .map_err(|e| HostError::internal(e.to_string()))
    }

    fn write_state(&self, state: &lh_core::plugins::PluginsState) -> Result<(), HostError> {
        self.state_store
            .write(state)
            .map_err(|e| HostError::internal(e.to_string()))
    }

    fn get_package(&self, id: &str) -> Result<PackageRef, HostError> {
        let packages = self.packages.lock().unwrap();
        match packages.get(id) {
            Some(pkg) => Ok(PackageRef {
                id: id.to_string(),
                origin: pkg.info.origin,
                info: pkg.info.clone(),
                loaded: pkg.loaded.clone(),
                blocked: pkg.blocked,
                restart: pkg.restart.clone(),
            }),
            None => Err(HostError::not_found(format!("Unknown plugin: {id}"))),
        }
    }

    /// Scan both roots and refresh package infos (discovery),
    /// activating newly-seen enabled native plugins. TS: `refresh`
    /// + `discover` (plugin-host.ts:472-522,864).
    ///
    /// A corrupt state file refuses (never reset).
    pub async fn discover(&self) -> Result<Vec<PluginInfo>, HostError> {
        let _mgmt = self.management.lock().await;
        self.discover_locked(true).await
    }

    /// `discover` alias used by `App::list_plugins`.
    pub async fn list_plugins(&self) -> Result<Vec<PluginInfo>, HostError> {
        self.discover().await
    }

    async fn discover_locked(&self, resume_community: bool) -> Result<Vec<PluginInfo>, HostError> {
        let state = self.read_state()?;
        if !self.initialized.swap(true, Ordering::SeqCst) {
            *self.community_enabled.lock().unwrap() = state.community_enabled;
        }
        // Ensure the community root exists (TS initialize mkdirs it).
        if std::fs::symlink_metadata(&self.roots.community_dir).is_err() {
            std::fs::create_dir_all(&self.roots.community_dir)
                .map_err(|e| HostError::internal(e.to_string()))?;
        }
        let community_enabled = self.community_enabled();
        let core_ids: HashSet<String> = self.roots.core_ids.iter().cloned().collect();
        // Community folder ids (directories or symlinks, TS :475-479).
        let mut community_ids: Vec<String> = Vec::new();
        match std::fs::read_dir(&self.roots.community_dir) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                        continue;
                    };
                    if name.starts_with(COMMUNITY_STAGE_PREFIX) {
                        continue;
                    }
                    let is_dir_or_link = entry
                        .file_type()
                        .map(|t| t.is_dir() || t.is_symlink())
                        .unwrap_or(false);
                    if is_dir_or_link {
                        community_ids.push(name);
                    }
                }
            }
            Err(e) => return Err(HostError::internal(e.to_string())),
        }
        let mut conflicts: Vec<PluginConflict> = community_ids
            .iter()
            .filter(|id| core_ids.contains(*id))
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .map(|id| PluginConflict {
                error: format!(
                    "Community package {id} was skipped: this ID is reserved for a Core plugin. Its files were not changed."
                ),
                id,
            })
            .collect();
        conflicts.sort_by(|a, b| a.id.cmp(&b.id));
        *self.conflicts.lock().unwrap() = conflicts;
        // Retained catalog roots (data-only, dist removed) are not
        // packages (TS :463-468,481).
        let retained = |id: &str| -> bool {
            if state.catalog_install(id).is_none() {
                return false;
            }
            let root = self.roots.community_dir.join(id);
            std::fs::symlink_metadata(&root).is_ok_and(|m| m.is_dir())
                && !root.join("dist").exists()
        };
        let mut ids: HashSet<String> = HashSet::new();
        for id in &community_ids {
            if !core_ids.contains(id) && !retained(id) {
                ids.insert(id.clone());
            }
        }
        for id in &self.roots.core_ids {
            ids.insert(id.clone());
        }
        let mut sorted_ids: Vec<String> = ids.iter().cloned().collect();
        sorted_ids.sort();
        let mut to_activate: Vec<String> = Vec::new();
        for id in &sorted_ids {
            let origin = if core_ids.contains(id) {
                PluginOrigin::Core
            } else {
                PluginOrigin::Community
            };
            let root = if origin == PluginOrigin::Core {
                self.roots.core_dir.join(id)
            } else {
                self.roots.community_dir.join(id)
            };
            let directory = if origin == PluginOrigin::Core {
                root.clone()
            } else {
                root.join("dist")
            };
            let candidate = snapshot_package(&root, id, &self.roots.app_version, origin);
            let (candidate_info, candidate_files) = match &candidate {
                Ok(snap) => (snap.info.clone(), Some(snap.files.clone())),
                Err(error) => (PluginInfo::blocked(id.clone(), origin, error.clone()), None),
            };
            let candidate_blocked = candidate.is_err();
            // Existing package handling (TS :493-507).
            let mut handled_existing = false;
            {
                let mut packages = self.packages.lock().unwrap();
                if let Some(current) = packages.get_mut(id) {
                    let current_blocked_no_manifest =
                        current.blocked && current.info.manifest.is_none();
                    if !current_blocked_no_manifest {
                        handled_existing = true;
                        if candidate_info.revision != current.info.revision
                            || candidate_info.error.is_some()
                        {
                            let restart = match &candidate_info.error {
                                Some(e) => {
                                    format!("Restart required: plugin package changed ({e})")
                                }
                                None => "Restart required: plugin package changed".to_string(),
                            };
                            current.info.error = Some(
                                [Some(restart.clone()), current.contribution_warning.clone()]
                                    .into_iter()
                                    .flatten()
                                    .collect::<Vec<_>>()
                                    .join("; "),
                            );
                            current.restart = Some(restart);
                            current.info.restart_required = Some(true);
                        }
                    }
                }
            }
            if handled_existing {
                continue;
            }
            // New package (or replacement of a blocked-no-manifest one).
            let mut info = candidate_info;
            if let Some(recovery_error) = self.installation_errors.lock().unwrap().get(id).cloned()
            {
                info.error = Some(match &info.error {
                    Some(existing) => format!("{existing}; {recovery_error}"),
                    None => recovery_error,
                });
            }
            if let Some(install) = state.catalog_install(id) {
                if !info.revision.is_empty() && install.revision == info.revision {
                    info.repository = Some(install.repository);
                }
            }
            let mut enabled =
                state.is_enabled(id) && (origin == PluginOrigin::Core || community_enabled);
            if !candidate_blocked && !self.native_registered(id) {
                // Discovered but not executable in this build (P1b).
                enabled = false;
                info.enabled = false;
                info.status = PluginStatus::Disabled;
                info.error = Some(NO_NATIVE_MESSAGE.to_string());
            } else {
                info.enabled = enabled;
            }
            let package = Package {
                info,
                root_directory: root,
                directory,
                files: candidate_files.unwrap_or_else(|| Arc::new(Vec::new())),
                loaded: None,
                ever_activated: false,
                restart: None,
                blocked: candidate_blocked,
                contribution_warning: None,
            };
            let should_activate =
                enabled && !candidate_blocked && (origin == PluginOrigin::Core || resume_community);
            self.packages.lock().unwrap().insert(id.clone(), package);
            if should_activate {
                to_activate.push(id.clone());
            }
        }
        // Removed packages (TS :518-521).
        {
            let mut packages = self.packages.lock().unwrap();
            for (id, pkg) in packages.iter_mut() {
                if !ids.contains(id) {
                    pkg.restart = Some("Restart required: plugin package removed".to_string());
                    pkg.info.error = Some(
                        [
                            pkg.restart.clone().unwrap_or_default(),
                            pkg.contribution_warning.clone().unwrap_or_default(),
                        ]
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join("; "),
                    );
                    pkg.info.restart_required = Some(true);
                }
            }
        }
        for id in to_activate {
            self.activate_locked(&id).await;
        }
        Ok(self.list_cached())
    }

    fn data_directory_for(&self, id: &str, origin: PluginOrigin) -> Result<PathBuf, String> {
        let core_location = CorePluginDataLocation {
            directory: self.roots.core_data_dir.clone(),
            ids: self.roots.core_ids.clone(),
        };
        let origin_arg = match origin {
            PluginOrigin::Core => PluginDataOrigin::Core(&core_location),
            PluginOrigin::Community => PluginDataOrigin::Community,
        };
        let dir =
            lh_store::safe_plugin_data_directory(&self.roots.community_dir, id, origin_arg, true)
                .map_err(|e| e.to_string())?;
        dir.ok_or_else(|| "Unsafe plugin data directory".to_string())
    }

    /// Activate one package if it has a native implementation and is
    /// not already loaded. Activation faults land in `info.error`
    /// (status `error`); other plugins are unaffected. Management
    /// lock must be held. TS: `activate` (plugin-host.ts:296-458).
    async fn activate_locked(&self, id: &str) {
        let (manifest, origin, directory) = {
            let mut packages = self.packages.lock().unwrap();
            let Some(pkg) = packages.get_mut(id) else {
                return;
            };
            if pkg.loaded.is_some() {
                return;
            }
            if pkg.blocked || pkg.restart.is_some() || pkg.info.manifest.is_none() {
                pkg.info.status = PluginStatus::Error;
                return;
            }
            (
                pkg.info.manifest.clone().unwrap(),
                pkg.info.origin,
                pkg.directory.clone(),
            )
        };
        let Some(plugin) = self.native.lock().unwrap().get(id).cloned() else {
            let mut packages = self.packages.lock().unwrap();
            if let Some(pkg) = packages.get_mut(id) {
                pkg.info.enabled = false;
                pkg.info.status = PluginStatus::Error;
                pkg.info.error = Some(NO_NATIVE_MESSAGE.to_string());
            }
            return;
        };
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let signal = CancellationToken::new();
        let cleanup: Arc<CleanupStack> = Arc::new(CleanupStack::new());
        let state = Arc::new(ActivationState::new());
        let app = self.app();
        // Per-activation services, plugins.ts:59-74 composition order:
        // inference first, then workers over the same engine seam.
        let data_directory = match self.data_directory_for(id, origin) {
            Ok(dir) => dir,
            Err(e) => {
                let mut packages = self.packages.lock().unwrap();
                if let Some(pkg) = packages.get_mut(id) {
                    pkg.info.status = PluginStatus::Error;
                    pkg.info.error = Some(e);
                }
                return;
            }
        };
        let workers =
            match WorkerRegistry::new(app.clone(), id, data_directory.clone(), signal.clone()) {
                Ok(workers) => workers,
                Err(e) => {
                    let mut packages = self.packages.lock().unwrap();
                    if let Some(pkg) = packages.get_mut(id) {
                        pkg.info.status = PluginStatus::Error;
                        pkg.info.error = Some(e);
                    }
                    return;
                }
            };
        // The agents service loads (interrupting any `running`
        // records) before activation, mirroring plugins.ts:61-65
        // composition order (inference → agents → workers).
        let agents = match crate::plugin_agents::AgentService::new_with_engine_override(
            app.clone(),
            id,
            data_directory.clone(),
            signal.clone(),
            self.engine_override.clone(),
        ) {
            Ok(agents) => agents,
            Err(e) => {
                let mut packages = self.packages.lock().unwrap();
                if let Some(pkg) = packages.get_mut(id) {
                    pkg.info.status = PluginStatus::Error;
                    pkg.info.error = Some(e);
                }
                return;
            }
        };
        let learning = Arc::new(LearningFacade {
            app_inner: Arc::downgrade(&app.inner),
        });
        let inference = Arc::new(InferenceFacade {
            app_inner: Arc::downgrade(&app.inner),
            data_directory: data_directory.clone(),
            signal: signal.clone(),
            engine_override: self.engine_override.clone(),
        });
        let events = EventsService {
            plugin_id: id.to_string(),
            signal: signal.clone(),
            notifications: self.notifications.clone(),
            app_events: app.inner.events.clone(),
        };
        // plugins.ts:64 — agents-changed live notification.
        {
            let events_for_agents = events.clone();
            agents.add_on_change(Arc::new(move || {
                if !events_for_agents.signal.is_cancelled() {
                    let _ = events_for_agents.emit("agents-changed", None);
                }
            }));
        }
        let ctx = PluginCtx {
            manifest,
            directory,
            data_directory,
            signal: signal.clone(),
            learning,
            inference,
            agents: agents.clone(),
            workers: workers.clone(),
            events,
            cleanup_stack: (*cleanup).clone(),
            state: state.clone(),
            app_inner: Arc::downgrade(&app.inner),
        };
        {
            let mut packages = self.packages.lock().unwrap();
            if let Some(pkg) = packages.get_mut(id) {
                pkg.ever_activated = true;
            }
        }
        let result = plugin.activate(ctx).await;
        match result {
            Err(error) => {
                state.invalidate();
                signal.cancel();
                let failures = cleanup.run_all().await;
                let _ = workers.dispose().await;
                let _ = agents.dispose().await;
                let mut packages = self.packages.lock().unwrap();
                if let Some(pkg) = packages.get_mut(id) {
                    pkg.loaded = None;
                    pkg.info.status = PluginStatus::Error;
                    pkg.info.error = Some(
                        [error]
                            .into_iter()
                            .chain(failures.iter().map(|f| format!("Cleanup: {f}")))
                            .collect::<Vec<_>>()
                            .join("; "),
                    );
                }
            }
            Ok(returned) => {
                cleanup.register(returned);
                if signal.is_cancelled() || state.is_invalidated() {
                    let _ = cleanup.run_all().await;
                    let _ = workers.dispose().await;
                    let _ = agents.dispose().await;
                    let mut packages = self.packages.lock().unwrap();
                    if let Some(pkg) = packages.get_mut(id) {
                        pkg.loaded = None;
                        pkg.info.status = PluginStatus::Disabled;
                    }
                    return;
                }
                let loaded = Arc::new(LoadedPlugin {
                    state,
                    cleanup,
                    signal,
                    generation,
                    workers,
                    agents,
                });
                let mut packages = self.packages.lock().unwrap();
                if let Some(pkg) = packages.get_mut(id) {
                    pkg.loaded = Some(loaded);
                    pkg.info.status = PluginStatus::Active;
                    pkg.info.enabled = true;
                    pkg.info.error = None;
                    pkg.contribution_warning = None;
                }
            }
        }
    }

    /// Fence and tear down one loaded activation. Management lock
    /// must be held. Returns cleanup failure texts (empty normally).
    async fn deactivate_locked(&self, id: &str) -> Vec<String> {
        let loaded = {
            let mut packages = self.packages.lock().unwrap();
            packages.get_mut(id).and_then(|pkg| pkg.loaded.take())
        };
        let Some(loaded) = loaded else {
            return Vec::new();
        };
        // Invalidate callbacks BEFORE cleanup runs (plugin-host.ts:232).
        loaded.state.invalidate();
        loaded.signal.cancel();
        let mut failures = loaded.cleanup.run_all().await;
        if let Err(e) = loaded.workers.dispose().await {
            failures.push(e);
        }
        if let Err(e) = loaded.agents.dispose().await {
            failures.push(e);
        }
        failures
    }

    /// Enable or disable one package. TS: `setEnabled`
    /// (plugin-host.ts:828-863): state persists before activation;
    /// community-off and restart-required are 409s; unknown ids 404.
    pub async fn set_enabled(&self, id: &str, enabled: bool) -> Result<PluginInfo, HostError> {
        let _mgmt = self.management.lock().await;
        // Fresh discovery first so revision changes surface in this
        // call (TS relies on the preceding list/refresh scan).
        self.discover_locked(true).await?;
        if !is_plugin_id(id) {
            return Err(HostError::bad_request("Invalid plugin enable request"));
        }
        let pkg = self.get_package(id)?;
        if enabled && pkg.origin == PluginOrigin::Community && !self.community_enabled() {
            return Err(HostError::conflict("Community plugins are off."));
        }
        if enabled && pkg.info.restart_required() {
            return Err(HostError::conflict(pkg.restart.clone().unwrap_or_else(
                || "Restart required before enabling this build".to_string(),
            )));
        }
        let mut state = self.read_state()?;
        state.set_enabled(id, enabled);
        self.write_state(&state)?;
        if enabled && pkg.loaded.is_some() {
            return Ok(pkg.info);
        }
        {
            let mut packages = self.packages.lock().unwrap();
            if let Some(pkg) = packages.get_mut(id) {
                pkg.info.enabled = enabled;
            }
        }
        if !enabled {
            let failures = self.deactivate_locked(id).await;
            let mut packages = self.packages.lock().unwrap();
            if let Some(pkg) = packages.get_mut(id) {
                pkg.contribution_warning = None;
                let blocked_error = pkg.info.error.clone();
                pkg.info.status = if !failures.is_empty() || pkg.blocked {
                    PluginStatus::Error
                } else {
                    PluginStatus::Disabled
                };
                pkg.info.error = if !failures.is_empty() {
                    Some(format!("Cleanup: {}", failures.join("; ")))
                } else if pkg.blocked {
                    blocked_error
                } else {
                    pkg.restart.clone()
                };
            }
        } else {
            self.discover_locked(true).await?;
            self.activate_locked(id).await;
        }
        Ok(self.get_package(id)?.info)
    }

    /// Toggle Community mode. Disabling fences admission and cancels
    /// every community generation BEFORE persisting (TS
    /// `disableCommunity`, plugin-host.ts:552-579); enabling persists
    /// then resumes enabled community plugins.
    pub async fn set_community_enabled(&self, enabled: bool) -> Result<(), HostError> {
        let _mgmt = self.management.lock().await;
        if !enabled {
            // Fence admission BEFORE any state read/persist (TS
            // :556-566): a corrupt state file must not leave community
            // code running in this process.
            *self.community_enabled.lock().unwrap() = false;
            let community_ids: Vec<String> = {
                let mut packages = self.packages.lock().unwrap();
                let mut ids = Vec::new();
                for (id, pkg) in packages.iter_mut() {
                    if pkg.info.origin == PluginOrigin::Community {
                        pkg.info.enabled = false;
                        if !pkg.blocked {
                            pkg.info.status = PluginStatus::Disabled;
                        }
                        if let Some(loaded) = &pkg.loaded {
                            loaded.state.invalidate();
                            loaded.signal.cancel();
                        }
                        ids.push(id.clone());
                    }
                }
                ids
            };
            // Run cleanups for every fenced generation, then persist
            // (TS starts the retirements before the persist at
            // :566-575; awaiting them here keeps the same observable
            // end state, including on a persist failure).
            for id in community_ids {
                let failures = self.deactivate_locked(&id).await;
                let mut packages = self.packages.lock().unwrap();
                if let Some(pkg) = packages.get_mut(&id) {
                    pkg.info.status = if !failures.is_empty() || pkg.blocked {
                        PluginStatus::Error
                    } else {
                        PluginStatus::Disabled
                    };
                    if !failures.is_empty() {
                        pkg.info.error = Some(format!("Cleanup: {}", failures.join("; ")));
                    }
                }
            }
            let persist = (|| -> Result<(), String> {
                let mut state = self.read_state().map_err(|e| e.message)?;
                if state.community_enabled {
                    state.community_enabled = false;
                    self.write_state(&state).map_err(|e| e.message)?;
                }
                Ok(())
            })();
            if let Err(e) = persist {
                let message = format!("Community plugins are off in this process, but Restricted mode could not be saved: {e}. They may resume after restart; retry saving Restricted mode before restarting.");
                *self.community_mode_error.lock().unwrap() = Some(message.clone());
                return Err(HostError::internal(message));
            }
            *self.community_mode_error.lock().unwrap() = None;
            return Ok(());
        }
        self.discover_locked(false).await?;
        if self.community_enabled() {
            return Ok(());
        }
        let mut state = self.read_state()?;
        state.community_enabled = true;
        self.write_state(&state)?;
        *self.community_mode_error.lock().unwrap() = None;
        *self.community_enabled.lock().unwrap() = true;
        self.discover_locked(true).await?;
        // Previously-discovered packages keep their pre-toggle info
        // rows, so resume the persisted-enabled ones explicitly.
        // TS: `resumeCommunity` (plugin-host.ts:523-532).
        let state = self.read_state()?;
        let to_resume: Vec<String> = {
            let mut packages = self.packages.lock().unwrap();
            let mut ids = Vec::new();
            for (id, pkg) in packages.iter_mut() {
                let resumable = pkg.info.origin == PluginOrigin::Community
                    && state.is_enabled(id)
                    && pkg.loaded.is_none()
                    && !pkg.blocked
                    && pkg.restart.is_none();
                if resumable {
                    pkg.info.enabled = true;
                    ids.push(id.clone());
                }
            }
            ids
        };
        for id in to_resume {
            if self.community_enabled() {
                self.activate_locked(&id).await;
            }
        }
        Ok(())
    }

    /// Call one loaded plugin operation. TS: `call`
    /// (plugin-host.ts:865-873): unknown plugin 404, disabled 409,
    /// bad operation id 400, unknown operation 404; `undefined`
    /// results become `null`.
    pub async fn call(
        &self,
        id: &str,
        operation: &str,
        input: Option<Value>,
    ) -> Result<Value, HostError> {
        let pkg = self.get_package(id)?;
        let loaded = match &pkg.loaded {
            Some(loaded) if pkg.info.enabled => loaded.clone(),
            _ => {
                return Err(HostError::conflict("Plugin is disabled or unavailable"));
            }
        };
        if loaded.signal.is_cancelled() || loaded.state.is_invalidated() {
            return Err(HostError::conflict("Plugin is disabled or unavailable"));
        }
        if !is_valid_plugin_operation_id(operation) {
            return Err(HostError::bad_request("Invalid plugin operation id"));
        }
        let Some(handler) = loaded.state.handler(operation) else {
            return Err(HostError::not_found(format!(
                "Unknown plugin operation: {operation}"
            )));
        };
        handler(input.unwrap_or(Value::Null))
            .await
            .map_err(HostError::internal)
    }

    /// Serve one allowlisted asset file from the discovered package
    /// snapshot. TS: `asset` (plugin-host.ts:892-907).
    pub fn asset(&self, id: &str, segments: &[String]) -> Result<AssetData, HostError> {
        let pkg = self.get_package(id)?;
        let manifest = pkg.info.manifest.clone();
        let (files, loaded_ok) = {
            let packages = self.packages.lock().unwrap();
            match packages.get(id) {
                Some(p) => (
                    p.files.clone(),
                    p.loaded.is_some() && p.info.status == PluginStatus::Active,
                ),
                None => (Arc::new(Vec::new()), false),
            }
        };
        let Some(manifest) = manifest else {
            return Err(HostError::conflict(
                "Plugin assets are disabled or unavailable",
            ));
        };
        if !pkg.info.enabled || !loaded_ok || pkg.blocked {
            return Err(HostError::conflict(
                "Plugin assets are disabled or unavailable",
            ));
        }
        if segments.is_empty() || !segments.iter().all(|s| safe_segment(s)) {
            return Err(HostError::bad_request("Invalid plugin asset path"));
        }
        let file = segments.join("/");
        let is_entry = segments.len() == 1
            && (manifest.main.as_deref() == Some(file.as_str())
                || manifest.styles.as_deref() == Some(file.as_str()));
        let is_asset = segments.len() > 1 && segments[0] == "assets";
        if !is_entry && !is_asset {
            return Err(HostError::not_found("Plugin asset is not allowlisted"));
        }
        if segments.iter().any(|s| s == "data")
            || manifest.backend.as_deref() == Some(file.as_str())
        {
            return Err(HostError::not_found("Private plugin file"));
        }
        let Some((_, bytes)) = files.iter().find(|(name, _)| name == &file) else {
            return Err(HostError::not_found("Unknown plugin asset"));
        };
        let ext = file
            .rsplit('.')
            .next()
            .map(|e| format!(".{}", e.to_lowercase()))
            .unwrap_or_default();
        let content_type = match ext.as_str() {
            ".js" => "text/javascript; charset=utf-8",
            ".css" => "text/css; charset=utf-8",
            ".json" => "application/json; charset=utf-8",
            ".svg" => "image/svg+xml",
            ".png" => "image/png",
            ".jpg" | ".jpeg" => "image/jpeg",
            ".gif" => "image/gif",
            ".webp" => "image/webp",
            ".woff" => "font/woff",
            ".woff2" => "font/woff2",
            ".ico" => "image/x-icon",
            ".txt" => "text/plain; charset=utf-8",
            _ => "application/octet-stream",
        };
        Ok(AssetData {
            bytes: bytes.clone(),
            content_type: content_type.to_string(),
        })
    }

    /// The per-turn contributions snapshot for one agent kind (the
    /// P1b surface; turn execution uses [`Self::contributions_full`]
    /// for the generation tokens).
    pub fn contributions(
        &self,
        kind: AgentKind,
        reserved: &HashSet<String>,
    ) -> PluginContributions {
        self.contributions_full(kind, reserved).contributions
    }

    /// The per-turn contributions snapshot with generation tokens.
    /// TS: `agentContributions` (plugin-host.ts:607-712): packages in
    /// id order, loaded+enabled only, whole-package drop on any error
    /// (with a visible `info.error` warning), reserved-name collisions
    /// included. Synthesized question tools build for the turn's
    /// variant only (probe→prober, teach→teacher, plugin-host.ts:
    /// 664-676) and problem tools for practice (:678-688); a build or
    /// schema failure drops the WHOLE package, instructions included.
    pub fn contributions_full(
        &self,
        kind: AgentKind,
        reserved: &HashSet<String>,
    ) -> PluginTurnContributions {
        let mut result = PluginContributions::default();
        let mut generations: HashMap<String, (String, u64)> = HashMap::new();
        let mut names: HashSet<String> = reserved.clone();
        let ids: Vec<String> = {
            let packages = self.packages.lock().unwrap();
            let mut ids: Vec<String> = packages.keys().cloned().collect();
            ids.sort();
            ids
        };
        for id in ids {
            // Capture this package's registrations before any factory work.
            let snapshot = {
                let packages = self.packages.lock().unwrap();
                let Some(pkg) = packages.get(&id) else {
                    continue;
                };
                let Some(loaded) = &pkg.loaded else {
                    continue;
                };
                if !pkg.info.enabled
                    || loaded.signal.is_cancelled()
                    || loaded.state.is_invalidated()
                {
                    continue;
                }
                Some((
                    loaded.clone(),
                    loaded.state.instructions_snapshot(),
                    loaded.state.tools_snapshot(),
                    loaded.state.questions_snapshot(),
                    loaded.state.problems_snapshot(),
                    pkg.restart.clone(),
                ))
            };
            let Some((
                loaded,
                instructions,
                tool_entries,
                question_entries,
                problem_entries,
                restart,
            )) = snapshot
            else {
                continue;
            };
            let outcome = (|| -> ContributionOutcome {
                let texts: Vec<String> = instructions
                    .iter()
                    .filter(|e| e.agents.contains(&kind))
                    .map(|e| e.text.clone())
                    .collect();
                let mut tools: Vec<PluginToolContribution> = Vec::new();
                let mut questions: Vec<SynthesizedQuestionTool> = Vec::new();
                let mut problems: Vec<SynthesizedProblemTool> = Vec::new();
                let mut package_generations: Vec<(String, String, u64)> = Vec::new();
                let mut package_names: HashSet<String> = HashSet::new();
                for entry in tool_entries.iter().filter(|e| e.agents.contains(&kind)) {
                    if loaded.signal.is_cancelled() || loaded.state.is_invalidated() {
                        break;
                    }
                    for tool in &entry.tools {
                        let name = &tool.decl.name;
                        if !is_valid_plugin_tool_name(name) {
                            return Err("Invalid native plugin tool name (letter/underscore first, letters/digits/_/-, max 64 characters)".to_string());
                        }
                        if names.contains(name) || package_names.contains(name) {
                            return Err(format!("Plugin tool name collision: {name}"));
                        }
                        if !tool.decl.parameters.is_object() {
                            return Err(format!(
                                "Invalid native plugin tool schema ({name}): parameters must be an object"
                            ));
                        }
                        package_names.insert(name.clone());
                        package_generations.push((name.clone(), id.clone(), loaded.generation));
                        // Wrap execution with the activation-live check
                        // (plugin-host.ts:647-661): `requireActive`
                        // throws PluginHostError(409, `Plugin {id} is
                        // disabled or unavailable`) — as a tool result
                        // here, the exact TS message.
                        let live_loaded = loaded.clone();
                        let plugin_id = id.clone();
                        let execute = tool.execute.clone();
                        let wrapped: lh_agent::PluginToolExecute =
                            Arc::new(move |tool_call_id: String, args: Value| {
                                let live_loaded = live_loaded.clone();
                                let plugin_id = plugin_id.clone();
                                let execute = execute.clone();
                                Box::pin(async move {
                                    if live_loaded.signal.is_cancelled()
                                        || live_loaded.state.is_invalidated()
                                    {
                                        return ToolResult::error(
                                            format!(
                                                "Plugin {plugin_id} is disabled or unavailable"
                                            ),
                                            Value::Null,
                                        );
                                    }
                                    execute(tool_call_id, args).await
                                })
                            });
                        tools.push(PluginToolContribution {
                            decl: tool.decl.clone(),
                            execute: wrapped,
                        });
                    }
                }
                // Synthesized question tools (plugin-host.ts:664-676):
                // the turn's variant only; a missing variant skips.
                let variant = match kind {
                    AgentKind::Prober => Some(QuestionVariant::Probe),
                    AgentKind::Teacher => Some(QuestionVariant::Teach),
                    AgentKind::Practice => None,
                };
                if let Some(variant) = variant {
                    for entry in &question_entries {
                        if loaded.signal.is_cancelled() || loaded.state.is_invalidated() {
                            break;
                        }
                        let def = &entry.def;
                        let spec = match variant {
                            QuestionVariant::Probe => &def.probe,
                            QuestionVariant::Teach => &def.teach,
                        };
                        let Some(spec) = spec else { continue };
                        let tool_name = spec.tool_name.clone();
                        if names.contains(&tool_name) || package_names.contains(&tool_name) {
                            return Err(format!("Plugin tool name collision: {tool_name}"));
                        }
                        let tool = build_synthesized_question_tool(&id, def, variant)?;
                        lh_agent::plugin_contributions::validate_plugin_schema(
                            &tool.decl.parameters,
                        )?;
                        package_names.insert(tool_name.clone());
                        package_generations.push((tool_name, id.clone(), loaded.generation));
                        questions.push(tool);
                    }
                }
                // Synthesized problem tools, practice only
                // (plugin-host.ts:678-688).
                if kind == AgentKind::Practice {
                    for entry in &problem_entries {
                        if loaded.signal.is_cancelled() || loaded.state.is_invalidated() {
                            break;
                        }
                        let def = &entry.def;
                        let tool_name = def.tool.tool_name.clone();
                        if names.contains(&tool_name) || package_names.contains(&tool_name) {
                            return Err(format!("Plugin tool name collision: {tool_name}"));
                        }
                        let tool = build_synthesized_problem_tool(&id, def)?;
                        lh_agent::plugin_contributions::validate_plugin_schema(
                            &tool.decl.parameters,
                        )?;
                        package_names.insert(tool_name.clone());
                        package_generations.push((tool_name, id.clone(), loaded.generation));
                        problems.push(tool);
                    }
                }
                Ok((
                    texts,
                    tools,
                    questions,
                    problems,
                    package_names,
                    package_generations,
                ))
            })();
            let live = !loaded.signal.is_cancelled() && !loaded.state.is_invalidated();
            match outcome {
                Ok((texts, tools, pkg_questions, pkg_problems, package_names, pkg_generations)) => {
                    if !live {
                        continue;
                    }
                    for name in &package_names {
                        names.insert(name.clone());
                    }
                    for (tool_name, plugin_id, generation) in pkg_generations {
                        generations.insert(tool_name, (plugin_id, generation));
                    }
                    result.instructions.extend(texts);
                    result.tools.extend(tools);
                    result.questions.extend(pkg_questions);
                    result.problems.extend(pkg_problems);
                    // Recovered loadout clears any earlier warning
                    // (plugin-host.ts:695-700).
                    let mut packages = self.packages.lock().unwrap();
                    if let Some(pkg) = packages.get_mut(&id) {
                        if pkg.loaded.as_ref().is_some_and(|l| Arc::ptr_eq(l, &loaded))
                            && pkg.contribution_warning.is_some()
                        {
                            pkg.contribution_warning = None;
                            pkg.info.error = pkg.restart.clone();
                        }
                    }
                }
                Err(error) => {
                    if !live {
                        continue;
                    }
                    let warning =
                        format!("Agent contributions ({}): {error}", agent_kind_str(kind));
                    tracing::warn!(
                        plugin_id = %id,
                        agent = %agent_kind_str(kind),
                        error = %error,
                        "plugin contributions dropped for this turn"
                    );
                    let mut packages = self.packages.lock().unwrap();
                    if let Some(pkg) = packages.get_mut(&id) {
                        if pkg.loaded.as_ref().is_some_and(|l| Arc::ptr_eq(l, &loaded))
                            && pkg.contribution_warning.as_deref() != Some(warning.as_str())
                        {
                            pkg.contribution_warning = Some(warning.clone());
                            pkg.info.error = Some(
                                [restart.clone(), Some(warning)]
                                    .into_iter()
                                    .flatten()
                                    .collect::<Vec<_>>()
                                    .join("; "),
                            );
                        }
                    }
                }
            }
        }
        PluginTurnContributions {
            contributions: result,
            generations,
        }
    }

    /// Whether `plugin_id`'s currently loaded activation still has
    /// `generation` (the `requireActive` token check, plugin-host.ts:
    /// 647,674,685): disabled, reloaded, or never-loaded packages
    /// refuse.
    pub fn generation_current(&self, plugin_id: &str, generation: u64) -> bool {
        let packages = self.packages.lock().unwrap();
        match packages.get(plugin_id) {
            Some(pkg) if pkg.info.enabled => match &pkg.loaded {
                Some(loaded) => {
                    loaded.generation == generation
                        && !loaded.signal.is_cancelled()
                        && !loaded.state.is_invalidated()
                }
                None => false,
            },
            _ => false,
        }
    }

    /// Resolve one saved question type for the answer path. TS:
    /// `resolveQuestionType` (plugin-host.ts:717-730): not
    /// loaded/enabled/live or unknown type → unavailable; the saved
    /// contract in `incompatibleContractVersions` → incompatible;
    /// a different current contract → unavailable.
    pub fn resolve_question_type(
        &self,
        plugin_id: &str,
        type_id: &str,
        contract_version: u64,
    ) -> QuestionResolution {
        let packages = self.packages.lock().unwrap();
        let Some(pkg) = packages.get(plugin_id) else {
            return QuestionResolution::Unavailable;
        };
        let Some(loaded) = &pkg.loaded else {
            return QuestionResolution::Unavailable;
        };
        if !pkg.info.enabled || loaded.signal.is_cancelled() || loaded.state.is_invalidated() {
            return QuestionResolution::Unavailable;
        }
        let Some((token, def)) = loaded.state.question_by_id(type_id) else {
            return QuestionResolution::Unavailable;
        };
        if def
            .incompatible_contract_versions
            .contains(&contract_version)
        {
            return QuestionResolution::Incompatible;
        }
        if def.contract_version != contract_version {
            return QuestionResolution::Unavailable;
        }
        QuestionResolution::Available {
            def: Box::new(def),
            generation: loaded.generation,
            token,
        }
    }

    /// The problem-type twin of [`Self::resolve_question_type`]. TS:
    /// `resolveProblemType` (plugin-host.ts:731-744).
    pub fn resolve_problem_type(
        &self,
        plugin_id: &str,
        type_id: &str,
        contract_version: u64,
    ) -> ProblemResolution {
        let packages = self.packages.lock().unwrap();
        let Some(pkg) = packages.get(plugin_id) else {
            return ProblemResolution::Unavailable;
        };
        let Some(loaded) = &pkg.loaded else {
            return ProblemResolution::Unavailable;
        };
        if !pkg.info.enabled || loaded.signal.is_cancelled() || loaded.state.is_invalidated() {
            return ProblemResolution::Unavailable;
        }
        let Some((token, def)) = loaded.state.problem_by_id(type_id) else {
            return ProblemResolution::Unavailable;
        };
        if def
            .incompatible_contract_versions
            .contains(&contract_version)
        {
            return ProblemResolution::Incompatible;
        }
        if def.contract_version != contract_version {
            return ProblemResolution::Unavailable;
        }
        ProblemResolution::Available {
            def: Box::new(def),
            generation: loaded.generation,
            token,
        }
    }

    /// `requireActive` for one resolved question registration:
    /// same activation generation AND the same registration token
    /// (plugin-host.ts:727-729 checks `activation.questions.get`
    /// identity, so an unregister/re-register also refuses).
    pub fn question_registration_current(
        &self,
        plugin_id: &str,
        type_id: &str,
        token: u64,
        generation: u64,
    ) -> bool {
        let packages = self.packages.lock().unwrap();
        let Some(pkg) = packages.get(plugin_id) else {
            return false;
        };
        let Some(loaded) = &pkg.loaded else {
            return false;
        };
        pkg.info.enabled
            && loaded.generation == generation
            && !loaded.signal.is_cancelled()
            && !loaded.state.is_invalidated()
            && loaded
                .state
                .question_by_id(type_id)
                .is_some_and(|(live_token, _)| live_token == token)
    }

    /// The problem-twin of [`Self::question_registration_current`]
    /// (plugin-host.ts:741-743).
    pub fn problem_registration_current(
        &self,
        plugin_id: &str,
        type_id: &str,
        token: u64,
        generation: u64,
    ) -> bool {
        let packages = self.packages.lock().unwrap();
        let Some(pkg) = packages.get(plugin_id) else {
            return false;
        };
        let Some(loaded) = &pkg.loaded else {
            return false;
        };
        pkg.info.enabled
            && loaded.generation == generation
            && !loaded.signal.is_cancelled()
            && !loaded.state.is_invalidated()
            && loaded
                .state
                .problem_by_id(type_id)
                .is_some_and(|(live_token, _)| live_token == token)
    }

    /// Stop every loaded plugin and its workers (host shutdown).
    pub async fn shutdown(&self) {
        let _mgmt = self.management.lock().await;
        let ids: Vec<String> = {
            let packages = self.packages.lock().unwrap();
            packages
                .iter()
                .filter(|(_, p)| p.loaded.is_some())
                .map(|(id, _)| id.clone())
                .collect()
        };
        for id in ids {
            let _ = self.deactivate_locked(&id).await;
        }
        let _ = self.global_workers.dispose().await;
    }
}

/// A cloned package header for call/asset/set-enabled paths.
struct PackageRef {
    #[allow(dead_code)]
    id: String,
    origin: PluginOrigin,
    info: PluginInfo,
    loaded: Option<Arc<LoadedPlugin>>,
    blocked: bool,
    restart: Option<String>,
}

// ─── discovery snapshot (TS plugin-host.ts:146-190) ─────────────────────────

/// TS `safeSegment` (plugin-host.ts:115): `^[a-zA-Z0-9][a-zA-Z0-9._-]*$`.
fn safe_segment(name: &str) -> bool {
    let mut bytes = name.bytes();
    match bytes.next() {
        Some(b) if b.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    name.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn plugin_root_check(dir: &Path) -> Result<(), String> {
    let stat = std::fs::symlink_metadata(dir).map_err(|e| e.to_string())?;
    if !stat.is_dir() || stat.file_type().is_symlink() {
        return Err("Unsafe plugin directory".to_string());
    }
    Ok(())
}

/// TS `regularFile` (plugin-host.ts:146-160): every segment checked,
/// symlinks refused, real path must stay inside the package.
fn regular_file(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let segments: Vec<&str> = relative.split('/').collect();
    if !segments.iter().all(|s| safe_segment(s)) {
        return Err("Invalid plugin file path".to_string());
    }
    plugin_root_check(root)?;
    let real_root = std::fs::canonicalize(root).map_err(|e| e.to_string())?;
    let mut current = root.to_path_buf();
    for (i, segment) in segments.iter().enumerate() {
        current.push(segment);
        let stat = std::fs::symlink_metadata(&current).map_err(|e| e.to_string())?;
        let last = i + 1 == segments.len();
        if stat.file_type().is_symlink() || (last && !stat.is_file()) || (!last && !stat.is_dir()) {
            return Err("Symlinks and non-files are not plugin assets".to_string());
        }
        let real = std::fs::canonicalize(&current).map_err(|e| e.to_string())?;
        if !real.starts_with(&real_root) || real == real_root {
            return Err("Plugin file escapes its package".to_string());
        }
    }
    Ok(current)
}

struct SnapshotPackage {
    info: PluginInfo,
    files: Arc<Vec<(String, Vec<u8>)>>,
}

/// Snapshot one package directory: parse the manifest, collect the
/// loadable files (root files + `assets/` recursively, `data/`
/// excluded, symlinks refused), verify declared entries exist, and
/// hash the revision. TS `snapshot` (plugin-host.ts:165-190):
/// traversal is `readdir` sorted per level, depth-first; the
/// revision hashes `${file.length}:${file}:${bytes.length}:` + bytes
/// per collected file in that order.
fn snapshot_package(
    root_directory: &Path,
    id: &str,
    app_version: &str,
    origin: PluginOrigin,
) -> Result<SnapshotPackage, String> {
    plugin_root_check(root_directory)?;
    let directory = if origin == PluginOrigin::Core {
        root_directory.to_path_buf()
    } else {
        root_directory.join("dist")
    };
    if std::fs::symlink_metadata(&directory).is_err() {
        return Err("Missing plugin build: expected dist/manifest.json. Build the plugin into dist/ or install a built package there.".to_string());
    }
    plugin_root_check(&directory)?;
    let manifest_bytes =
        std::fs::read(regular_file(&directory, "manifest.json")?).map_err(|e| e.to_string())?;
    let manifest_value: Value =
        serde_json::from_slice(&manifest_bytes).map_err(|e| e.to_string())?;
    let manifest = parse_plugin_manifest(&manifest_value, id, app_version)?;
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    collect_files(&directory, "", &mut files)?;
    for entry in [
        manifest.main.as_deref(),
        manifest.backend.as_deref(),
        manifest.styles.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if !files.iter().any(|(name, _)| name == entry) {
            return Err(format!("Missing plugin entry: {entry}"));
        }
    }
    let mut hasher = Sha256::new();
    for (file, bytes) in &files {
        hasher.update(format!("{}:{}:{}:", file.len(), file, bytes.len()).as_bytes());
        hasher.update(bytes);
    }
    let revision = hasher.hex_digest();
    Ok(SnapshotPackage {
        info: PluginInfo::discovered(id.to_string(), origin, manifest, revision),
        files: Arc::new(files),
    })
}

fn collect_files(
    directory: &Path,
    relative: &str,
    files: &mut Vec<(String, Vec<u8>)>,
) -> Result<(), String> {
    let dir = if relative.is_empty() {
        directory.to_path_buf()
    } else {
        directory.join(relative)
    };
    let entries = std::fs::read_dir(&dir).map_err(|e| e.to_string())?;
    let mut names: Vec<String> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        if let Some(name) = entry.file_name().to_str() {
            names.push(name.to_string());
        }
    }
    names.sort();
    for name in names {
        if !safe_segment(&name) || (relative.is_empty() && name == "data") {
            continue;
        }
        let file = if relative.is_empty() {
            name.clone()
        } else {
            format!("{relative}/{name}")
        };
        let stat = std::fs::symlink_metadata(directory.join(&file)).map_err(|e| e.to_string())?;
        if stat.file_type().is_symlink() {
            return Err(format!(
                "Symlinks are not allowed in plugin package files: {file}"
            ));
        }
        if stat.is_dir() {
            if file == "assets" || file.starts_with("assets/") {
                collect_files(directory, &file, files)?;
            }
        } else if stat.is_file() {
            let bytes =
                std::fs::read(regular_file(directory, &file)?).map_err(|e| e.to_string())?;
            files.push((file, bytes));
        } else {
            return Err(format!("Invalid plugin file: {file}"));
        }
    }
    Ok(())
}

// ─── SHA-256 (FIPS 180-4, no new dependency edge for lh-server) ─────────────

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

struct Sha256 {
    state: [u32; 8],
    buffer: Vec<u8>,
    total: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buffer: Vec::with_capacity(64),
            total: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        if !self.buffer.is_empty() {
            let take = (64 - self.buffer.len()).min(data.len());
            self.buffer.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.buffer.len() == 64 {
                let block: [u8; 64] = self.buffer.clone().try_into().unwrap();
                self.compress(&block);
                self.buffer.clear();
            }
        }
        while data.len() >= 64 {
            let (block, rest) = data.split_at(64);
            let mut arr = [0u8; 64];
            arr.copy_from_slice(block);
            self.compress(&arr);
            data = rest;
        }
        self.buffer.extend_from_slice(data);
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h) = (
            self.state[0],
            self.state[1],
            self.state[2],
            self.state[3],
            self.state[4],
            self.state[5],
            self.state[6],
            self.state[7],
        );
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }

    fn hex_digest(mut self) -> String {
        let bit_len = self.total.wrapping_mul(8);
        self.update(&[0x80]);
        while self.buffer.len() != 56 {
            self.update(&[0]);
        }
        // update() counted padding into total; append the length by hand.
        let len_bytes = bit_len.to_be_bytes();
        self.buffer.extend_from_slice(&len_bytes);
        let block: [u8; 64] = self.buffer.clone().try_into().unwrap();
        self.compress(&block);
        let mut out = String::with_capacity(64);
        for word in self.state {
            out.push_str(&format!("{word:08x}"));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // parity: learnharness/src/server/plugin-inference.ts:210 —
    // spec/spikes/subscription-cycle.md §3.5 (S2c): the inference
    // handler captures DD-2-unadmitted terminals by id even with no
    // on_text sink, so `run_one` never appends their usage; admitted
    // and absent (BYOK) capture nothing.
    #[test]
    fn inference_handler_captures_unadmitted_ids() {
        let unadmitted_ids = Arc::new(Mutex::new(HashSet::new()));
        let handler = InferenceHandler {
            on_text: None,
            last_text: Arc::new(Mutex::new(String::new())),
            unadmitted_ids: unadmitted_ids.clone(),
        };
        let usage = json!({"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0});
        handler.on_event(json!({
            "type": "message_end",
            "message": {"id": "bad", "role": "assistant", "stopReason": "stop",
                        "lhUsageAdmitted": false, "usage": usage.clone()}
        }));
        handler.on_event(json!({
            "type": "message_end",
            "message": {"id": "good", "role": "assistant", "stopReason": "stop",
                        "lhUsageAdmitted": true, "usage": usage.clone()}
        }));
        handler.on_event(json!({
            "type": "message_end",
            "message": {"id": "byok", "role": "assistant", "stopReason": "stop",
                        "usage": usage}
        }));
        let captured = unadmitted_ids.lock().unwrap();
        assert!(captured.contains("bad"));
        assert!(!captured.contains("good"));
        assert!(!captured.contains("byok"));
    }

    // FIPS-known vectors pin the hand-rolled SHA-256 revision hash.
    #[test]
    fn sha256_known_vectors() {
        let digest = |parts: &[&[u8]]| {
            let mut h = Sha256::new();
            for p in parts {
                h.update(p);
            }
            h.hex_digest()
        };
        assert_eq!(
            digest(&[b""]),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            digest(&[b"abc"]),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            digest(&[b"a", b"b", b"c"]),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            digest(&[b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"]),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn schema_subset_validation() {
        let schema = json!({
            "type": "object",
            "required": ["echo"],
            "properties": {"echo": {"type": "integer", "minimum": 0}},
            "additionalProperties": false,
        });
        assert!(validate_against_schema(&json!({"echo": 1}), &schema).is_ok());
        assert!(validate_against_schema(&json!({"echo": -1}), &schema).is_err());
        assert!(validate_against_schema(&json!({}), &schema).is_err());
        assert!(validate_against_schema(&json!({"echo": 1, "x": 2}), &schema).is_err());
        assert!(validate_against_schema(&json!(false), &Value::Bool(false)).is_err());
        assert!(validate_against_schema(&json!(false), &Value::Bool(true)).is_ok());
    }

    #[test]
    fn canonical_and_iso_helpers() {
        assert_eq!(
            canonical_json(&json!({"b": 1, "a": {"d": 2, "c": 3}})),
            r#"{"a":{"c":3,"d":2},"b":1}"#
        );
        let ms = parse_iso8601_ms("1970-01-01T00:00:01.500Z").unwrap();
        assert_eq!(ms, 1500);
        assert!(parse_iso8601_ms("2026-12-09T00:00:00.000Z").unwrap() > ms);
        assert!(parse_iso8601_ms("not-a-date").is_none());
    }
}
