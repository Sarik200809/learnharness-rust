//! Side-chat service: durable per-segment helper threads, the tool-less
//! streamed side answer, and the delivery-watermark feeds into main
//! turns. TS: `src/server/side-chat.ts`, `src/agent/side-chat.ts`,
//! `src/server/side-context-budget.ts` — spec 03 §5.
//!
//! A side answer is NOT an application turn: no liveness, no tools, no
//! main-turn blocking. The raw exchange persists in
//! `ChatRecord.sideChats`; main requests append attributed
//! `side-question` entries (pure ledger in `lh-core::side_chat`) only
//! when a request actually carries them — integration lives in
//! `crate::turn` (prospective checks, `contextUpdates`/`validateContext`
//! hooks, settlement filter).
//!
//! Pi hook empirics (verified against pi-agent-core 1.7.0
//! `agent-loop.js`/`agent.js` + a scratch faux run, Dec 2026):
//! `prepareNextTurnWithContext` receives `{message, toolResults,
//! context, newMessages}` and returns an `AgentLoopTurnUpdate`
//! (`{messages}` appends, emitted + pushed to state before the next
//! request). `prepareRequest` (our validate seam) runs before EVERY
//! request incl. the first, after prepared messages joined. Throwing
//! from either lands in `Agent.runWithLifecycle`, which synthesizes
//! the failed assistant itself: `content:[{type:"text",text:""}]`,
//! zero usage/cost, `stopReason:"error"`, `errorMessage` = thrown
//! text — exactly the TS local budget-refusal shape. No host-side
//! synthesis is needed.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use lh_core::chat::{CallUsage, ChatKind, ChatRecord, SideChatMessage, SideChatThread, TurnUsage};
use lh_core::compaction::{
    effective_threshold_tokens, utf16_len, ModelIdentity, COMPACTION_RESERVE_TOKENS,
};
use lh_core::ids::{new_id, now_iso, now_ms};
use lh_core::messages as lh_messages;
use lh_pi_client::{PiClient, RunHandler};
use lh_pi_protocol::*;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, Notify};
use tokio_util::sync::CancellationToken;

use crate::app::{App, AppError, AppEvent};
use crate::turn::prompt_switches_of;

/// TS `SIDE_CONTEXT_BUDGET_ERROR` (`side-context-budget.ts:5`), verbatim.
pub const SIDE_CONTEXT_BUDGET_ERROR: &str = "New side-chat exchanges exceed the selected model's context budget. The tutor paused before sending this request. Completed work and all pending side exchanges have been kept. Retry to let normal compaction free older lesson history, or select a model with a larger context window.";

/// One streamed side-answer event. Wire shapes mirror TS
/// `SideStreamEvent` (`server/side-chat.ts:26-30`): `thread`, `text`
/// (full text so far), `done`, `error` (NDJSON for lh-http later).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SideStreamEvent {
    Thread { thread: SideChatThread },
    Text { text: String },
    Done { thread: SideChatThread },
    Error { error: String },
}

/// An attach consumer's view (TS `responseFor`, side-chat.ts:78-111):
/// swing the `thread` snapshot first, then `catchup_text` as a `text`
/// event when a run is live, then live events off `rx` until a
/// `done`/`error` terminal. `finished` = no run was live: the consumer
/// emits `thread` + `done` immediately and `rx` is already closed.
pub struct SideAskAttach {
    pub thread: SideChatThread,
    pub catchup_text: Option<String>,
    pub rx: mpsc::UnboundedReceiver<SideStreamEvent>,
    pub finished: bool,
}

impl std::fmt::Debug for SideAskAttach {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SideAskAttach")
            .field("thread", &self.thread)
            .field("catchup_text", &self.catchup_text)
            .field("finished", &self.finished)
            .finish_non_exhaustive()
    }
}

// ─── run registry ─────────────────────────────────────────────────────────────

/// One in-flight side answer (TS `SideRun`, side-chat.ts:38-47).
pub(crate) struct SideRun {
    pub run_id: String,
    pub answer_id: String,
    pub model_stamp: String,
    pub operation_id: Option<String>,
    pub text: StdMutex<String>,
    pub updated_at: StdMutex<String>,
    pub listeners: StdMutex<Vec<mpsc::UnboundedSender<SideStreamEvent>>>,
    pub cancel: CancellationToken,
    done: Notify,
    finished: StdMutex<bool>,
}

impl SideRun {
    fn broadcast(&self, event: SideStreamEvent) {
        let mut listeners = self.listeners.lock().unwrap();
        listeners.retain(|tx| tx.send(event.clone()).is_ok());
    }

    async fn wait_settled(&self) {
        loop {
            let notified = self.done.notified();
            tokio::pin!(notified);
            let _ = notified.as_mut().enable();
            if *self.finished.lock().unwrap() {
                return;
            }
            notified.await;
        }
    }

    fn finish(&self) {
        *self.finished.lock().unwrap() = true;
        self.done.notify_waiters();
    }
}

fn make_attach(thread: SideChatThread, run: Option<&Arc<SideRun>>) -> SideAskAttach {
    match run {
        Some(run) => {
            // Register FIRST (task/TS responseFor order relaxed only in
            // that TS adds the listener after writing thread+catchup;
            // registering first can only miss nothing the catchup text
            // doesn't already carry).
            let (tx, rx) = mpsc::unbounded_channel();
            run.listeners.lock().unwrap().push(tx);
            let catchup_text = run.text.lock().unwrap().clone();
            SideAskAttach {
                thread,
                catchup_text: Some(catchup_text),
                rx,
                finished: false,
            }
        }
        None => {
            let (_tx, rx) = mpsc::unbounded_channel();
            SideAskAttach {
                thread,
                catchup_text: None,
                rx,
                finished: true,
            }
        }
    }
}

// ─── the answerer seam ────────────────────────────────────────────────────────

