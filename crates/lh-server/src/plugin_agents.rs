//! The plugin persistent-agents service (`ctx.agents`): durable
//! conversations with declarative input tools that pause a run until
//! an answer is persisted. TS: `createPluginAgentService`
//! (`src/agent/plugin-agents.ts`), contract
//! `src/core/plugin-agents.ts:9-111`, composed per activation in
//! `src/server/plugins.ts:61-65`. Spec 05 §2.4. P2a.
//!
//! The run loop mirrors the TS `Agent` + `finishTurn` shape through
//! the Rust driver-stub pattern (as in the pdf/visual job drivers):
//! Pi runs one turn with `finish_turn = true`, the handler executes
//! server tools for real and checkpoints every event into the
//! durable record, input-tool calls become `pending` entries (never
//! persisted tool results), and the driver loops while the batch is
//! complete, no pause triggered, and `maxTurns` is unexhausted.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use lh_agent::PluginToolExecute;
use lh_core::ids::{new_id, now_iso, now_ms, uuid_v4};
use lh_pi_client::RunHandler;
use lh_pi_protocol::{AgentRunParams, Hooks, ToolDecl, ToolExecuteParams, ToolResult};
use lh_store::plugin_agent_records::{
    PluginAgentRecord, PluginAgentStore, INTERRUPTED_ON_RESTART_MESSAGE,
};
use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;

use crate::app::{App, Inner};
use crate::plugin_host::{
    append_plugin_usage, resolve_plugin_model, EngineResolverOverride, PluginModelSpec,
};

fn app_from_weak(inner: &Weak<Inner>) -> Option<App> {
    inner.upgrade().map(|inner| App { inner })
}

// ─── definition types ───────────────────────────────────────────────────────

/// Format one answered input value into a Pi tool result. TS:
/// `formatResult` (`plugin-agents.ts` core:15); `Err` or an error
/// result refuses the answer with TS's exact message.
pub type AgentFormatResult = Arc<dyn Fn(&Value) -> Result<ToolResult, String> + Send + Sync>;

/// One tool of a plugin-agent definition. TS: `PluginAgentTool`
/// (core/plugin-agents.ts:9-29): input tools are declarative pauses
/// (no execute, no endRun); server tools execute and may end a run.
#[derive(Clone)]
pub struct AgentToolDef {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub kind: AgentToolDefKind,
}

#[derive(Clone)]
pub enum AgentToolDefKind {
    /// Declarative external input: the model call pauses the run as a
    /// `pending` entry; `answer()` supplies the result later.
    Input {
        result_schema: Option<Value>,
        format_result: Option<AgentFormatResult>,
    },
    /// Host-executed tool; a successful call may pause the run when
    /// `end_run` is set (TS `endRun`).
    Server {
        execute: PluginToolExecute,
        end_run: bool,
    },
}

impl std::fmt::Debug for AgentToolDef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentToolDef")
            .field("name", &self.name)
            .field(
                "kind",
                &match self.kind {
                    AgentToolDefKind::Input { .. } => "input",
                    AgentToolDefKind::Server { .. } => "server",
                },
            )
            .finish_non_exhaustive()
    }
}

impl AgentToolDef {
    pub fn input(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: Value,
        result_schema: Option<Value>,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            parameters,
            kind: AgentToolDefKind::Input {
                result_schema,
                format_result: None,
            },
        }
    }

    pub fn server(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: Value,
        execute: PluginToolExecute,
        end_run: bool,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            parameters,
            kind: AgentToolDefKind::Server { execute, end_run },
        }
    }

    /// The Pi declaration for this tool (TS maps `label: tool.name`).
    pub fn decl(&self) -> ToolDecl {
        ToolDecl {
            name: self.name.clone(),
            label: self.name.clone(),
            description: self.description.clone(),
            parameters: self.parameters.clone(),
            execution_mode: None,
        }
    }

    pub fn is_input(&self) -> bool {
        matches!(self.kind, AgentToolDefKind::Input { .. })
    }
}

/// A registered plugin-agent definition. TS:
/// `PluginAgentDefinition` (core/plugin-agents.ts:30-36).
#[derive(Clone)]
pub struct PluginAgentDef {
    pub id: String,
    pub instructions: String,
    pub model: PluginModelSpec,
    pub tools: Vec<AgentToolDef>,
    pub max_turns: Option<i64>,
}