/// One side-answer invocation. `turns` are the TS-shaped model turns
/// (`sideChatModelTurns` + working append); `spec` is the resolved side
/// model (faux placeholder unpopped — the production answerer pops the
/// shared queue front at run start, like turns/compaction).
pub struct SideAnswerRequest {
    pub run_id: String,
    pub chat_id: String,
    pub spec: ModelSpec,
    /// Catalog `api` for replayed assistant turns (TS
    /// `engine.model.api`); falls back to the provider id.
    pub api: String,
    pub instructions: String,
    pub turns: Vec<lh_core::side_chat::SideModelTurn>,
    pub cancel: CancellationToken,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SideAnswerOutcomeKind {
    Done,
    Aborted,
    Error,
}

/// How a side answer ended (TS `SideAnswerResult`, agent/side-chat.ts:62-71).
#[derive(Debug, Clone)]
pub struct SideAnswerOutcome {
    pub text: String,
    pub outcome: SideAnswerOutcomeKind,
    pub error_message: Option<String>,
    pub usage: Option<CallUsage>,
}

/// The streamed side call. Production is [`PiSideAnswerer`]; tests
/// inject doubles via `App::set_side_answerer` (TS `engineFor` seam,
/// side-chat.ts:32-37).
#[async_trait]
pub trait SideAnswerer: Send + Sync {
    async fn run(
        &self,
        req: SideAnswerRequest,
        on_text: Arc<dyn Fn(String) + Send + Sync>,
    ) -> SideAnswerOutcome;
}

/// Stream callbacks for one production side run: full-text-so-far on
/// every assistant `message_update` (replace-slot law, TS
/// `streamSideAnswer` onText).
struct SideAnswerHandler {
    on_text: Arc<dyn Fn(String) + Send + Sync>,
    last_text: Arc<StdMutex<String>>,
    /// DD-2 unadmitted assistant ids captured at `message_end` (S2c):
    /// the transcript carries no annotation, so the append gate reads
    /// this set (TS `usageWasAdmitted`, side-chat.ts:213).
    unadmitted_ids: Arc<StdMutex<HashSet<String>>>,
}

#[async_trait]
impl RunHandler for SideAnswerHandler {
    async fn execute_tool(&self, _params: ToolExecuteParams) -> ToolResult {
        // Tools are empty by construction; honest refusal if reached.
        ToolResult::error("the side answerer runs with no tools", json!({}))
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
                    if let Some(id) = lh_messages::id(message) {
                        self.unadmitted_ids.lock().unwrap().insert(id.to_string());
                    }
                }
            }
        }
        if event.get("type").and_then(Value::as_str) == Some("message_update") {
            let msg = &event["message"];
            if lh_messages::role(msg) == "assistant" {
                let text = lh_messages::text_of(msg);
                let mut last = self.last_text.lock().unwrap();
                if text != *last {
                    *last = text.clone();
                    (self.on_text)(text);
                }
            }
        }
    }
}

/// The production side answerer: one tool-less Pi run over TS-shaped
/// turns (TS `streamSideAnswer`, agent/side-chat.ts:86-153). Direct —
/// no worker pool: `worker_concurrency: None` and
/// `bypass_worker_admission: true` (the compaction precedent), since
/// TS streams via pi-ai directly with no worker scope. Reported
/// choice: the task brief's `bypass=false` would still wrap the
/// streamFn pool-sidecar-side (`admitted` is true whenever bypass is
/// false), so `true` is the faithful "no worker scope" mirror.
pub struct PiSideAnswerer {
    pi: PiClient,
    faux_scripts: Option<Arc<StdMutex<VecDeque<FauxScript>>>>,
}

impl PiSideAnswerer {
    pub fn new(pi: PiClient, faux_scripts: Option<Arc<StdMutex<VecDeque<FauxScript>>>>) -> Self {
        Self { pi, faux_scripts }
    }

    /// Spend one shared faux script at run start (job_faux_scripts
    /// style against the TURN queue: TS tests inject a per-test
    /// engine; Rust tests must sequence scripts across turns and
    /// side asks — the queue is shared by design).
    fn model_for_run(&self, spec: &ModelSpec) -> ModelSpec {
        let mut model = spec.clone();
        if model.provider == "faux" {
            if let Some(queue) = &self.faux_scripts {
                if let Some(script) = queue.lock().unwrap().pop_front() {
                    model.faux = Some(script);
                }
            }
        }
        model
    }
}

#[async_trait]
impl SideAnswerer for PiSideAnswerer {
    async fn run(
        &self,
        req: SideAnswerRequest,
        on_text: Arc<dyn Fn(String) + Send + Sync>,
    ) -> SideAnswerOutcome {
        let now = now_ms();
        let zero_usage = json!({
            "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}
        });
        let messages: Vec<Value> = req
            .turns
            .iter()
            .map(|turn| {
                if turn.role == "user" {
                    json!({"role": "user", "content": turn.text, "timestamp": now})
                } else {
                    json!({
                        "role": "assistant",
                        "content": [{"type": "text", "text": turn.text}],
                        "api": req.api,
                        "provider": req.spec.provider,
                        "model": req.spec.id,
                        "usage": zero_usage,
                        "stopReason": "stop",
                        "timestamp": now,
                    })
                }
            })
            .collect();
        let last_text = Arc::new(StdMutex::new(String::new()));
        let unadmitted_ids = Arc::new(StdMutex::new(HashSet::new()));
        let handler = Arc::new(SideAnswerHandler {
            on_text,
            last_text: last_text.clone(),
            unadmitted_ids: unadmitted_ids.clone(),
        });
        let params = AgentRunParams {
            run_id: req.run_id.clone(),
            model: self.model_for_run(&req.spec),
            system_prompt: req.instructions.clone(),
            tools: vec![],
            messages,
            // None -> agent.continue() from `messages` (turns end with
            // the learner's question).
            prompt: None,
            hooks: Hooks {
                finish_turn: false,
                prepare_arguments: false,
                context_updates: false,
                validate_context: false,
            },
            tool_execution: None,
            // Session-id law (agent/side-chat.ts:118): Claude Code
            // never gets a resumable session identity; every other
            // provider gets the chat id (OpenCode Go routing header).
            session_id: (req.spec.provider != "claude-code").then(|| req.chat_id.clone()),
            worker_concurrency: None,
            bypass_worker_admission: true,
            background: false,
        };
        let streamed_text = {
            let last_text = last_text.clone();
            move || last_text.lock().unwrap().clone()
        };
        let result = self.pi.run_agent(params, handler).await;
        match result {
            Err(e) => {
                if req.cancel.is_cancelled() {
                    SideAnswerOutcome {
                        text: streamed_text(),
                        outcome: SideAnswerOutcomeKind::Aborted,
                        error_message: None,
                        usage: None,
                    }
                } else {
                    SideAnswerOutcome {
                        text: streamed_text(),
                        outcome: SideAnswerOutcomeKind::Error,
                        error_message: Some(e.to_string()),
                        usage: None,
                    }
                }
            }
            Ok(r) => {
                let last_assistant = r
                    .messages
                    .iter()
                    .rev()
                    .find(|m| lh_messages::role(m) == "assistant");
                // DD-2 gate (S2c): unadmitted subscription usage never
                // reaches the append site (side-chat.ts:213 —
                // `usageWasAdmitted` + `sideUsageAdmitted !== false`;
                // the cycle stamp folds the lifecycle denial in).
                let usage = last_assistant
                    .filter(|m| {
                        !unadmitted_ids
                            .lock()
                            .unwrap()
                            .contains(lh_messages::id(m).unwrap_or_default())
                    })
                    .and_then(|m| m.get("usage"))
                    .map(|u| {
                    let num = |key: &str| u.get(key).and_then(Value::as_f64);
                    CallUsage {
                        input_tokens: num("input"),
                        output_tokens: num("output"),
                        cache_read_tokens: num("cacheRead"),
                        cache_write_tokens: num("cacheWrite"),
                        cache_write_1h_tokens: Some(num("cacheWrite1h").unwrap_or(0.0)),
                        reasoning_tokens: Some(num("reasoning").unwrap_or(0.0)),
                        extra: Default::default(),
                    }
                });
                match last_assistant {
                    None => SideAnswerOutcome {
                        text: streamed_text(),
                        outcome: SideAnswerOutcomeKind::Error,
                        error_message: Some("The model stream ended without a result.".to_string()),
                        usage,
                    },
                    Some(m) => {
                        let text = {
                            let t = lh_messages::text_of(m);
                            if t.is_empty() {
                                streamed_text()
                            } else {
                                t
                            }
                        };
                        match m.get("stopReason").and_then(Value::as_str) {
                            Some("aborted") => SideAnswerOutcome {
                                text,
                                outcome: SideAnswerOutcomeKind::Aborted,
                                error_message: None,
                                usage,
                            },
                            Some("error") => SideAnswerOutcome {
                                text,
                                outcome: SideAnswerOutcomeKind::Error,
                                error_message: Some(
                                    m.get("errorMessage")
                                        .and_then(Value::as_str)
                                        .map(str::to_string)
                                        .or_else(|| r.error_message.clone())
                                        .unwrap_or_else(|| "The model call failed.".to_string()),
                                ),
                                usage,
                            },
                            _ => SideAnswerOutcome {
                                text,
                                outcome: SideAnswerOutcomeKind::Done,
                                error_message: None,
                                usage,
                            },
                        }
                    }
                }
            }
        }
    }
}

// ─── spec resolution + key gate ───────────────────────────────────────────────

/// The side model's spec (TS `resolveSideQuestionSpec`,
/// settings-resolution.ts:135-144): the chat's conversation chain
/// (record override → strong slot) under the
/// `agent.models.sideQuestion` field-by-field override. Test seam:
/// the shared faux queue front (peeked, never popped here).
pub(crate) fn resolve_side_question_spec(app: &App, record: &ChatRecord) -> Option<ModelSpec> {
    if let Some(q) = &app.inner.config.faux_scripts {
        let script = q.lock().unwrap().front().cloned().unwrap_or_default();
        return Some(ModelSpec {
            provider: "faux".into(),
            id: "faux".into(),
            thinking_level: None,
            faux: Some(script),
            custom_provider: None,
        });
    }
    let settings = app.inner.settings.load().unwrap_or_default();
    let strong = settings.model_slot("strong");
    let conversation_model = record
        .model_override()
        .or_else(|| strong.as_ref().map(|s| (s.provider.clone(), s.id.clone())));
    let conversation_thinking = record
        .thinking_override()
        .or_else(|| strong.and_then(|s| s.thinking_level.clone()));
    let override_role = settings.role_override("sideQuestion");
    let model = override_role
        .as_ref()
        .and_then(|o| o.model.clone())
        .or(conversation_model)?;
    let thinking_level = override_role
        .and_then(|o| o.thinking_level)
        .or(conversation_thinking);
    let mut spec = ModelSpec {
        provider: model.0,
        id: model.1,
        thinking_level,
        faux: None,
        custom_provider: None,
    };
    crate::turn::attach_custom(app, &mut spec);
    Some(spec)
}

/// Side key gate (PORT-PLAN Q4 delegated): subscription providers and
/// Claude Code pass through (no subscription cycle ported yet);
/// everything else uses the BYOK table (`provider_key_present`).
fn side_key_present(app: &App, provider: &str) -> bool {
    if provider == "claude-code" || crate::jobs::is_subscription_provider(provider) {
        return true;
    }
    crate::jobs::provider_key_present(app, provider)
}

// ─── budget law (side-context-budget.ts) ──────────────────────────────────────

const CLAUDE_CODE_PROVIDER: &str = "claude-code";
const CLAUDE_CODE_API: &str = "claude-code-cli";

/// Historical local failures have no persisted discriminator; require
/// Pi's exact synthesized shape (TS `isLocalSideBudgetFailure`,
/// side-context-budget.ts:20-28).
pub(crate) fn is_local_side_budget_failure(message: &Value, model: &str) -> bool {
    if lh_messages::role(message) != "assistant"
        || message.get("provider").and_then(Value::as_str) != Some(CLAUDE_CODE_PROVIDER)
        || message.get("api").and_then(Value::as_str) != Some(CLAUDE_CODE_API)
        || message.get("model").and_then(Value::as_str) != Some(model)
        || message.get("stopReason").and_then(Value::as_str) != Some("error")
        || message.get("errorMessage").and_then(Value::as_str) != Some(SIDE_CONTEXT_BUDGET_ERROR)
        || message.get("responseId").is_some()
        || message.get("cliContextWindow").is_some()
    {
        return false;
    }
    let Some(content) = message.get("content").and_then(Value::as_array) else {
        return false;
    };
    if !content.iter().all(|b| {
        b.get("type").and_then(Value::as_str) == Some("text")
            && b.get("text").and_then(Value::as_str) == Some("")
    }) {
        return false;
    }
    let Some(usage) = message.get("usage").and_then(Value::as_object) else {
        return false;
    };
    let zero = |key: &str| usage.get(key).and_then(Value::as_f64) == Some(0.0);
    if !["input", "output", "cacheRead", "cacheWrite", "totalTokens"]
        .iter()
        .all(|k| zero(k))
    {
        return false;
    }
    if !["reasoning", "cacheWrite1h"]
        .iter()
        .all(|k| match usage.get(*k) {
            None | Some(Value::Null) => true,
            Some(v) => v.as_f64() == Some(0.0),
        })
    {
        return false;
    }
    match usage.get("cost") {
        None | Some(Value::Null) => true,
        Some(Value::Object(costs)) => costs.values().all(|c| c.as_f64() == Some(0.0)),
        Some(_) => false,
    }
}

/// The window side admission budgets against (TS `sideContextWindow`,
/// side-context-budget.ts:11-15): catalog for everyone except Claude
/// Code, whose CLI placeholders are never capacity — only the latest
/// genuine session report for the selected identity counts.
pub(crate) fn side_context_window(
    messages: &[Value],
    provider: &str,
    id: &str,
    catalog_window: Option<u64>,
    retry: bool,
) -> Option<u64> {
    if provider != CLAUDE_CODE_PROVIDER {
        return catalog_window;
    }
    let filtered: Vec<Value> = if retry {
        messages
            .iter()
            .filter(|m| !is_local_side_budget_failure(m, id))
            .cloned()
            .collect()
    } else {
        messages.to_vec()
    };
    match lh_messages::cli_context_window_of(&filtered) {
        Some((identity, tokens)) if identity == format!("{provider}:{id}") => Some(tokens),
        _ => None,
    }
}