impl std::fmt::Debug for PluginAgentDef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginAgentDef")
            .field("id", &self.id)
            .field(
                "tools",
                &self
                    .tools
                    .iter()
                    .map(|t| t.name.as_str())
                    .collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

// ─── small helpers ──────────────────────────────────────────────────────────

fn identifier(id: &str, label: &str) -> Result<(), String> {
    let ok = (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(format!("Invalid {label}"))
    }
}

fn call_identifier(id: &str) -> Result<(), String> {
    let ok = !id.is_empty() && id.len() <= 512 && !id.bytes().any(|b| b < 0x20);
    if ok {
        Ok(())
    } else {
        Err("Invalid tool call id".to_string())
    }
}

fn json_finite(value: &Value) -> bool {
    match value {
        Value::Number(n) => n.as_f64().is_some_and(|f| f.is_finite()),
        Value::Array(items) => items.iter().all(json_finite),
        Value::Object(map) => map.values().all(json_finite),
        _ => true,
    }
}

/// Find incomplete batches without fabricating tool answers. A later
/// explicit user input is a recovery boundary: the incomplete batch
/// is omitted from model context, but its native messages remain
/// intact on disk. TS: `modelHistory` (`agent/plugin-agents.ts:35-53`).
pub fn model_history(messages: &[Value]) -> Result<Vec<Value>, String> {
    let mut result: Vec<Value> = Vec::with_capacity(messages.len());
    let mut i = 0;
    while i < messages.len() {
        let message = &messages[i];
        if message.get("role").and_then(Value::as_str) != Some("assistant") {
            result.push(message.clone());
            i += 1;
            continue;
        }
        let calls: Vec<&str> = message
            .get("content")
            .and_then(Value::as_array)
            .map(|content| {
                content
                    .iter()
                    .filter(|c| c.get("type").and_then(Value::as_str) == Some("toolCall"))
                    .filter_map(|c| c.get("id").and_then(Value::as_str))
                    .collect()
            })
            .unwrap_or_default();
        if calls.is_empty() {
            result.push(message.clone());
            i += 1;
            continue;
        }
        let mut end = i + 1;
        while end < messages.len()
            && messages[end].get("role").and_then(Value::as_str) == Some("toolResult")
        {
            end += 1;
        }
        let results = &messages[i + 1..end];
        let complete = calls.iter().all(|id| {
            results
                .iter()
                .any(|r| r.get("toolCallId").and_then(Value::as_str) == Some(*id))
        });
        if complete {
            result.extend(messages[i..end].iter().cloned());
        } else if !messages[end..]
            .iter()
            .any(|m| m.get("role").and_then(Value::as_str) == Some("user"))
        {
            return Err("Unresolved tool calls: unsafe to resume; use .send(id, explicitPrompt, {requestId, purpose:'background'}) to establish a new task context".to_string());
        }
        i = end;
    }
    Ok(result)
}

fn rec_messages(map: &Map<String, Value>) -> Vec<Value> {
    map.get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn rec_pending(map: &Map<String, Value>) -> Vec<Value> {
    map.get("pending")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn rec_accepted(map: &Map<String, Value>) -> Vec<String> {
    map.get("acceptedInputs")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Source-order insertion of one tool result into `messages`: after
/// the last assistant at-or-before the insertion region, before the
/// first later tool result whose call order index is greater (TS
/// `saveResult` in agent/plugin-agents.ts:188-199 and the answer
/// splice at :338-345).
fn insert_tool_result_source_ordered(messages: &[Value], result: &Value) -> Vec<Value> {
    let tool_call_id = result
        .get("toolCallId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut start: i64 = messages.len() as i64 - 1;
    while start >= 0
        && messages[start as usize].get("role").and_then(Value::as_str) != Some("assistant")
    {
        start -= 1;
    }
    let order: Vec<String> = if start >= 0 {
        messages[start as usize]
            .get("content")
            .and_then(Value::as_array)
            .map(|content| {
                content
                    .iter()
                    .filter(|c| c.get("type").and_then(Value::as_str) == Some("toolCall"))
                    .filter_map(|c| c.get("id").and_then(Value::as_str).map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let index_of = |id: &str| {
        order
            .iter()
            .position(|o| o == id)
            .map(|p| p as i64)
            .unwrap_or(-1)
    };
    let mine = index_of(&tool_call_id);
    let mut out: Vec<Value> = messages.to_vec();
    let mut at = out.len();
    for idx in (start as usize + 1)..out.len() {
        let m = &out[idx];
        if m.get("role").and_then(Value::as_str) == Some("toolResult") {
            let other = m
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if index_of(other) > mine {
                at = idx;
                break;
            }
        }
    }
    out.insert(at, result.clone());
    let _ = start;
    out
}

// ─── session / run state ────────────────────────────────────────────────────

struct AgentRunState {
    cancel: CancellationToken,
    cancelled: AtomicBool,
}

struct AgentSessionState {
    record: Mutex<PluginAgentRecord>,
    partial: Mutex<Option<Value>>,
    listeners: Mutex<Vec<(u64, Arc<dyn Fn(Value) + Send + Sync>)>>,
    run: Mutex<Option<Arc<AgentRunState>>>,
    poisoned: Mutex<Option<String>>,
    last_partial_notify: Mutex<Option<Instant>>,
    partial_flush_pending: AtomicBool,
}

impl AgentSessionState {
    fn new(record: PluginAgentRecord) -> Self {
        Self {
            record: Mutex::new(record),
            partial: Mutex::new(None),
            listeners: Mutex::new(Vec::new()),
            run: Mutex::new(None),
            poisoned: Mutex::new(None),
            last_partial_notify: Mutex::new(None),
            partial_flush_pending: AtomicBool::new(false),
        }
    }

    fn record_map(&self) -> Map<String, Value> {
        self.record.lock().unwrap().0.clone()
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
}

static AGENT_TOKEN_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_agent_token() -> u64 {
    AGENT_TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed)
}

// ─── the service ────────────────────────────────────────────────────────────

/// The per-plugin persistent-agents service. TS: `PluginAgentService`
/// (core/plugin-agents.ts:70-111), built by `createPluginAgentService`
/// (agent/plugin-agents.ts). One service per plugin activation.
pub struct AgentService {
    app_inner: Weak<Inner>,
    plugin_id: String,
    data_directory: PathBuf,
    store: PluginAgentStore,
    signal: CancellationToken,
    definitions: Mutex<HashMap<String, Arc<PluginAgentDef>>>,
    sessions: Mutex<HashMap<String, Arc<AgentSessionState>>>,
    order: Mutex<Vec<String>>,
    disposed: AtomicBool,
    engine_override: Arc<Mutex<Option<EngineResolverOverride>>>,
    on_change: Mutex<Vec<Arc<dyn Fn() + Send + Sync>>>,
}

impl std::fmt::Debug for AgentService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentService")
            .field("plugin_id", &self.plugin_id)
            .finish_non_exhaustive()
    }
}

impl AgentService {
    fn empty(
        app_inner: Weak<Inner>,
        plugin_id: &str,
        data_directory: PathBuf,
        signal: CancellationToken,
        engine_override: Arc<Mutex<Option<EngineResolverOverride>>>,
    ) -> Result<Arc<Self>, String> {
        let store =
            PluginAgentStore::for_package_data_dir(&data_directory).map_err(|e| e.to_string())?;
        Ok(Arc::new(Self {
            app_inner,
            plugin_id: plugin_id.to_string(),
            data_directory,
            store,
            signal,
            definitions: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            order: Mutex::new(Vec::new()),
            disposed: AtomicBool::new(false),
            engine_override,
            on_change: Mutex::new(Vec::new()),
        }))
    }

    /// Construct (and load) one plugin's agents service. `running`
    /// records are interrupted with the restart text, never replayed.
    /// TS: service construction load (agent/plugin-agents.ts:112-119).
    pub fn new(
        app: App,
        plugin_id: &str,
        data_directory: PathBuf,
        signal: CancellationToken,
    ) -> Result<Arc<Self>, String> {
        Self::new_with_engine_override(
            app,
            plugin_id,
            data_directory,
            signal,
            Arc::new(Mutex::new(None)),
        )
    }

    /// As [`Self::new`] with a shared engine-resolver slot (the host
    /// passes its own so one test seam drives inference, workers and
    /// agents alike).
    pub fn new_with_engine_override(
        app: App,
        plugin_id: &str,
        data_directory: PathBuf,
        signal: CancellationToken,
        engine_override: Arc<Mutex<Option<EngineResolverOverride>>>,
    ) -> Result<Arc<Self>, String> {
        let service = Self::empty(
            Arc::downgrade(&app.inner),
            plugin_id,
            data_directory,
            signal.clone(),
            engine_override,
        )?;
        let loaded = service.store.list().map_err(|e| e.to_string())?;
        for record in loaded {
            identifier(record.id(), "session id")?;
            identifier(record.definition_id(), "definition id")?;
            if service.sessions.lock().unwrap().contains_key(record.id()) {
                return Err(format!("Duplicate plugin agent session: {}", record.id()));
            }
            let session = Arc::new(AgentSessionState::new(record.clone()));
            service
                .sessions
                .lock()
                .unwrap()
                .insert(record.id().to_string(), session.clone());
            service.order.lock().unwrap().push(record.id().to_string());
            if record.status() == "running" {
                let mut map = record.0.clone();
                map.insert("status".into(), Value::String("interrupted".to_string()));
                map.insert(
                    "error".into(),
                    Value::String(INTERRUPTED_ON_RESTART_MESSAGE.to_string()),
                );
                service.commit(&session, map)?;
            }
        }
        // TS: signal abort disposes the service (agent/plugin-agents.ts:381-383).
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let watcher = service.clone();
            let token = signal.clone();
            handle.spawn(async move {
                token.cancelled().await;
                let _ = watcher.dispose().await;
            });
        }
        Ok(service)
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    /// Inject a model resolver for agent runs (tests), into the
    /// shared engine slot.
    pub fn set_engine_resolver_override(&self, resolver: Option<EngineResolverOverride>) {
        *self.engine_override.lock().unwrap() = resolver;
    }

    /// Register an observer called (with no arguments, TS `onChange`)
    /// after every committed change notification.
    pub fn add_on_change(&self, listener: Arc<dyn Fn() + Send + Sync>) {
        self.on_change.lock().unwrap().push(listener);
    }

    fn app(&self) -> Result<App, String> {
        app_from_weak(&self.app_inner).ok_or_else(|| "app is gone".to_string())
    }

    /// TS `open` (agent/plugin-agents.ts:79).
    fn open(&self) -> Result<(), String> {
        if self.disposed.load(Ordering::SeqCst) || self.signal.is_cancelled() {
            return Err("Plugin agent service unavailable: disposed or disabled".to_string());
        }
        Ok(())
    }

    fn notify(&self, session: &AgentSessionState) {
        let snapshot = session.snapshot();
        for (_, listener) in session.listeners.lock().unwrap().iter() {
            listener(snapshot.clone());
        }
        for listener in self.on_change.lock().unwrap().iter() {
            listener();
        }
    }

    /// 100 ms-coalesced progress notification for partial streaming
    /// text (TS: message_update sets a 100 ms timer once per window,
    /// agent/plugin-agents.ts:206-209). Status commits notify now.
    fn notify_partial(self: &Arc<Self>, session: &Arc<AgentSessionState>) {
        let now = Instant::now();
        let due = {
            let mut last = session.last_partial_notify.lock().unwrap();
            match *last {
                Some(t) if now.duration_since(t) < Duration::from_millis(100) => false,
                _ => {
                    *last = Some(now);
                    true
                }
            }
        };
        if due {
            self.notify(session);
            return;
        }
        if !session.partial_flush_pending.swap(true, Ordering::SeqCst) {
            if tokio::runtime::Handle::try_current().is_err() {
                session.partial_flush_pending.store(false, Ordering::SeqCst);
                return;
            }
            let service = self.clone();
            let session = session.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                session.partial_flush_pending.store(false, Ordering::SeqCst);
                if !service.disposed.load(Ordering::SeqCst) {
                    let mut last = session.last_partial_notify.lock().unwrap();
                    *last = Some(Instant::now());
                    drop(last);
                    service.notify(&session);
                }
            });
        }
    }

    /// Durably commit one record snapshot (TS `commit`,
    /// agent/plugin-agents.ts:95-111): stamp `updatedAt`, save, then
    /// notify. Storage failure poisons the session (the in-memory
    /// record reads `error` but the uncommitted write never lands).
    fn commit(
        &self,
        session: &AgentSessionState,
        mut map: Map<String, Value>,
    ) -> Result<(), String> {
        if self.disposed.load(Ordering::SeqCst) {
            return Err("Plugin agent service disposed".to_string());
        }
        if let Some(poison) = session.poisoned.lock().unwrap().clone() {
            return Err(poison);
        }
        map.insert("updatedAt".into(), Value::String(now_iso()));
        let record = PluginAgentRecord(map);
        match self.store.save(&record) {
            Ok(()) => {}
            Err(e) => {
                let poison = format!("Plugin agent persistence failed: {e}");
                *session.poisoned.lock().unwrap() = Some(poison.clone());
                if let Some(run) = session.run.lock().unwrap().clone() {
                    run.cancel.cancel();
                }
                let mut current = session.record_map();
                current.insert("status".into(), Value::String("error".to_string()));
                current.insert("error".into(), Value::String(poison.clone()));
                *session.record.lock().unwrap() = PluginAgentRecord(current);
                self.notify(session);
                return Err(poison);
            }
        }
        *session.record.lock().unwrap() = record;
        self.notify(session);
        Ok(())
    }

    fn session(&self, id: &str) -> Result<Arc<AgentSessionState>, String> {
        identifier(id, "session id")?;
        self.sessions
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| format!("Plugin agent session not found: {id}"))
    }

    fn definition_of(&self, session: &AgentSessionState) -> Result<Arc<PluginAgentDef>, String> {
        let definition_id = session.record.lock().unwrap().definition_id().to_string();
        self.definitions
            .lock()
            .unwrap()
            .get(&definition_id)
            .cloned()
            .ok_or_else(|| format!("Plugin agent definition unavailable: {definition_id}"))
    }

    /// TS `cancel` (agent/plugin-agents.ts:131-139).
    fn cancel_session(&self, session: &Arc<AgentSessionState>) -> Result<(), String> {
        let Some(run) = session.run.lock().unwrap().clone() else {
            return Ok(());
        };
        if run.cancelled.load(Ordering::SeqCst) {
            return Ok(());
        }
        run.cancelled.store(true, Ordering::SeqCst);
        run.cancel.cancel();
        *session.partial.lock().unwrap() = None;
        let mut map = session.record_map();
        let status = if rec_pending(&map).is_empty() {
            "interrupted"
        } else {
            "waiting"
        };
        map.insert("status".into(), Value::String(status.to_string()));
        map.insert("error".into(), Value::String("Run cancelled".to_string()));
        self.commit(session, map)
    }

    // ── register / create / list / get ─────────────────────────────────────

    /// Register a definition. TS `register` (agent/plugin-agents.ts:275-300).
    pub fn register_def(
        self: &Arc<Self>,
        def: PluginAgentDef,
    ) -> Result<crate::plugin_host::UnregisterFn, String> {
        self.open()?;
        identifier(&def.id, "definition id")?;
        if self.definitions.lock().unwrap().contains_key(&def.id) {
            return Err(format!(
                "Plugin agent definition already registered: {}",
                def.id
            ));
        }
        if def.instructions.is_empty()
            || def.model.provider.trim().is_empty()
            || def.model.id.trim().is_empty()
        {
            return Err("Invalid plugin agent definition".to_string());
        }
        if let Some(max_turns) = def.max_turns {
            if max_turns < 1 {
                return Err("Invalid maxTurns".to_string());
            }
        }
        let mut names: Vec<String> = Vec::new();
        for tool in &def.tools {
            identifier(&tool.name, "tool name")?;
            if names.iter().any(|n| n == &tool.name) {
                return Err(format!("Duplicate tool: {}", tool.name));
            }
            names.push(tool.name.clone());
        }
        let def = Arc::new(def);
        let id = def.id.clone();
        self.definitions
            .lock()
            .unwrap()
            .insert(id.clone(), def.clone());
        let service = self.clone();
        Ok(Arc::new(move || {
            {
                let mut definitions = service.definitions.lock().unwrap();
                let same = definitions
                    .get(&id)
                    .is_some_and(|current| Arc::ptr_eq(current, &def));
                if !same {
                    return;
                }
                definitions.remove(&id);
            }
            let sessions: Vec<Arc<AgentSessionState>> = service
                .sessions
                .lock()
                .unwrap()
                .values()
                .filter(|s| s.record.lock().unwrap().definition_id() == id)
                .cloned()
                .collect();
            for session in sessions {
                if let Err(e) = service.cancel_session(&session) {
                    tracing::warn!(plugin_id = %service.plugin_id, error = %e, "cancelling agent runs on unregister failed");
                }
            }
        }))
    }

    /// Persist an empty idle conversation. TS `create` (:301-310).
    pub fn create(&self, definition_id: &str) -> Result<Value, String> {
        self.open()?;
        identifier(definition_id, "definition id")?;
        if !self.definitions.lock().unwrap().contains_key(definition_id) {
            return Err(format!(
                "Plugin agent definition unavailable: {definition_id}"
            ));
        }
        let now = now_iso();
        let mut map = Map::new();
        map.insert("version".into(), Value::from(1));
        map.insert("id".into(), Value::String(uuid_v4()));
        map.insert(
            "definitionId".into(),
            Value::String(definition_id.to_string()),
        );
        map.insert("createdAt".into(), Value::String(now.clone()));
        map.insert("updatedAt".into(), Value::String(now));
        map.insert("messages".into(), Value::Array(vec![]));
        map.insert("pending".into(), Value::Array(vec![]));
        map.insert("status".into(), Value::String("idle".to_string()));
        map.insert("acceptedInputs".into(), Value::Array(vec![]));
        let record = PluginAgentRecord(map);
        let session = Arc::new(AgentSessionState::new(record.clone()));
        self.commit(&session, record.0.clone())?;
        let id = record.id().to_string();
        self.sessions
            .lock()
            .unwrap()
            .insert(id.clone(), session.clone());
        self.order.lock().unwrap().push(id);
        Ok(session.snapshot())
    }

    /// Detached snapshots of owned conversations. TS `list`.
    pub fn list(&self) -> Result<Vec<Value>, String> {
        self.open()?;
        let order = self.order.lock().unwrap().clone();
        let sessions = self.sessions.lock().unwrap();
        Ok(order
            .iter()
            .filter_map(|id| sessions.get(id))
            .map(|s| s.snapshot())
            .collect())
    }

    /// One detached snapshot. TS `get`. (Returns the record snapshot,
    /// whose `status` field is the `status()` projection.)
    pub fn get(&self, id: &str) -> Result<Value, String> {
        self.open()?;
        Ok(self.session(id)?.snapshot())
    }

    /// The session's persisted status string.
    pub fn status(&self, id: &str) -> Result<String, String> {
        self.open()?;
        let session = self.session(id)?;
        let status = session.record.lock().unwrap().status().to_string();
        Ok(status)
    }

    // ── acceptance ─────────────────────────────────────────────────────────

    /// TS `accept` pre-checks (agent/plugin-agents.ts:261-270).
    /// Returns `false` when the requestId was already accepted.
    fn accept(
        &self,
        session: &Arc<AgentSessionState>,
        request_id: &str,
        purpose: Option<&str>,
    ) -> Result<bool, String> {
        self.open()?;
        identifier(request_id, "request id")?;
        if let Some(purpose) = purpose {
            if purpose != "user" && purpose != "background" {
                return Err("Invalid call purpose".to_string());
            }
        }
        if let Some(poison) = session.poisoned.lock().unwrap().clone() {
            return Err(poison);
        }
        self.definition_of(session)?;
        if rec_accepted(&session.record_map())
            .iter()
            .any(|r| r == request_id)
        {
            return Ok(false);
        }
        if session.run.lock().unwrap().is_some() {
            return Err("Plugin agent session is busy".to_string());
        }
        Ok(true)
    }

    /// TS `accepted` (agent/plugin-agents.ts:271-273): apply the patch,
    /// clear `error`, and consume the requestId — atomically, durably.
    fn accepted_commit(
        &self,
        session: &Arc<AgentSessionState>,
        request_id: &str,
        patch: Vec<(String, Value)>,
    ) -> Result<(), String> {
        let mut map = session.record_map();
        for (key, value) in patch {
            map.insert(key, value);
        }
        map.remove("error");
        let mut accepted = rec_accepted(&map);
        accepted.push(request_id.to_string());
        map.insert(
            "acceptedInputs".into(),
            Value::Array(accepted.into_iter().map(Value::String).collect()),
        );
        self.commit(session, map)
    }

    /// Persist explicit user text and launch execution; resolves to
    /// the accepted snapshot, not completion. TS `send` (:313-321).
    pub fn send(
        self: &Arc<Self>,
        id: &str,
        text: &str,
        request_id: &str,
        purpose: Option<&str>,
    ) -> Result<Value, String> {
        let session = self.session(id)?;
        if !self.accept(&session, request_id, purpose)? {
            return Ok(session.snapshot());
        }
        if text.trim().is_empty() {
            return Err("Explicit nonempty prompt required".to_string());
        }
        if !rec_pending(&session.record_map()).is_empty() {
            return Err(
                "External inputs are pending; answer all pending calls before sending".to_string(),
            );
        }
        let def = self.definition_of(&session)?;
        let mut messages = rec_messages(&session.record_map());
        messages.push(json!({
            "role": "user",
            "content": text,
            "timestamp": now_ms(),
        }));
        self.accepted_commit(
            &session,
            request_id,
            vec![
                ("status".to_string(), Value::String("running".to_string())),
                ("messages".to_string(), Value::Array(messages)),
            ],
        )?;
        self.launch(&session, &def, purpose.unwrap_or("user"));
        Ok(session.snapshot())
    }

    /// Validate and persist one pending input-tool result; the final
    /// required answer launches continuation. TS `answer` (:322-349).
    pub fn answer(
        self: &Arc<Self>,
        id: &str,
        tool_call_id: &str,
        value: &Value,
        request_id: &str,
        purpose: Option<&str>,
    ) -> Result<Value, String> {
        let session = self.session(id)?;
        call_identifier(tool_call_id)?;
        if !self.accept(&session, request_id, purpose)? {
            return Ok(session.snapshot());
        }
        let record = session.record_map();
        let pending = rec_pending(&record);
        let Some(pending_index) = pending
            .iter()
            .position(|p| p.get("toolCallId").and_then(Value::as_str) == Some(tool_call_id))
        else {
            return Err(format!("Pending input not found: {tool_call_id}"));
        };
        let tool_name = pending[pending_index]
            .get("toolName")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let def = self.definition_of(&session)?;
        let Some(tool) = def
            .tools
            .iter()
            .find(|t| t.name == tool_name && matches!(t.kind, AgentToolDefKind::Input { .. }))
        else {
            return Err(format!("Input tool unavailable: {tool_name}"));
        };
        let (result_schema, format_result) = match &tool.kind {
            AgentToolDefKind::Input {
                result_schema,
                format_result,
            } => (result_schema.clone(), format_result.clone()),
            AgentToolDefKind::Server { .. } => unreachable!(),
        };
        if let Some(schema) = &result_schema {
            if lh_core::plugin_questions::validate_against_schema(schema, value).is_err() {
                return Err(format!("Invalid answer for {tool_name}"));
            }
        }
        if !json_finite(value) {
            return Err("Answer must be JSON serializable".to_string());
        }
        let serialized = serde_json::to_string(value).unwrap_or_default();
        let formatted: ToolResult = match &format_result {
            Some(format) => match format(value) {
                Ok(result) => result,
                Err(_) => {
                    return Err("Answer formatter must return a successful tool result".to_string())
                }
            },
            None => ToolResult {
                content: vec![json!({"type": "text", "text": serialized})],
                details: value.clone(),
                is_error: false,
                terminate: None,
            },
        };
        if formatted.is_error {
            return Err("Answer formatter must return a successful tool result".to_string());
        }
        let mut remaining = pending.clone();
        remaining.remove(pending_index);
        let messages = rec_messages(&record);
        let mut result_message = Map::new();
        result_message.insert("role".into(), Value::String("toolResult".to_string()));
        result_message.insert("toolCallId".into(), Value::String(tool_call_id.to_string()));
        result_message.insert("toolName".into(), Value::String(tool.name.clone()));
        result_message.insert("content".into(), Value::Array(formatted.content.clone()));
        result_message.insert("details".into(), formatted.details.clone());
        result_message.insert("isError".into(), Value::Bool(false));
        result_message.insert("timestamp".into(), Value::from(now_ms()));
        let messages = insert_tool_result_source_ordered(&messages, &Value::Object(result_message));
        let status = if remaining.is_empty() {
            "running"
        } else {
            "waiting"
        };
        self.accepted_commit(
            &session,
            request_id,
            vec![
                ("messages".to_string(), Value::Array(messages)),
                ("pending".to_string(), Value::Array(remaining.clone())),
                ("status".to_string(), Value::String(status.to_string())),
            ],
        )?;
        if remaining.is_empty() {
            self.launch(&session, &def, purpose.unwrap_or("user"));
        }
        Ok(session.snapshot())
    }

    /// Resume existing runnable persisted input without appending a
    /// synthetic prompt. TS `run` (:350-359): unsafe incomplete
    /// batches and absent runnable input reject before acceptance.
    pub fn run_session(
        self: &Arc<Self>,
        id: &str,
        request_id: &str,
        purpose: Option<&str>,
    ) -> Result<Value, String> {
        let session = self.session(id)?;
        if !self.accept(&session, request_id, purpose)? {
            return Ok(session.snapshot());
        }
        let record = session.record_map();
        if !rec_pending(&record).is_empty() {
            return Err(
                "External inputs are pending; answer all pending calls before resuming".to_string(),
            );
        }
        let messages = rec_messages(&record);
        model_history(&messages)?;
        if messages.is_empty()
            || messages
                .last()
                .and_then(|m| m.get("role"))
                .and_then(Value::as_str)
                == Some("assistant")
        {
            return Err("No runnable persisted input; use .send(id, explicitPrompt, {requestId, purpose:'background'}) to start a task".to_string());
        }
        let def = self.definition_of(&session)?;
        self.accepted_commit(
            &session,
            request_id,
            vec![("status".to_string(), Value::String("running".to_string()))],
        )?;
        self.launch(&session, &def, purpose.unwrap_or("background"));
        Ok(session.snapshot())
    }

    /// Request cooperative cancellation of an active run. TS `abort`.
    pub fn abort(&self, id: &str) -> Result<(), String> {
        self.open()?;
        self.cancel_session(&self.session(id)?)
    }

    /// Subscribe to one session: immediate snapshot, then every
    /// committed change. TS `subscribe` (:361-366).
    pub fn subscribe(
        &self,
        id: &str,
        listener: Arc<dyn Fn(Value) + Send + Sync>,
    ) -> Result<crate::plugin_host::UnregisterFn, String> {
        self.open()?;
        let session = self.session(id)?;
        let token = next_agent_token();
        session
            .listeners
            .lock()
            .unwrap()
            .push((token, listener.clone()));
        listener(session.snapshot());
        Ok(Arc::new(move || {
            session
                .listeners
                .lock()
                .unwrap()
                .retain(|(t, _)| *t != token);
        }))
    }

    /// Cooperatively cancel owned runs and release definitions and
    /// listeners, retaining records. TS `dispose` (:367-379).
    pub async fn dispose(&self) -> Result<(), String> {
        if self.disposed.load(Ordering::SeqCst) {
            return Ok(());
        }
        let mut failure: Option<String> = None;
        let sessions: Vec<Arc<AgentSessionState>> =
            self.sessions.lock().unwrap().values().cloned().collect();
        for session in &sessions {
            if let Err(e) = self.cancel_session(session) {
                failure.get_or_insert(e);
            }
            session.listeners.lock().unwrap().clear();
        }
        self.disposed.store(true, Ordering::SeqCst);
        self.definitions.lock().unwrap().clear();
        match failure {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    // ── execution (driver-stub loop) ───────────────────────────────────────

    fn active_check(
        &self,
        session: &AgentSessionState,
        def: &Arc<PluginAgentDef>,
        run: &AgentRunState,
    ) -> Result<(), String> {
        let banned = self.disposed.load(Ordering::SeqCst)
            || run.cancelled.load(Ordering::SeqCst)
            || run.cancel.is_cancelled()
            || session.poisoned.lock().unwrap().is_some()
            || !self
                .definitions
                .lock()
                .unwrap()
                .get(&def.id)
                .is_some_and(|current| Arc::ptr_eq(current, def));
        if banned {
            Err("Plugin agent run cancelled or unavailable".to_string())
        } else {
            Ok(())
        }
    }

    fn launch(
        self: &Arc<Self>,
        session: &Arc<AgentSessionState>,
        def: &Arc<PluginAgentDef>,
        _purpose: &str,
    ) {
        let run = Arc::new(AgentRunState {
            cancel: CancellationToken::new(),
            cancelled: AtomicBool::new(false),
        });
        *session.run.lock().unwrap() = Some(run.clone());
        let service = self.clone();
        let session = session.clone();
        let def = def.clone();
        tokio::spawn(async move {
            let outcome = service.launch_inner(&session, &def, &run).await;
            if let Err(error) = outcome {
                if !service.disposed.load(Ordering::SeqCst)
                    && !run.cancelled.load(Ordering::SeqCst)
                    && session.poisoned.lock().unwrap().is_none()
                {
                    let mut map = session.record_map();
                    map.insert("status".into(), Value::String("error".to_string()));
                    map.insert("error".into(), Value::String(error));
                    let _ = service.commit(&session, map);
                }
            }
            {
                let mut slot = session.run.lock().unwrap();
                if slot.as_ref().is_some_and(|r| Arc::ptr_eq(r, &run)) {
                    *slot = None;
                }
            }
            *session.partial.lock().unwrap() = None;
            if !service.disposed.load(Ordering::SeqCst) {
                service.notify(&session);
            }
        });
    }

    async fn launch_inner(
        self: &Arc<Self>,
        session: &Arc<AgentSessionState>,
        def: &Arc<PluginAgentDef>,
        run: &Arc<AgentRunState>,
    ) -> Result<(), String> {
        self.active_check(session, def, run)?;
        let app = self.app()?;
        let override_slot = self.engine_override.lock().unwrap().clone();
        let engine = resolve_plugin_model(&app, &def.model, override_slot.as_ref()).await?;
        self.active_check(session, def, run)?;
        let handler = Arc::new(AgentRunHandler {
            service: self.clone(),
            session: session.clone(),
            def: def.clone(),
            run: run.clone(),
            inputs: Mutex::new(HashMap::new()),
            ended_by_tool: AtomicBool::new(false),
            fatal: Mutex::new(None),
            batch_start: Mutex::new(0),
        });
        let decls: Vec<ToolDecl> = def.tools.iter().map(|t| t.decl()).collect();
        let settings = app.inner.settings.load().unwrap_or_default();
        let concurrency = u32::try_from(settings.worker_request_concurrency()).unwrap_or(8);
        let session_id = session.record.lock().unwrap().id().to_string();
        let mut consumed_faux = 0usize;
        let mut turns: i64 = 0;
        loop {
            self.active_check(session, def, run)?;
            {
                let record = session.record_map();
                if !rec_pending(&record).is_empty() {
                    break;
                }
            }
            let history = model_history(&rec_messages(&session.record_map()))?;
            let mut spec_model = engine.clone();
            if let Some(script) = &engine.faux {
                // Slice remaining steps so successive driver turns
                // consume ONE script in order (the pdf-driver law).
                let steps = if consumed_faux < script.steps.len() {
                    script.steps[consumed_faux..].to_vec()
                } else {
                    Vec::new()
                };
                spec_model.faux = Some(lh_pi_protocol::FauxScript { steps });
            }
            consumed_faux += 1;
            let params = AgentRunParams {
                run_id: new_id("run"),
                model: spec_model,
                system_prompt: def.instructions.clone(),
                tools: decls.clone(),
                messages: history,
                prompt: None,
                hooks: Hooks {
                    finish_turn: true,
                    prepare_arguments: true,
                    context_updates: false,
                    validate_context: false,
                },
                tool_execution: Some("sequential".to_string()),
                session_id: Some(session_id.clone()),
                worker_concurrency: Some(concurrency),
                bypass_worker_admission: false,
                background: false,
            };
            app.sync_custom_key_env().await;
            let _ = app
                .inner
                .pi
                .run_agent(params, handler.clone())
                .await
                .map_err(|e| e.to_string())?;
            if let Some(fatal) = handler.fatal.lock().unwrap().clone() {
                return Err(fatal);
            }
            turns += 1;
            // End-of-turn decision (TS finishTurn, agent/plugin-agents.ts:181-185).
            let record = session.record_map();
            if !rec_pending(&record).is_empty() {
                break;
            }
            if handler.ended_by_tool.load(Ordering::SeqCst) {
                break;
            }
            if def.max_turns.is_some_and(|max| turns >= max) {
                break;
            }
            let messages = rec_messages(&record);
            let Some(last) = messages
                .iter()
                .rev()
                .find(|m| m.get("role").and_then(Value::as_str) == Some("assistant"))
            else {
                break;
            };
            let stop = last
                .get("stopReason")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if stop == "error" || stop == "aborted" {
                break;
            }
            let has_calls = last
                .get("content")
                .and_then(Value::as_array)
                .is_some_and(|content| {
                    content
                        .iter()
                        .any(|c| c.get("type").and_then(Value::as_str) == Some("toolCall"))
                });
            if !has_calls {
                break;
            }
        }
        self.active_check(session, def, run)?;
        // TS post-continue status commit (agent/plugin-agents.ts:247-250).
        let record = session.record_map();
        let messages = rec_messages(&record);
        let last = messages
            .iter()
            .rev()
            .find(|m| m.get("role").and_then(Value::as_str) == Some("assistant"));
        let status = match last
            .and_then(|m| m.get("stopReason"))
            .and_then(Value::as_str)
        {
            Some("error") => "error",
            Some("aborted") => "interrupted",
            _ if !rec_pending(&record).is_empty() => "waiting",
            _ => "idle",
        };
        let mut map = record;
        map.insert("status".into(), Value::String(status.to_string()));
        self.commit(session, map)?;
        Ok(())
    }

    /// Ordered tool-result checkpoint into the durable record (the
    /// saveResult splice, agent/plugin-agents.ts:188-199).
    fn save_result(
        &self,
        session: &Arc<AgentSessionState>,
        handler: &AgentRunHandler,
        message: Value,
    ) {
        let batch_start = *handler.batch_start.lock().unwrap();
        let mut map = session.record_map();
        let mut messages = rec_messages(&map);
        let tool_call_id = message
            .get("toolCallId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let existing = messages.iter().position(|m| {
            m.get("role").and_then(Value::as_str) == Some("toolResult")
                && m.get("toolCallId").and_then(Value::as_str) == Some(tool_call_id.as_str())
        });
        let existing = existing.filter(|idx| *idx > batch_start);
        match existing {
            Some(idx) => messages[idx] = message,
            None => {
                let order: Vec<String> = messages
                    .get(batch_start)
                    .filter(|m| m.get("role").and_then(Value::as_str) == Some("assistant"))
                    .and_then(|m| m.get("content").and_then(Value::as_array))
                    .map(|content| {
                        content
                            .iter()
                            .filter(|c| c.get("type").and_then(Value::as_str) == Some("toolCall"))
                            .filter_map(|c| c.get("id").and_then(Value::as_str).map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let index_of = |id: &str| {
                    order
                        .iter()
                        .position(|o| o == id)
                        .map(|p| p as i64)
                        .unwrap_or(-1)
                };
                let mine = index_of(&tool_call_id);
                let mut at = messages.len();
                for idx in (batch_start + 1)..messages.len() {
                    let m = &messages[idx];
                    if m.get("role").and_then(Value::as_str) == Some("toolResult") {
                        let other = m
                            .get("toolCallId")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        if index_of(other) > mine {
                            at = idx;
                            break;
                        }
                    }
                }
                messages.insert(at, message);
            }
        }
        map.insert("messages".into(), Value::Array(messages));
        if let Err(e) = self.commit(session, map) {
            *handler.fatal.lock().unwrap() = Some(e);
            handler.run.cancel.cancel();
        }
    }
}

// ─── run handler ────────────────────────────────────────────────────────────

struct AgentRunHandler {
    service: Arc<AgentService>,
    session: Arc<AgentSessionState>,
    def: Arc<PluginAgentDef>,
    run: Arc<AgentRunState>,
    inputs: Mutex<HashMap<String, Value>>,
    ended_by_tool: AtomicBool,
    fatal: Mutex<Option<String>>,
    batch_start: Mutex<usize>,
}

#[async_trait::async_trait]
impl RunHandler for AgentRunHandler {
    async fn execute_tool(&self, params: ToolExecuteParams) -> ToolResult {
        if let Err(e) = self
            .service
            .active_check(&self.session, &self.def, &self.run)
        {
            return ToolResult::error(e, Value::Null);
        }
        let Some(tool) = self.def.tools.iter().find(|t| t.name == params.tool_name) else {
            return ToolResult::error(format!("Unknown tool: {}", params.tool_name), Value::Null);
        };
        match &tool.kind {
            AgentToolDefKind::Input { .. } => {
                // Runtime-only sentinel: record the call as pending at
                // tool_execution_end; never persist this stub result.
                self.inputs
                    .lock()
                    .unwrap()
                    .insert(params.tool_call_id.clone(), params.args.clone());
                ToolResult {
                    content: vec![],
                    details: Value::Null,
                    is_error: false,
                    terminate: Some(true),
                }
            }
            AgentToolDefKind::Server { execute, .. } => {
                execute(params.tool_call_id.clone(), params.args.clone()).await
            }
        }
    }

    async fn convert_to_llm(&self, messages: Vec<Value>) -> Vec<Value> {
        lh_agent::to_llm_messages(&messages)
    }

    fn on_event(&self, event: Value) {
        let service = &self.service;
        let session = &self.session;
        if service.active_check(session, &self.def, &self.run).is_err() {
            if let Some(poison) = session.poisoned.lock().unwrap().clone() {
                *self.fatal.lock().unwrap() = Some(poison);
            }
            return;
        }
        let ty = event
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        match ty.as_str() {
            "message_update" => {
                let message = event.get("message").cloned().unwrap_or(Value::Null);
                if message.get("role").and_then(Value::as_str) == Some("assistant") {
                    *session.partial.lock().unwrap() = Some(message);
                    service.notify_partial(session);
                }
            }
            "message_end" => {
                let mut message = event.get("message").cloned().unwrap_or(Value::Null);
                // DD-2 (S2c): read admission, then strip before this
                // message is committed into the persisted session
                // record. parity: plugin-agents.ts:221 — spec DD-2 §5
                let dd2_admitted = crate::turn::message_usage_admitted(&message);
                crate::turn::strip_usage_annotation_message(&mut message);
                match message.get("role").and_then(Value::as_str) {
                    Some("assistant") => {
                        // New batch: stale input-call captures clear
                        // (agent/plugin-agents.ts:213).
                        self.inputs.lock().unwrap().clear();
                        *session.partial.lock().unwrap() = None;
                        {
                            let count = rec_messages(&session.record_map()).len();
                            *self.batch_start.lock().unwrap() = count;
                        }
                        let mut ids: Vec<String> = Vec::new();
                        let mut duplicate = false;
                        if let Some(content) = message.get("content").and_then(Value::as_array) {
                            for block in content {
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
                        let mut map = session.record_map();
                        let mut messages = rec_messages(&map);
                        messages.push(message.clone());
                        map.insert("messages".into(), Value::Array(messages));
                        if message.get("stopReason").and_then(Value::as_str) == Some("error") {
                            let text = message
                                .get("errorMessage")
                                .and_then(Value::as_str)
                                .unwrap_or("Provider error")
                                .to_string();
                            map.insert("error".into(), Value::String(text));
                        }
                        if let Err(e) = service.commit(session, map) {
                            *self.fatal.lock().unwrap() = Some(e);
                            self.run.cancel.cancel();
                            return;
                        }
                        if duplicate {
                            *self.fatal.lock().unwrap() =
                                Some("Duplicate tool call IDs in assistant response".to_string());
                            return;
                        }
                        // Accounting writes are host persistence but
                        // never rewrite a committed response (TS logs
                        // and continues, agent/plugin-agents.ts:221-227).
                        let usage_admitted = message.get("stopReason").and_then(Value::as_str)
                            != Some("aborted")
                            && dd2_admitted
                            && message.get("usage").is_some_and(Value::is_object);
                        if usage_admitted {
                            if let Some(usage) = message.get("usage") {
                                if let Err(e) = append_plugin_usage(
                                    &service.data_directory,
                                    &self.def.model,
                                    usage,
                                ) {
                                    tracing::error!(
                                        plugin_id = %service.plugin_id,
                                        definition_id = %self.def.id,
                                        error = %e,
                                        "plugin agent accounting failure"
                                    );
                                }
                            }
                        }
                    }
                    Some("toolResult") => {
                        let tool_call_id = message
                            .get("toolCallId")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        if !self.inputs.lock().unwrap().contains_key(&tool_call_id) {
                            service.save_result(session, self, message);
                        }
                    }
                    _ => {}
                }
            }
            "tool_execution_end" => {
                let tool_call_id = event
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let tool_name = event
                    .get("toolName")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let is_error = event
                    .get("isError")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let captured = self.inputs.lock().unwrap().get(&tool_call_id).cloned();
                if captured.is_some() && !is_error {
                    let input = captured.unwrap();
                    let mut map = session.record_map();
                    let mut pending = rec_pending(&map);
                    pending.push(json!({
                        "toolCallId": tool_call_id,
                        "toolName": tool_name,
                        "input": input,
                    }));
                    map.insert("pending".into(), Value::Array(pending));
                    if let Err(e) = service.commit(session, map) {
                        *self.fatal.lock().unwrap() = Some(e);
                        self.run.cancel.cancel();
                        return;
                    }
                } else {
                    self.inputs.lock().unwrap().remove(&tool_call_id);
                    let result = event.get("result").cloned().unwrap_or(Value::Null);
                    let mut msg = Map::new();
                    msg.insert("role".into(), Value::String("toolResult".to_string()));
                    msg.insert("toolCallId".into(), Value::String(tool_call_id.clone()));
                    msg.insert("toolName".into(), Value::String(tool_name.clone()));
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
                    msg.insert("isError".into(), Value::Bool(is_error));
                    if let Some(d) = event.get("durationMs") {
                        msg.insert("durationMs".into(), d.clone());
                    }
                    msg.insert("timestamp".into(), Value::from(now_ms()));
                    service.save_result(session, self, Value::Object(msg));
                }
                if !is_error {
                    let end_run = self
                        .def
                        .tools
                        .iter()
                        .find(|t| t.name == tool_name)
                        .is_some_and(|t| {
                            matches!(&t.kind, AgentToolDefKind::Server { end_run: true, .. })
                        });
                    if end_run {
                        self.ended_by_tool.store(true, Ordering::SeqCst);
                    }
                }
            }
            _ => {}
        }
    }
}