/// The unanchored-projection system-prompt term (chat-handler.ts:384,
/// compaction.rs `system_prompt_tokens` law, replicated here because
/// that helper is compaction-private).
fn system_prompt_tokens_for(record: &ChatRecord) -> u64 {
    let kind = if record.kind() == ChatKind::Practice {
        lh_agent::AgentKind::Practice
    } else {
        lh_agent::AgentKind::Teacher
    };
    let prompt = lh_agent::system_prompt(kind);
    (utf16_len(&prompt).div_ceil(4)) as u64
}

/// Hard admission (TS `fitsSideContext`, chat-handler.ts:386-400):
/// projected tokens (system filtered) vs `window - reserve`, or the
/// effective compaction threshold when the window is unknown.
pub(crate) fn fits_side_context(
    app: &App,
    record: &ChatRecord,
    model: &ModelSpec,
    live: &[Value],
    retry: bool,
) -> bool {
    let live_filtered: Vec<Value> = live
        .iter()
        .filter(|m| lh_messages::role(m) != "system")
        .cloned()
        .collect();
    let key = format!("{}:{}", model.provider, model.id);
    let catalog = app.price_catalog();
    let catalog_window = catalog.context_window(&key);
    let max_tokens = catalog
        .model_info(&key)
        .and_then(|i| i.max_tokens)
        .unwrap_or(0);
    let settings = app.inner.settings.load().unwrap_or_default();
    let threshold =
        effective_threshold_tokens(Some(settings.compaction_threshold()), catalog_window);
    // CLI-window report history (chat-handler.ts:391-397): saved record
    // plus any live-only messages, so a retry-omitted tail cannot
    // revive an invalidated report.
    let saved: &[Value] = if model.provider == CLAUDE_CODE_PROVIDER {
        record.messages()
    } else {
        &[]
    };
    let report_history: Vec<Value> = if saved.is_empty() {
        live_filtered.clone()
    } else {
        let saved_ids: HashSet<&str> = saved.iter().filter_map(|m| lh_messages::id(m)).collect();
        let mut hist = saved.to_vec();
        hist.extend(
            live_filtered
                .iter()
                .filter(|m| lh_messages::id(m).is_none_or(|id| !saved_ids.contains(id)))
                .cloned(),
        );
        hist
    };
    let window = side_context_window(
        &report_history,
        &model.provider,
        &model.id,
        catalog_window,
        retry,
    );
    let budget: u64 = match window {
        None => threshold,
        Some(w) => w
            .saturating_sub(COMPACTION_RESERVE_TOKENS.min(max_tokens))
            .max(1),
    };
    let estimate_model = if settings.compaction_include_reasoning() {
        catalog.model_info(&key).map(|info| ModelIdentity {
            api: info.api.clone().unwrap_or_default(),
            provider: info.provider.clone(),
            id: info.id.clone(),
        })
    } else {
        None
    };
    crate::compaction::projected_context_tokens(
        &live_filtered,
        system_prompt_tokens_for(record),
        estimate_model.as_ref(),
    ) <= budget as f64
}

// ─── retry drops (input-events.ts:424-447 + side-context-budget.ts:33-41) ────

fn is_side_question_marker(m: &Value) -> bool {
    lh_messages::role(m) == "custom"
        && matches!(
            m.get("customType").and_then(Value::as_str),
            Some("side-question" | "side-question-told")
        )
}

/// Walk back over failed assistants + plan-block/side markers. Returns
/// (omitted ids, `before` index). TS `failedTail` (input-events.ts:440-447).
fn failed_tail(messages: &[Value]) -> (HashSet<String>, Option<usize>) {
    let mut ids = HashSet::new();
    let mut i = messages.len();
    while i > 0 {
        let m = &messages[i - 1];
        if lh_messages::role(m) == "assistant"
            && m.get("stopReason").and_then(Value::as_str) == Some("error")
        {
            ids.insert(lh_messages::id(m).unwrap_or_default().to_string());
            i -= 1;
        } else if lh_messages::role(m) == "custom"
            && (m.get("customType").and_then(Value::as_str) == Some("plan-block")
                || is_side_question_marker(m))
        {
            i -= 1;
        } else {
            break;
        }
    }
    let before = if i > 0 { Some(i - 1) } else { None };
    (ids, before)
}

/// The trailing failed assistant past plan/compaction/side markers,
/// if the record ends (modulo markers) in one. TS
/// `failedResponseAtEnd` (input-events.ts:399-406).
fn failed_response_at_end(messages: &[Value]) -> Option<&Value> {
    for m in messages.iter().rev() {
        if lh_messages::role(m) == "custom"
            && matches!(
                m.get("customType").and_then(Value::as_str),
                Some("plan-block" | "compaction")
            )
        {
            continue;
        }
        if is_side_question_marker(m) {
            continue;
        }
        return (lh_messages::role(m) == "assistant"
            && m.get("stopReason").and_then(Value::as_str) == Some("error"))
        .then_some(m);
    }
    None
}

/// TS `retryDrops` (input-events.ts:424-436) with its exact refusal
/// strings (the `ChatInputError` messages).
pub(crate) fn retry_drops(messages: &[Value]) -> Result<HashSet<String>, String> {
    let (ids, before) = failed_tail(messages);
    if ids.is_empty() {
        if let Some(failure) = failed_response_at_end(messages) {
            let error = failure
                .get("errorMessage")
                .and_then(Value::as_str)
                .unwrap_or("An error occurred.");
            return Err(format!(
                "{error}\n\nThis response cannot be retried after compaction. Send a new message to continue."
            ));
        }
        return Err("retry input requires a failed turn to retry".to_string());
    }
    match before {
        Some(idx) if lh_messages::role(&messages[idx]) != "assistant" => Ok(ids),
        _ => Err("retry input leaves no input to continue from".to_string()),
    }
}

/// Only a local budget Retry may cross compaction performed by ITS
/// OWN preflight gate (TS `sideBudgetRetryDrops`,
/// side-context-budget.ts:33-41).
pub(crate) fn side_budget_retry_drops(
    before: &[Value],
    after: &[Value],
) -> Option<HashSet<String>> {
    let omitted = retry_drops(before).ok()?;
    let latest_failure = before
        .iter()
        .rev()
        .find(|m| omitted.contains(lh_messages::id(m).unwrap_or_default()))?;
    if lh_messages::role(latest_failure) != "assistant"
        || latest_failure.get("errorMessage").and_then(Value::as_str)
            != Some(SIDE_CONTEXT_BUDGET_ERROR)
    {
        return None;
    }
    if after.len() < before.len() {
        return None;
    }
    if before
        .iter()
        .enumerate()
        .any(|(index, m)| lh_messages::id(m) != after.get(index).and_then(lh_messages::id))
    {
        return None;
    }
    if !after[before.len()..].iter().all(|m| {
        lh_messages::role(m) == "custom"
            && m.get("customType").and_then(Value::as_str) == Some("compaction")
    }) {
        return None;
    }
    Some(omitted)
}

// ─── delivery feeds (used by turn.rs) ─────────────────────────────────────────

/// TS `hasUnresolvedQuestion` (native-messages.ts:886-888).
pub(crate) fn has_unresolved_question(messages: &[Value]) -> bool {
    !lh_messages::question_calls_of(messages).is_empty()
        || lh_messages::plugin_question_calls_of(messages)
            .iter()
            .any(|c| {
                matches!(
                    c.status,
                    lh_messages::PluginQuestionCallStatus::Answerable
                        | lh_messages::PluginQuestionCallStatus::Unreadable
                )
            })
}

/// Live snapshots incl. pending synthetics (TS `snapshot`,
/// side-chat.ts:236-244). An unknown chat reads as no threads.
pub(crate) fn snapshot_side_chats(app: &App, chat_id: &str) -> Vec<SideChatThread> {
    let Ok(record) = app.load_chat(chat_id) else {
        return Vec::new();
    };
    let runs = app.inner.side_runs.lock().unwrap();
    record
        .side_chats()
        .into_iter()
        .map(|thread| {
            let run = runs.get(&(chat_id.to_string(), thread.id.clone()));
            match run {
                Some(run) => {
                    let mut messages = thread.messages.clone();
                    messages.push(SideChatMessage {
                        id: run.answer_id.clone(),
                        role: "assistant".into(),
                        text: run.text.lock().unwrap().clone(),
                        quotes: None,
                        at: run.updated_at.lock().unwrap().clone(),
                        quote_citations: None,
                        model: Some(run.model_stamp.clone()),
                        request_id: None,
                        stopped: None,
                        pending: Some(true),
                        error: None,
                        extra: Default::default(),
                    });
                    SideChatThread { messages, ..thread }
                }
                None => thread,
            }
        })
        .collect()
}

/// Prospective delivery entries for a would-be main request (TS
/// chat-handler.ts:598-601): sibling questions defer ALL delivery
/// until every native result is adjacent in `after`.
pub(crate) fn prospective_side_entries(
    app: &App,
    record: &ChatRecord,
    after: &[Value],
) -> Vec<Value> {
    if has_unresolved_question(after) {
        return Vec::new();
    }
    let threads = snapshot_side_chats(app, record.id());
    lh_core::side_chat::side_conversation_entries(record.messages(), &threads, after, &now_iso())
}

// ─── service operations ───────────────────────────────────────────────────────

pub(crate) fn list_side_chats(
    app: &App,
    chat_id: &str,
) -> Result<(Vec<SideChatThread>, HashMap<String, String>), AppError> {
    let record = app.load_chat(chat_id)?;
    let threads = record.side_chats();
    let runs = app.inner.side_runs.lock().unwrap();
    let mut answering = HashMap::new();
    for thread in &threads {
        if let Some(run) = runs.get(&(chat_id.to_string(), thread.id.clone())) {
            answering.insert(thread.id.clone(), run.text.lock().unwrap().clone());
        }
    }
    Ok((threads, answering))
}

pub(crate) fn attach_side_chat(
    app: &App,
    chat_id: &str,
    thread_id: &str,
) -> Result<SideAskAttach, AppError> {
    let record = app.load_chat(chat_id)?;
    let thread = record
        .side_chats()
        .into_iter()
        .find(|t| t.id == thread_id)
        .ok_or(AppError::SideThreadNotFound)?;
    let run = app
        .inner
        .side_runs
        .lock()
        .unwrap()
        .get(&(chat_id.to_string(), thread_id.to_string()))
        .cloned();
    Ok(make_attach(thread, run.as_ref()))
}

pub(crate) fn set_side_open(
    app: &App,
    chat_id: &str,
    thread_id: &str,
    open: bool,
) -> Result<SideChatThread, AppError> {
    let mut found: Option<SideChatThread> = None;
    let stored = app
        .inner
        .chats
        .update_side_chats(chat_id, |current| {
            current
                .into_iter()
                .map(|mut thread| {
                    if thread.id == thread_id {
                        thread.open = open;
                        found = Some(thread.clone());
                    }
                    thread
                })
                .collect()
        })
        .map_err(|e| AppError::Store(e.to_string()))?;
    if stored.is_none() {
        return Err(AppError::NotFound);
    }
    let thread = found.ok_or(AppError::SideThreadNotFound)?;
    app.emit(AppEvent::SideChatsChanged {
        chat_id: chat_id.to_string(),
    });
    Ok(thread)
}

pub(crate) async fn stop_side_chat(app: &App, chat_id: &str, thread_id: &str) -> bool {
    let run = app
        .inner
        .side_runs
        .lock()
        .unwrap()
        .get(&(chat_id.to_string(), thread_id.to_string()))
        .cloned();
    let Some(run) = run else {
        return false;
    };
    run.cancel.cancel();
    let _ = app.inner.pi.abort(&run.run_id).await;
    true
}

pub(crate) async fn stop_all_side_chats(app: &App, chat_id: &str) {
    let runs: Vec<Arc<SideRun>> = app
        .inner
        .side_runs
        .lock()
        .unwrap()
        .iter()
        .filter(|((c, _), _)| c == chat_id)
        .map(|(_, r)| r.clone())
        .collect();
    for run in runs {
        run.cancel.cancel();
        let _ = app.inner.pi.abort(&run.run_id).await;
    }
}

/// Synchronous cancellation for the (sync) delete path: tokens cancel
/// immediately; Pi aborts are spawned best-effort when a runtime is
/// current. Settles then find the chat gone and drop their answers
/// (TS `stopAll` + `updateSideChats` returning undefined).
pub(crate) fn cancel_all_side_chats_sync(app: &App, chat_id: &str) {
    let runs: Vec<Arc<SideRun>> = app
        .inner
        .side_runs
        .lock()
        .unwrap()
        .iter()
        .filter(|((c, _), _)| c == chat_id)
        .map(|(_, r)| r.clone())
        .collect();
    for run in &runs {
        run.cancel.cancel();
    }
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        let pi = app.inner.pi.clone();
        for run in runs {
            let run_id = run.run_id.clone();
            let pi = pi.clone();
            handle.spawn(async move {
                let _ = pi.abort(&run_id).await;
            });
        }
    }
}

pub(crate) async fn side_chat_settled(app: &App, chat_id: &str, thread_id: &str) {
    let run = app
        .inner
        .side_runs
        .lock()
        .unwrap()
        .get(&(chat_id.to_string(), thread_id.to_string()))
        .cloned();
    if let Some(run) = run {
        run.wait_settled().await;
    }
}

/// JS `slice(0, max)` in UTF-16 units, without an ellipsis (the TS
/// anchor derivation at side-chat.ts:138).
fn slice_utf16(text: &str, max: usize) -> String {
    let mut units = 0usize;
    let mut out = String::new();
    for c in text.chars() {
        let u = c.len_utf16();
        if units + u > max {
            break;
        }
        out.push(c);
        units += u;
    }
    out
}

/// Ask (or retry) a side question and attach to the run (TS `ask`,
/// side-chat.ts:120-234). No awaits between the registry check, the
/// durable persist, and the run registration (the `side_runs` lock is
/// held across all three; the store write is synchronous).
pub(crate) async fn ask_side_chat(
    app: &App,
    chat_id: &str,
    input: lh_core::side_chat::SideAskInput,
) -> Result<SideAskAttach, AppError> {
    // beforeAsk (TS): nothing model-facing interleaves with compaction.
    app.await_compaction(chat_id).await;
    let initial = app.load_chat(chat_id)?;
    // Engine resolution (TS productionEngineFor): spec -> refusal ->
    // key gate. The side answer's model stamp and hard-budget window
    // ride the resolved spec + catalog.
    let Some(spec) = resolve_side_question_spec(app, &initial) else {
        return Err(AppError::ModelsNotConfigured);
    };
    if !side_key_present(app, &spec.provider) {
        return Err(AppError::ProviderKeyMissing {
            provider: spec.provider.clone(),
            slots: vec!["strong".to_string()],
        });
    }
    let record = app.load_chat(chat_id)?;
    let threads = record.side_chats();
    let mut target: Option<SideChatThread> = if let Some(thread_id) = &input.thread_id {
        let found = threads.iter().find(|t| &t.id == thread_id).cloned();
        if found.is_none() {
            return Err(AppError::SideThreadNotFound);
        }
        found
    } else {
        None
    };
    if target.is_none() {
        if let Some(anchor) = &input.anchor {
            let segment =
                lh_core::side_chat::side_segment_id(record.messages(), Some(&anchor.message_id));
            let Some(segment) = segment else {
                return Err(AppError::Invalid(
                    "The source is not a teaching segment in this session".to_string(),
                ));
            };
            target = threads
                .iter()
                .find(|t| t.anchor.message_id == segment)
                .cloned()
                .or_else(|| {
                    let failed = lh_core::coverage::failed_output_call_ids(record.messages());
                    let block_text = record
                        .messages()
                        .iter()
                        .find(|m| {
                            lh_messages::id(m) == Some(segment.as_str())
                                && lh_messages::role(m) == "assistant"
                        })
                        .map(|m| {
                            slice_utf16(
                                &lh_core::coverage::user_facing_text_of(
                                    m.get("content"),
                                    Some(&failed),
                                )
                                .join("\n\n"),
                                lh_core::side_chat::SIDE_QUOTE_MAX_CHARS,
                            )
                        })
                        .unwrap_or_default();
                    let block_text = if block_text.is_empty() {
                        "This teaching segment and its associated question.".to_string()
                    } else {
                        block_text
                    };
                    Some(lh_core::side_chat::new_side_thread(
                        lh_core::chat::SideChatAnchor {
                            message_id: segment.clone(),
                            part_id: format!("{segment}-t0"),
                            block_index: 0,
                            block_text,
                            extra: Default::default(),
                        },
                        &now_iso(),
                    ))
                });
        }
    }
    let Some(target) = target else {
        return Err(AppError::Invalid(
            "A teaching segment or threadId is required".to_string(),
        ));
    };
    // Quote-citation revalidation against this segment (TS :142-152).
    if let Some(citations) = &input.quote_citations {
        if citations.len() != input.quotes.len() {
            return Err(AppError::Invalid(
                "Quote sources do not match the passages".to_string(),
            ));
        }
        for (index, link) in citations.iter().enumerate() {
            let found = lh_core::citations::collect_citations(link);
            let citation = found.first().map(|o| &o.citation);
            let valid = found.len() == 1
                && found[0].source == *link
                && citation.is_some_and(|c| {
                    c.chat_id == chat_id
                        && c.text.trim() == input.quotes[index]
                        && record.messages().iter().any(|m| {
                            lh_messages::id(m) == Some(c.message_id.as_str())
                                && lh_messages::role(m) == "assistant"
                        })
                        && lh_core::side_chat::side_segment_id(
                            record.messages(),
                            Some(&c.message_id),
                        )
                        .as_deref()
                            == Some(target.anchor.message_id.as_str())
                });
            if !valid {
                return Err(AppError::Invalid(
                    "The quoted source is not in this teaching segment".to_string(),
                ));
            }
        }
    }
    let settings = app.inner.settings.load().unwrap_or_default();
    let prompt_switches = prompt_switches_of(&settings);
    let override_dir = app.inner.config.data_dir.join("prompts");
    let instructions =
        lh_agent::compose_side_chat_instructions(&prompt_switches, Some(&override_dir));
    let catalog = app.price_catalog();
    let model_key = format!("{}:{}", spec.provider, spec.id);
    let (context_window, max_tokens) = match catalog.model_info(&model_key) {
        Some(info) => (
            info.context_window.unwrap_or(0),
            info.max_tokens.unwrap_or(0),
        ),
        None => (0, 0),
    };
    let api = catalog
        .model_info(&model_key)
        .and_then(|i| i.api.clone())
        .unwrap_or_else(|| spec.provider.clone());

    let key = (chat_id.to_string(), target.id.clone());
    let mut runs = app.inner.side_runs.lock().unwrap();
    let active = runs.get(&key).cloned();
    // Dedupe (TS :155-157): same requestId attaches to the live run or
    // replays the finished thread; never a second question.
    if let Some(request_id) = &input.request_id {
        let dup = active
            .as_ref()
            .is_some_and(|r| r.operation_id.as_deref() == Some(request_id.as_str()))
            || target.messages.iter().any(|m| {
                &m.id == request_id || m.request_id.as_deref() == Some(request_id.as_str())
            });
        if dup {
            return Ok(make_attach(target, active.as_ref()));
        }
    }
    if active.is_some() {
        return Err(AppError::SideBusy);
    }
    // Thread + model-thread construction (TS :160-177).
    let (thread, model_thread) = if input.retry {
        let last = target.messages.last();
        if last.is_some_and(|m| m.role == "assistant" && m.error.is_some()) {
            let keep = target
                .messages
                .iter()
                .rposition(|m| m.role == "user")
                .map(|i| i + 1)
                .unwrap_or(0);
            let truncated = SideChatThread {
                messages: target.messages[..keep].to_vec(),
                ..target.clone()
            };
            (target.clone(), truncated)
        } else if lh_core::side_chat::side_thread_awaits_answer(&target) {
            (target.clone(), target.clone())
        } else {
            return Err(AppError::Invalid("Nothing to retry".to_string()));
        }
    } else {
        let mut question =
            lh_core::side_chat::new_side_question(&input.text, &input.quotes, &now_iso());
        if let Some(citations) = &input.quote_citations {
            if !citations.is_empty() {
                question.quote_citations = Some(citations.clone());
            }
        }
        if let Some(request_id) = &input.request_id {
            question.id = request_id.clone();
        }
        let mut thread = target.clone();
        thread.open = true;
        thread.messages.push(question);
        let model_thread = thread.clone();
        (thread, model_thread)
    };
    let lesson = lh_core::side_chat::side_chat_lesson_document(record.messages());
    let mut turns = lh_core::side_chat::side_chat_model_turns(&model_thread, &lesson);
    if let Some(working) = input
        .working
        .as_deref()
        .map(str::trim)
        .filter(|w| !w.is_empty())
    {
        if let Some(last) = turns.last_mut() {
            last.text.push_str(&format!(
                "\n\nLearner's current working (not submitted):\n{working}"
            ));
        }
    }
    // Hard budget BEFORE persist (TS :179-182 before :183).
    let estimated_tokens = (utf16_len(&instructions)
        + turns.iter().map(|t| utf16_len(&t.text)).sum::<usize>())
    .div_ceil(4);
    if context_window > 0
        && estimated_tokens as u64
            > (context_window - COMPACTION_RESERVE_TOKENS.min(max_tokens)).max(1)
    {
        return Err(AppError::Invalid(
            "This side conversation and lesson exceed the selected model's context window. Select a model with a larger context window.".to_string(),
        ));
    }
    let stored_thread = thread.clone();
    let stored = app
        .inner
        .chats
        .update_side_chats(chat_id, |current| {
            let mut next: Vec<SideChatThread> = current
                .into_iter()
                .map(|entry| {
                    if entry.id == stored_thread.id {
                        stored_thread.clone()
                    } else {
                        entry
                    }
                })
                .collect();
            if !next.iter().any(|e| e.id == stored_thread.id) {
                next.push(stored_thread.clone());
            }
            next
        })
        .map_err(|e| AppError::Store(e.to_string()))?;
    if stored.is_none() {
        return Err(AppError::NotFound);
    }
    let run = Arc::new(SideRun {
        run_id: new_id("run"),
        answer_id: new_id("msg"),
        model_stamp: model_key.clone(),
        operation_id: input.request_id.clone(),
        text: StdMutex::new(String::new()),
        updated_at: StdMutex::new(now_iso()),
        listeners: StdMutex::new(Vec::new()),
        cancel: CancellationToken::new(),
        done: Notify::new(),
        finished: StdMutex::new(false),
    });
    runs.insert(key.clone(), run.clone());
    drop(runs);
    app.emit(AppEvent::SideChatsChanged {
        chat_id: chat_id.to_string(),
    });
    let req = SideAnswerRequest {
        run_id: run.run_id.clone(),
        chat_id: chat_id.to_string(),
        spec: spec.clone(),
        api,
        instructions,
        turns,
        cancel: run.cancel.clone(),
    };
    let answerer = app.side_answerer_seam();
    let attach = make_attach(thread, Some(&run));
    let settle_app = app.clone();
    let settle_chat = chat_id.to_string();
    let settle_thread = key.1.clone();
    tokio::spawn(async move {
        settle_side_run(settle_app, settle_chat, settle_thread, run, req, answerer).await;
    });
    Ok(attach)
}

/// The settle task (TS side-chat.ts:196-232): land the answer, record
/// its usage, drop the run, announce, broadcast exactly one terminal.
async fn settle_side_run(
    app: App,
    chat_id: String,
    thread_id: String,
    run: Arc<SideRun>,
    req: SideAnswerRequest,
    answerer: Arc<dyn SideAnswerer>,
) {
    let run_for_cb = run.clone();
    let on_text: Arc<dyn Fn(String) + Send + Sync> = Arc::new(move |text: String| {
        {
            *run_for_cb.text.lock().unwrap() = text.clone();
            *run_for_cb.updated_at.lock().unwrap() = now_iso();
        }
        run_for_cb.broadcast(SideStreamEvent::Text { text });
    });
    let outcome = answerer.run(req, on_text).await;
    let at = now_iso();
    let mut answer = SideChatMessage {
        id: run.answer_id.clone(),
        role: "assistant".into(),
        text: outcome.text.clone(),
        quotes: None,
        at: at.clone(),
        quote_citations: None,
        model: Some(run.model_stamp.clone()),
        request_id: run.operation_id.clone(),
        stopped: None,
        pending: None,
        error: None,
        extra: Default::default(),
    };
    match outcome.outcome {
        SideAnswerOutcomeKind::Aborted => answer.stopped = Some(true),
        SideAnswerOutcomeKind::Error => {
            answer.error = Some(
                outcome
                    .error_message
                    .clone()
                    .unwrap_or_else(|| "The model call failed.".to_string()),
            )
        }
        SideAnswerOutcomeKind::Done => {}
    }
    let answer_for_store = answer.clone();
    let mut settled_thread: Option<SideChatThread> = None;
    let mut save_failed = false;
    match app.inner.chats.update_side_chats(&chat_id, |current| {
        current
            .into_iter()
            .map(|mut entry| {
                if entry.id == thread_id {
                    entry.messages.push(answer_for_store.clone());
                    settled_thread = Some(entry.clone());
                }
                entry
            })
            .collect()
    }) {
        Ok(Some(_)) => {
            if let Some(step) = outcome.usage.clone() {
                // Swallowed on failure (TS: deleted session has no
                // usage destination) — side-chat.ts:214-221.
                let _ = app.inner.chats.append_turn_usage(
                    &chat_id,
                    TurnUsage {
                        id: run.answer_id.clone(),
                        message_id: run.answer_id.clone(),
                        at: at.clone(),
                        model: run.model_stamp.clone(),
                        steps: vec![step],
                        extra: Default::default(),
                    },
                );
            }
        }
        Ok(None) => {}
        Err(e) => {
            tracing::error!("[chat {chat_id}] side answer failed to save: {e}");
            save_failed = true;
        }
    }
    {
        let mut runs = app.inner.side_runs.lock().unwrap();
        let key = (chat_id.clone(), thread_id.clone());
        if runs.get(&key).is_some_and(|r| Arc::ptr_eq(r, &run)) {
            runs.remove(&key);
        }
    }
    app.emit(AppEvent::SideChatsChanged {
        chat_id: chat_id.clone(),
    });
    app.emit(AppEvent::Updated {
        chat_id: chat_id.clone(),
    });
    // parity: side-chat.ts:228 — the settle finally emits
    // `record-changed` after the side-chats announce, before the
    // terminal `done` broadcast. Fires on every settle path.
    app.emit(AppEvent::RecordChanged {
        chat_id: chat_id.clone(),
    });
    if save_failed {
        run.broadcast(SideStreamEvent::Error {
            error: "The side answer could not be saved.".to_string(),
        });
    } else if let Some(thread) = settled_thread {
        run.broadcast(SideStreamEvent::Done { thread });
    } else {
        run.broadcast(SideStreamEvent::Error {
            error: "The session is gone.".to_string(),
        });
    }
    run.listeners.lock().unwrap().clear();
    run.finish();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn local_failure(id: &str) -> Value {
        json!({
            "id": id, "role": "assistant",
            "provider": "claude-code", "api": "claude-code-cli", "model": "opus",
            "content": [{"type": "text", "text": ""}],
            "stopReason": "error", "errorMessage": SIDE_CONTEXT_BUDGET_ERROR,
            "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0,
                      "totalTokens": 0, "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
            "timestamp": 1
        })
    }

    // parity: learnharness/src/server/side-chat.ts:213 —
    // spec/spikes/subscription-cycle.md §3.5 (S2c): a DD-2-unadmitted
    // assistant message_end is captured by id so its usage never
    // reaches the turn-usage append; admitted/absent (BYOK) capture
    // nothing.
    #[test]
    fn side_handler_captures_unadmitted_ids() {
        let unadmitted_ids = Arc::new(StdMutex::new(HashSet::new()));
        let handler = SideAnswerHandler {
            on_text: Arc::new(|_| {}),
            last_text: Arc::new(StdMutex::new(String::new())),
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

    fn report(id: &str) -> Value {
        json!({
            "id": id, "role": "assistant",
            "provider": "claude-code", "api": "claude-code-cli", "model": "opus",
            "content": [{"type": "text", "text": "Explanation"}],
            "stopReason": "stop", "cliContextWindow": 1_000_000, "timestamp": 1
        })
    }

    fn compaction(id: &str) -> Value {
        json!({
            "id": id, "role": "custom", "customType": "compaction",
            "content": "Summary", "display": false, "timestamp": 2,
            "details": {"firstKeptMessageId": "x", "tokensBefore": 1, "at": "2026-01-01T00:00:00Z"}
        })
    }

    // parity: learnharness/tests/side-context-budget.test.ts — the CLI
    // window table (matching report wins, catalog placeholder never
    // read for Claude Code, retry-only local-failure filtering).
    #[test]
    fn side_context_window_cli_law() {
        let window = |msgs: &[Value], retry: bool| {
            side_context_window(msgs, "claude-code", "opus", None, retry)
        };
        assert_eq!(window(&[report("r")], true), Some(1_000_000));
        assert_eq!(
            side_context_window(&[], "claude-code", "opus", Some(1_000_000), false),
            None
        );
        assert_eq!(
            side_context_window(&[report("r")], "openai", "opus", Some(128_000), false),
            Some(128_000)
        );
        let locals = vec![report("r"), local_failure("l1"), local_failure("l2")];
        assert_eq!(window(&locals, true), Some(1_000_000));
        assert_eq!(window(&locals, false), None);
        // Another identity / pre-compaction reports never borrow.
        assert_eq!(
            side_context_window(&[report("r")], "claude-code", "sonnet", None, true),
            None
        );
        assert_eq!(
            window(&[report("r"), compaction("m"), local_failure("l")], true),
            None
        );
        assert_eq!(
            window(
                &[
                    report("r"),
                    compaction("m"),
                    report("r2"),
                    local_failure("l")
                ],
                true
            ),
            Some(1_000_000)
        );
        // A fresh response without metadata stops the scan.
        let mut fresh = report("fresh");
        fresh.as_object_mut().unwrap().remove("cliContextWindow");
        assert_eq!(
            window(&[report("r"), fresh, local_failure("l")], true),
            None
        );
    }

    // parity: side-context-budget.test.ts — near-miss local failures
    // never classify (each patch breaks exactly one shape condition).
    #[test]
    fn local_budget_failure_shape_is_exact() {
        let base = local_failure("l");
        assert!(is_local_side_budget_failure(&base, "opus"));
        let patches: Vec<Value> = vec![
            json!({"errorMessage": "Transport failed"}),
            json!({"stopReason": "stop"}),
            json!({"stopReason": "aborted"}),
            json!({"provider": "another-provider"}),
            json!({"model": "sonnet"}),
            json!({"api": "anthropic-messages"}),
            json!({"content": [{"type": "text", "text": "Partial"}]}),
            json!({"content": [{"type": "thinking", "thinking": ""}]}),
            json!({"responseId": "provider-response"}),
            json!({"cliContextWindow": 0}),
        ];
        for patch in patches {
            let mut m = base.clone();
            m.as_object_mut()
                .unwrap()
                .extend(patch.as_object().unwrap().clone());
            assert!(
                !is_local_side_budget_failure(&m, "opus"),
                "patch {patch} must not classify"
            );
        }
        for key in ["input", "output", "cacheRead", "cacheWrite", "totalTokens"] {
            let mut m = base.clone();
            m["usage"][key] = json!(1);
            assert!(!is_local_side_budget_failure(&m, "opus"), "nonzero {key}");
        }
        let mut m = base.clone();
        m["usage"]["cost"]["total"] = json!(1);
        assert!(!is_local_side_budget_failure(&m, "opus"));
        let mut m = base.clone();
        m.as_object_mut().unwrap().remove("usage");
        assert!(!is_local_side_budget_failure(&m, "opus"));
    }

    // parity: learnharness/tests/side-chat-delivery.test.ts:246-258 —
    // a local budget Retry crosses only its own preflight compaction.
    #[test]
    fn side_budget_retry_drops_crosses_only_own_compaction() {
        let user = json!({"id": "u1", "role": "user", "content": "Saved input", "timestamp": 1});
        let failure = {
            let mut f = local_failure("budget_failure");
            // The delivery-test failure is a faux-stamped shape; the
            // drop law keys on role + errorMessage only.
            f["provider"] = json!("faux");
            f["api"] = json!("faux");
            f["model"] = json!("faux-1");
            f
        };
        let before = vec![user.clone(), failure.clone()];
        let marker = compaction("m1");
        let after = vec![user.clone(), failure.clone(), marker.clone()];
        assert!(retry_drops(&after).is_err_and(|e| e.contains("after compaction")));
        assert!(side_budget_retry_drops(&before, &after)
            .is_some_and(|s| s.len() == 1 && s.contains("budget_failure")));
        assert_eq!(side_budget_retry_drops(&after, &after), None);
        let intervening =
            json!({"id": "u2", "role": "user", "content": "An intervening input", "timestamp": 3});
        assert_eq!(
            side_budget_retry_drops(&before, &[after.clone(), vec![intervening]].concat()),
            None
        );
        let ordinary_failure = {
            let mut f = failure.clone();
            f["errorMessage"] = json!("Unrelated provider error");
            f["id"] = json!("ordinary_failure");
            f
        };
        let ordinary = vec![user.clone(), ordinary_failure.clone()];
        assert_eq!(
            side_budget_retry_drops(
                &ordinary,
                &[ordinary.clone(), vec![marker.clone()]].concat()
            ),
            None
        );
        let later = vec![user, failure.clone(), {
            let mut f = failure.clone();
            f["id"] = json!("later_error");
            f["errorMessage"] = json!("Unrelated provider error");
            f
        }];
        assert_eq!(
            side_budget_retry_drops(&later, &[later.clone(), vec![marker]].concat()),
            None
        );
    }
}
