//! THE COMPACTION SERVICE (owner round 14, 2026-10-05): the trigger
//! plumbing around `lh_core::compaction`'s pure cuts and markers.
//! TS: `src/server/compaction.ts` (registry, `compact`,
//! `ensureCompacted`, `kickCompaction`, `projectedContextTokens`).
//! Spec 03 §6.1 (service parts); §1.3 (gate position), §1.6 (kick
//! position).
//!
//! TOPOLOGY (why this is simple): question and problem poses TERMINATE
//! their runs, so the "user is thinking" pause is always a BETWEEN-RUNS
//! window. Compaction therefore never touches a live run:
//! - SETTLE KICK — after a turn settles and releases, if the projected
//!   context is over threshold the summary starts NOW in the
//!   background ([`App::kick_compaction`], wired in `turn::spawn_turn`
//!   after `release()` and before the `TurnSettled` emit).
//! - TURN-START GATE — every turn admission awaits any in-flight
//!   compaction for its chat BEFORE claim/write-ahead; if the record
//!   is STILL over threshold, compaction runs synchronously inside the
//!   request ([`App::ensure_compacted`], wired in `turn.rs`).
//! - Overflow recovery needs no special path: the next gate compacts.
//!
//! B3: the production summarizer is [`PiSummarizer`] over `PiClient`
//! (TS `subagentSummarizer`, compaction.ts:65-96), wired into the App
//! slot at `App::start`; tests may still inject scripted summarizers.
//! Hand-built deps with `summarize: None` no-op safely (a logged skip
//! with no events, no marker, no spend) — the genuine no-summarizer
//! shape, as in B2.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use lh_core::chat::{CallUsage, ChatKind, ChatRecord, TurnUsage};
use lh_core::compaction::{
    active_compaction_of, build_compaction_prompt, compaction_cut_index,
    effective_threshold_tokens, estimate_context_tokens, estimate_tokens, kept_index_for,
    new_compaction_marker, plan_tree_to_text, serialize_for_summary, utf16_len, CompactionDetails,
    ModelIdentity, KEEP_RECENT_TOKENS,
};
use lh_core::ids::{new_id, now_iso, now_ms, uuid_v4};
use lh_pi_client::{PiClient, RunHandler};
use lh_pi_protocol::{
    AgentRunParams, AgentRunResult, FauxScript, Hooks, ModelSpec, ToolExecuteParams, ToolResult,
};
use serde_json::{json, Value};

use crate::app::{App, AppEvent};

/// Session kind for summarizer wording (TS `CompactionDeps.kind`,
/// compaction.ts:109). The Rust `build_compaction_prompt` template
/// never reads it (lh-core parity note), but the deps carry it exactly
/// as TS resolves it (chat-handler.ts:409,957).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactionKind {
    Teach,
    Practice,
    Probe,
}

impl CompactionKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            CompactionKind::Teach => "teach",
            CompactionKind::Practice => "practice",
            CompactionKind::Probe => "probe",
        }
    }
}

/// The one-shot summary call: zero tools, one turn, text out. The
/// engine is the chat's own conversation engine (owner ruling).
/// Injectable for tests; production is [`PiSummarizer`] over
/// `PiClient`.
/// TS: `Summarizer` (compaction.ts:62) — `(prompt, engine) =>
/// Promise<{summary, usage}>`; the Rust error channel is a plain
/// message string (TS throws `Error`).
#[async_trait]
pub trait Summarize: Send + Sync {
    async fn summarize(
        &self,
        prompt: &str,
        engine: &ModelSpec,
    ) -> Result<(String, CallUsage), String>;
}

/// The summarizer's system prompt — server-owned operational framing,
/// not model-facing doctrine (the compaction prompt carries the shape).
/// Verbatim: learnharness/src/server/compaction.ts:56-57.
const SUMMARIZER_SYSTEM_PROMPT: &str = "You are the session-compaction summarizer for a tutoring agent. You receive the transcript span to summarize and write exactly the summary the instructions demand — nothing else, no preamble, no meta-commentary.";

/// The production compaction summarizer over [`PiClient`]: one
/// tool-less Pi run on the chat's own conversation engine (owner
/// ruling), zero tools, one user turn carrying the compaction prompt,
/// text out. TS: `subagentSummarizer` (compaction.ts:65-96) over
/// `runSubagent` (pi-run.ts:75-188) with `systemPrompt` above and
/// `bypassWorkerRequestAdmission: true` (the Rust plain run has no
/// worker-admission seam to bypass).
///
/// NO TIMEOUT (parity, owner-delegated): TS passes no abort signal or
/// deadline for this call (compaction.ts:65-88), so a hung provider
/// blocks the turn-start gate exactly as in TS. Do not add a timeout
/// here without recording a deviation.
///
/// Subscription usage (S2c): TS pi-run admits usage through
/// `usageWasAdmitted` (pi-run.ts:136; the summarizer engine carries
/// no cycle lifecycle, chat-handler.ts:357,948). The sidecar cycle
/// stamps the DD-2 annotation on `message_end` notifications for
/// subscription runs; `SummarizerHandler` captures unadmitted ids and
/// `extract_summary` never takes usage from them. Identical for
/// BYOK engines (absent annotation admits).
pub struct PiSummarizer {
    pub pi: PiClient,
    /// The App's faux script queue in test configs (`None` in
    /// production, and for summarizers constructed around a bare
    /// `PiClient`): an actual summarizing run SPENDS one script —
    /// see `model_for_run`.
    faux_scripts: Option<Arc<Mutex<VecDeque<FauxScript>>>>,
}

impl PiSummarizer {
    /// A production summarizer around a bare client (no faux queue):
    /// the engine's own faux script, if any, runs as given.
    pub fn new(pi: PiClient) -> Self {
        Self {
            pi,
            faux_scripts: None,
        }
    }

    /// The App-start wiring: production summarizer + the config's
    /// faux queue handle (so a gate/kick summary consumes its script
    /// from the shared queue, exactly like a turn spends via
    /// `turn::next_model`).
    pub(crate) fn with_faux_scripts(
        pi: PiClient,
        faux_scripts: Option<Arc<Mutex<VecDeque<FauxScript>>>>,
    ) -> Self {
        Self { pi, faux_scripts }
    }

    /// The engine for this run. The deps builder PEEKS the faux queue
    /// (`turn::resolve_model` — building deps must never spend), so
    /// `engine.faux` is the front script cloned; the actual run pops
    /// the queue front and runs that script instead, so the following
    /// turn does not replay the summary script. Sequential by
    /// construction (the registry serializes compactions per chat;
    /// a turn never interleaves — the gate law).
    fn model_for_run(&self, engine: &ModelSpec) -> ModelSpec {
        let mut model = engine.clone();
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

/// Callbacks for the summarizer's tool-less run. There are no tools,
/// so `execute_tool` is unreachable by construction (the sidecar maps
/// `tools: []` to Pi's empty tool list, main.mjs:99-122); it still
/// answers honestly if that ever changes. `finish_turn` keeps the
/// trait default and the sidecar is told `finish_turn: false`, so no
/// host round-trip happens per turn.
///
/// `on_event` records DD-2 admission per assistant message id: TS
/// pi-run overwrites its usage capture on each admitted non-aborted
/// `message_end` (pi-run.ts:127-140, compaction.ts:85-87) and breaks
/// without a step on unadmitted usage (:136). This run is single-turn
/// and tool-less, so usage is read back from the final transcript
/// (last non-aborted assistant) — the annotation never rides the
/// transcript, so the handler's captured unadmitted ids gate that
/// read (S2c).
struct SummarizerHandler {
    unadmitted_ids: Arc<Mutex<HashSet<String>>>,
}

#[async_trait]
impl RunHandler for SummarizerHandler {
    async fn execute_tool(&self, _params: ToolExecuteParams) -> ToolResult {
        ToolResult::error("the compaction summarizer runs with no tools", json!({}))
    }

    async fn convert_to_llm(&self, messages: Vec<Value>) -> Vec<Value> {
        // The sidecar always wires convertToLlm to the host
        // (main.mjs:136-139); delegation is the turn law.
        lh_agent::to_llm_messages(&messages)
    }

    fn on_event(&self, event: Value) {
        if event.get("type").and_then(Value::as_str) != Some("message_end") {
            return;
        }
        if let Some(message) = event.get("message") {
            if message.get("usage").is_some()
                && !crate::turn::message_usage_admitted(message)
            {
                if let Some(id) = message.get("id").and_then(Value::as_str) {
                    self.unadmitted_ids.lock().unwrap().insert(id.to_string());
                }
            }
        }
    }
}

/// Extract `(summary, usage)` from a finished summarizer run, in TS
/// order (compaction.ts:89-95 over pi-run.ts:165-187):
/// 1. any assistant `stopReason == "length"` → the exact
///    incomplete-summary error (compaction.ts:92-93) — a
///    provider-declared incomplete response is never a checkpoint,
///    even with nonempty text;
/// 2. a non-empty run `errorMessage` → that error (the sidecar's
///    `agent.state.errorMessage`, main.mjs:162; pi-run.ts:171 throw);
/// 3. any assistant `stopReason == "error"` → its `errorMessage`, or
///    the pi-run generic `"Subagent provider error"` (pi-run.ts:140);
/// 4. any assistant `stopReason == "aborted"` → `"aborted"` (the
///    pi-run AbortError throw, pi-run.ts:165-170 — unreachable while
///    no abort signal exists, kept for parity).
/// Usage is the last non-aborted assistant's, field-mapped with
/// `cacheWrite1h ?? 0` / `reasoning ?? 0` as explicit zeros
/// (compaction.ts:284-285), zero-init `CallUsage` when no assistant
/// reported usage (the TS zero usage, compaction.ts:66-73). Text is
/// the last assistant's text blocks joined `""` (pi-run.ts:181-186),
/// via `lh_core::messages::text_of`. Empty text is the caller's law
/// (an empty summary writes no marker, compaction.ts:252-253).
/// DD-2 gate (S2c): assistants whose
/// `message_end` was stamped unadmitted never supply usage — TS
/// pi-run's overwrite chain only ever lands on admitted completions
/// (pi-run.ts:136-140, compaction.ts:85-87). Absent annotation (BYOK)
/// admits, so the ungated wrapper above is the BYOK shape.
fn extract_summary(
    result: &AgentRunResult,
    unadmitted_ids: &HashSet<String>,
) -> Result<(String, CallUsage), String> {
    let assistants: Vec<&Value> = result
        .messages
        .iter()
        .filter(|m| m.role() == "assistant")
        .collect();
    fn stop_reason(m: &Value) -> Option<&str> {
        m.get("stopReason").and_then(Value::as_str)
    }

    if assistants.iter().any(|m| stop_reason(m) == Some("length")) {
        return Err("Compaction summary hit the output limit and is incomplete".into());
    }
    if let Some(err) = result.error_message.as_deref().filter(|e| !e.is_empty()) {
        return Err(err.to_string());
    }
    if let Some(m) = assistants.iter().find(|m| stop_reason(m) == Some("error")) {
        let err = m
            .get("errorMessage")
            .and_then(Value::as_str)
            .filter(|e| !e.is_empty())
            .unwrap_or("Subagent provider error");
        return Err(err.to_string());
    }
    if assistants.iter().any(|m| stop_reason(m) == Some("aborted")) {
        return Err("aborted".into());
    }

    let usage = assistants
        .iter()
        .rev()
        .find(|m| {
            stop_reason(m) != Some("aborted")
                && !unadmitted_ids.contains(m.get("id").and_then(Value::as_str).unwrap_or_default())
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
        })
        .unwrap_or_default();

    let text = assistants
        .last()
        .map(|m| lh_core::messages::text_of(m))
        .unwrap_or_default();
    Ok((text, usage))
}

#[async_trait]
impl Summarize for PiSummarizer {
    async fn summarize(
        &self,
        prompt: &str,
        engine: &ModelSpec,
    ) -> Result<(String, CallUsage), String> {
        // Fresh run + session ids per call (TS `runSubagent` mints a
        // fresh session per invocation, pi-run.ts:81); the run id is
        // never the chat id.
        let params = AgentRunParams {
            run_id: new_id("run"),
            model: self.model_for_run(engine),
            system_prompt: SUMMARIZER_SYSTEM_PROMPT.to_string(),
            tools: vec![],
            messages: vec![],
            prompt: Some(vec![lh_core::messages::user_text(
                new_id("msg"),
                prompt,
                now_ms(),
            )]),
            hooks: Hooks {
                finish_turn: false,
                prepare_arguments: false,
                context_updates: false,
                validate_context: false,
            },
            tool_execution: None,
            session_id: Some(new_id("run")),
            // Compaction bypasses worker admission (TS
            // `bypassWorkerRequestAdmission: true`, pi-run.ts:85;
            // D2a protocol field).
            worker_concurrency: None,
            bypass_worker_admission: true,
            background: false,
        };
        // NO timeout: see the type doc (TS parity).
        let unadmitted_ids = Arc::new(Mutex::new(HashSet::new()));
        let handler = Arc::new(SummarizerHandler {
            unadmitted_ids: unadmitted_ids.clone(),
        });
        let result = self
            .pi
            .run_agent(params, handler)
            .await
            .map_err(|e| e.to_string())?;
        let unadmitted = unadmitted_ids.lock().unwrap().clone();
        extract_summary(&result, &unadmitted)
    }
}

/// Role/customType accessors so the scans read like TS call sites.
trait MessagesExt {
    fn role(&self) -> &str;
    fn custom_type(&self) -> Option<&str>;
}

impl MessagesExt for Value {
    fn role(&self) -> &str {
        self.get("role").and_then(Value::as_str).unwrap_or("")
    }
    fn custom_type(&self) -> Option<&str> {
        self.get("customType").and_then(Value::as_str)
    }
}

/// Everything the service needs from its host. TS: `CompactionDeps`
/// (compaction.ts:100-125), adapted to the Rust deps builder:
/// `canStart` is a snapshot bool (the builder reads liveness fresh;
/// the registry's structural join never consults it), and
/// `projectMessages` is the precomputed prospective list (saved
/// history + about-to-append input, side chats not ported yet) —
/// trigger arithmetic only; the cut and summary always use saved
/// history (compaction.ts:120-122 law).
#[derive(Clone)]
pub struct CompactionDeps {
    /// Eligibility only for NEW runs; structural waits still apply.
    pub can_start: bool,
    /// The chat's conversation engine — also the summarizer's.
    pub engine: ModelSpec,
    /// `provider:id` of the engine (usage + marker provenance).
    pub model_id: String,
    /// The session kind (summarizer wording: tutor vs practice).
    pub kind: CompactionKind,
    /// The effective trigger threshold, RESOLVED by the caller:
    /// `min(settings threshold, contextWindow − reserve)`.
    pub threshold_tokens: u64,
    /// Opt-in reasoning accounting; false uses the original heuristic.
    pub include_reasoning: bool,
    /// Catalog identity for the reasoning-aware estimate (TS passes
    /// `engine.model` when `includeReasoning`, else `undefined`).
    /// Supplied only when `include_reasoning` is set; `compact`
    /// re-gates on the flag exactly as TS does.
    pub model_identity: Option<ModelIdentity>,
    /// The composed system prompt's token estimate (chars/4) — the
    /// projection the provider actually receives starts with it.
    pub system_prompt_tokens: u64,
    /// Trigger against a prospective request without recording or
    /// summarizing its new cargo.
    pub project_messages: Option<Vec<Value>>,
    /// The summarizer: production [`PiSummarizer`] from the App slot
    /// (builder-attached), or an injected override (tests). `None`
    /// (hand-built deps with the switch off) — `compact` then no-ops
    /// safely (logged, no events).
    pub summarize: Option<Arc<dyn Summarize>>,
}

impl std::fmt::Debug for CompactionDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompactionDeps")
            .field("can_start", &self.can_start)
            .field("engine", &self.engine)
            .field("model_id", &self.model_id)
            .field("kind", &self.kind)
            .field("threshold_tokens", &self.threshold_tokens)
            .field("include_reasoning", &self.include_reasoning)
            .field("model_identity", &self.model_identity)
            .field("system_prompt_tokens", &self.system_prompt_tokens)
            .field(
                "project_messages",
                &self.project_messages.as_ref().map(Vec::len),
            )
            .field("summarize", &self.summarize.is_some())
            .finish()
    }
}

impl CompactionDeps {
    /// The estimate identity TS would pass: `engine.model` only when
    /// reasoning accounting is opted in (compaction.ts:195,325,355).
    fn estimate_identity(&self) -> Option<&ModelIdentity> {
        if self.include_reasoning {
            self.model_identity.as_ref()
        } else {
            None
        }
    }
}

/// The projected context estimate: what the next LLM call would
/// carry. THE TRIGGER LAW (compaction.ts:173-177): anchor on the last
/// assistant message's provider-reported usage — it already counted
/// the system prompt — and chars/4-estimate ONLY messages appended
/// after it; unanchored, run the plain heuristic over the CUT-HONORED
/// projection (`lh_agent::to_llm_messages`, never the dropped span)
/// plus the additive `system_prompt_tokens` term.
pub fn projected_context_tokens(
    messages: &[Value],
    system_prompt_tokens: u64,
    model: Option<&ModelIdentity>,
) -> f64 {
    let est = estimate_context_tokens(messages, model);
    if est.last_usage_index.is_some() {
        return est.tokens;
    }
    estimate_tokens(&lh_agent::to_llm_messages(messages), model) as f64
        + system_prompt_tokens as f64
}

/// Resolve the effective trigger. TS: `effectiveThresholdTokens`
/// (compaction.ts:154-158) — a re-export of the `lh_core` law so
/// callers read the service's own vocabulary.
pub fn effective_threshold(setting: Option<u64>, window: Option<u64>) -> u64 {
    effective_threshold_tokens(setting, window)
}

// ─── the registry (App Inner map; TS `__lhCompaction`, compaction.ts:129-135) ─

/// One in-flight compaction run's completion signal. Waiters clone the
/// `Arc<Entry>` out of the registry map and await it OUTSIDE any lock;
/// the starter signals `finish()` when its run ends.
pub struct CompactionEntry {
    done: tokio::sync::Notify,
    finished: Mutex<bool>,
}

impl CompactionEntry {
    fn new() -> Self {
        Self {
            done: tokio::sync::Notify::new(),
            finished: Mutex::new(false),
        }
    }

    /// Await completion. The `notified()` future is enabled (registered)
    /// BEFORE the flag check, so a finish racing the check cannot be
    /// missed.
    async fn wait(&self) {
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

fn in_flight_entry(app: &App, chat_id: &str) -> Option<Arc<CompactionEntry>> {
    app.inner.compactions.lock().unwrap().get(chat_id).cloned()
}

/// Start a run: insert the registry entry (no await between the
/// caller's recheck and this insert — TS's identity-cleanup law,
/// compaction.ts:332-338) and spawn the run to completion. The
/// spawned task signals the entry and removes it from the map only if
/// it is still the registered entry (identity cleanup).
fn start_run(app: App, deps: CompactionDeps, chat_id: &str) -> Arc<CompactionEntry> {
    let entry = Arc::new(CompactionEntry::new());
    app.inner
        .compactions
        .lock()
        .unwrap()
        .insert(chat_id.to_string(), entry.clone());
    let (run_app, run_entry) = (app.clone(), entry.clone());
    let run_chat_id = chat_id.to_string();
    tokio::spawn(async move {
        compact(&run_app, deps, &run_chat_id).await;
        run_entry.finish();
        let mut map = run_app.inner.compactions.lock().unwrap();
        if map
            .get(&run_chat_id)
            .is_some_and(|e| Arc::ptr_eq(e, &run_entry))
        {
            map.remove(&run_chat_id);
        }
    });
    entry
}

impl App {
    /// Is a compaction running for this chat? (TS `compactionInFlight`,
    /// compaction.ts:139-141.)
    pub fn compaction_in_flight(&self, chat_id: &str) -> bool {
        self.inner.compactions.lock().unwrap().contains_key(chat_id)
    }

    /// Await any in-flight compaction for the chat — the structural
    /// gate every model interaction for the chat passes through.
    /// (TS `awaitCompaction`, compaction.ts:145-148.)
    pub async fn await_compaction(&self, chat_id: &str) {
        if let Some(entry) = in_flight_entry(self, chat_id) {
            entry.wait().await;
        }
    }

    /// The gate + trigger in one: await any in-flight compaction, then
    /// — if the record is STILL over threshold — run one
    /// synchronously (the caller's admission waits). Idempotent under
    /// concurrency through the registry. TS `ensureCompacted`
    /// (compaction.ts:308-339), laws mirrored literally:
    /// 1. the enable skip fires FIRST (TS `NODE_ENV === "test" &&
    ///    !deps.summarize` shape: here `!config.enable_compaction`
    ///    with no injected summarizer) — injected summarizers bypass
    ///    it so the service stays testable with the switch off;
    /// 2. structural await, then a SECOND in-flight recheck BEFORE
    ///    any eligibility/threshold early exit — a competing preflight
    ///    that started a summary after our first check must be joined,
    ///    never bypassed (can_start governs new runs only);
    /// 3. `can_start` refusal, record load, threshold pre-check (no
    ///    spend before this point — decisive for faux-script queues);
    /// 4. a THIRD in-flight recheck (TS `admitted`, compaction.ts:327)
    ///    before inserting our entry.
    pub async fn ensure_compacted(&self, deps: CompactionDeps, chat_id: &str) {
        if !self.config().enable_compaction && deps.summarize.is_none() {
            return;
        }
        self.await_compaction(chat_id).await;
        if let Some(entry) = in_flight_entry(self, chat_id) {
            entry.wait().await;
            return;
        }
        if !deps.can_start {
            return;
        }
        let Some(record) = self.load_chat(chat_id).ok() else {
            return;
        };
        let projected: &[Value] = deps
            .project_messages
            .as_deref()
            .unwrap_or_else(|| record.messages());
        if projected_context_tokens(
            projected,
            deps.system_prompt_tokens,
            deps.estimate_identity(),
        ) <= deps.threshold_tokens as f64
        {
            return;
        }
        if let Some(entry) = in_flight_entry(self, chat_id) {
            entry.wait().await;
            return;
        }
        let entry = start_run(self.clone(), deps, chat_id);
        entry.wait().await;
    }

    /// The settle kick (fire-and-forget): the turn settled, the learner
    /// is about to read/answer — if the projection is over threshold,
    /// the summary starts NOW and finishes inside the pause. Wired at
    /// `turn::spawn_turn`'s tail (after `release()`, before
    /// `TurnSettled`). Engineless or under-threshold builds are silent
    /// no-ops; the deps builder is invoked at most once per kick and
    /// never when a run is already in flight. TS `kickCompaction`
    /// (compaction.ts:349-361); the production callsite builds deps
    /// fresh (record + settings re-read) via
    /// [`build_compaction_deps`].
    pub fn kick_compaction<F>(&self, chat_id: &str, build_deps: F)
    where
        F: FnOnce(&App, &str) -> Option<CompactionDeps>,
    {
        if self.compaction_in_flight(chat_id) {
            return;
        }
        let Some(deps) = build_deps(self, chat_id) else {
            return;
        };
        // TS callsite skip (`NODE_ENV !== "test"`, chat-handler.ts:942)
        // folded in here with the injected-summarizer bypass.
        if !self.config().enable_compaction && deps.summarize.is_none() {
            return;
        }
        if !deps.can_start {
            return;
        }
        let Some(record) = self.load_chat(chat_id).ok() else {
            return;
        };
        if projected_context_tokens(
            record.messages(),
            deps.system_prompt_tokens,
            deps.estimate_identity(),
        ) <= deps.threshold_tokens as f64
        {
            return;
        }
        let _ = start_run(self.clone(), deps, chat_id);
    }
}

// ─── deps builder (chat-handler.ts:381-385 gate / 943-965 kick) ─────────────

/// `hasProbeDone` (native-messages.ts:922-924 via `probeDoneResultIds`
/// :900-918): a clean `probe_done` call (from a non-error/non-aborted
/// assistant) with a matching successful result — not `isError`,
/// `details.ok !== false`.
fn has_probe_done(messages: &[Value]) -> bool {
    let mut calls = std::collections::HashSet::new();
    for m in messages {
        if m.role() == "assistant" {
            let stop = m.get("stopReason").and_then(Value::as_str);
            if stop == Some("error") || stop == Some("aborted") {
                continue;
            }
            for block in m.content_of_tool_calls() {
                if block.name == "probe_done" {
                    calls.insert(block.id);
                }
            }
        } else if m.role() == "toolResult"
            && m.get("toolName").and_then(Value::as_str) == Some("probe_done")
            && m.get("isError") != Some(&Value::Bool(true))
            && m.pointer("/details/ok") != Some(&Value::Bool(false))
            && m.get("toolCallId")
                .and_then(Value::as_str)
                .is_some_and(|id| calls.contains(id))
        {
            return true;
        }
    }
    false
}

/// The compaction `kind` resolution (chat-handler.ts:409,957):
/// practice record → Practice; else a concluded probe → Teach; else
/// Probe.
pub(crate) fn compaction_kind(record: &ChatRecord) -> CompactionKind {
    if record.kind() == ChatKind::Practice {
        CompactionKind::Practice
    } else if has_probe_done(record.messages()) {
        CompactionKind::Teach
    } else {
        CompactionKind::Probe
    }
}

/// The unanchored-projection system-prompt term, mirroring TS exactly:
/// `ceil(composeInstructions(kind === "practice" ? "practice" :
/// "teacher").length / 4)` (chat-handler.ts:384,963). `composeInstructions`
/// there is called WITHOUT switches (teacher-agent.ts:95-102 — absent
/// switches compose pure source), for the RECORD kind only — never the
/// per-turn prober/practice/teacher composition with overrides or the
/// Claude-family delivery rule. So: the switchless pure-source prompt
/// for Teacher (any teach record, probe phase included) or Practice,
/// measured in UTF-16 units (JS `.length`).
fn system_prompt_tokens(record: &ChatRecord) -> u64 {
    let kind = if record.kind() == ChatKind::Practice {
        lh_agent::AgentKind::Practice
    } else {
        lh_agent::AgentKind::Teacher
    };
    let prompt = lh_agent::system_prompt(kind);
    utf16_len(&prompt).div_ceil(4) as u64
}

/// The compaction `canStart` predicate, exactly: no turn owns the
/// chat AND the provider's background use is allowed.
///
/// parity: learnharness/src/server/chat-handler.ts:407,946,955 —
/// `canStart: () => !isTurnRunning(chatId) &&
/// connectionBackgroundAllowed(provider)`; the consent half is
/// subscription-connections.ts:11-15 (chatgpt/native ⇒ connected &&
/// `allowBackgroundUse`, every other provider ⇒ `true`).
/// spec/spikes/subscription-cycle.md §2.1, §3.2 (D14 consent half).
///
/// Production reads the DISABLED registry (S1 flip OFF): subscription
/// providers refuse (today's narrowing preserved), BYOK unchanged.
/// The registry parameter is the seam the S3 flip fills with live
/// bridge state; tests inject fake connection state through it.
fn can_start_compaction(
    is_turn_running: bool,
    provider: &str,
    registry: &lh_core::subscription::SubscriptionConnectionRegistry,
) -> bool {
    !is_turn_running && crate::jobs::connection_background_allowed_in(provider, registry)
}

/// Build production deps from fresh record + settings (gate and kick
/// share this; TS builds them at chat-handler.ts:381-412 and :943-964).
/// Returns `None` (silent no-op) when the chat is gone or no model is
/// configured — the gate's earlier peek-resolve has already refused
/// the admission in that case, and the kick's engineless build is a
/// TS silent no-op. Model resolution PEEKS (faux queue front is cloned,
/// never popped — `turn::resolve_model`), so building deps can never
/// consume a faux script; only an actual summarizing run spends.
pub(crate) fn build_compaction_deps(
    app: &App,
    chat_id: &str,
    project_messages: Option<Vec<Value>>,
) -> Option<CompactionDeps> {
    let record = app.load_chat(chat_id).ok()?;
    let engine = crate::turn::resolve_model(app, Some(&record)).ok()?;
    let settings = app.inner.settings.load().unwrap_or_default();
    let model_id = format!("{}:{}", engine.provider, engine.id);
    let catalog = app.price_catalog();
    let window = catalog.context_window(&model_id);
    let include_reasoning = settings.compaction_include_reasoning();
    let model_identity = if include_reasoning {
        catalog.model_info(&model_id).map(|info| ModelIdentity {
            api: info.api.clone().unwrap_or_default(),
            provider: info.provider.clone(),
            id: info.id.clone(),
        })
    } else {
        None
    };
    // Production wiring (B3): the App slot carries the Pi-backed
    // summarizer from `App::start`; `set_compaction_summarizer`
    // replaces it with an injected override. The builder attaches
    // the production summarizer only while compaction is enabled —
    // attached unconditionally it would count as "injected" and
    // defeat the enable gate in `ensure_compacted`/`kick_compaction`
    // (an explicit override still bypasses the switch, B2 law).
    let summarize = if app.config().enable_compaction || app.compaction_summarizer_injected() {
        app.compaction_summarizer()
    } else {
        None
    };
    Some(CompactionDeps {
        // parity: learnharness/src/server/chat-handler.ts:407,955 —
        // `!isTurnRunning(chatId) && connectionBackgroundAllowed(
        // provider)`. The registry is disabled until the S3 flip, so
        // subscription providers still refuse here while BYOK reads
        // exactly as before (brief §3.2; discharges the consent half
        // of D14 on S1+S3 — see report, spec untouched).
        can_start: can_start_compaction(
            app.is_running(chat_id),
            &engine.provider,
            &lh_core::subscription::SubscriptionConnectionRegistry::disabled(),
        ),
        engine,
        model_id,
        kind: compaction_kind(&record),
        threshold_tokens: effective_threshold_tokens(Some(settings.compaction_threshold()), window),
        include_reasoning,
        model_identity,
        system_prompt_tokens: system_prompt_tokens(&record),
        project_messages,
        summarize,
    })
}

// ─── the compaction run ─────────────────────────────────────────────────────

/// Run one compaction for the chat (the registry entry is HELD by the
/// caller — `ensure_compacted`/`kick_compaction`). Reads the record
/// fresh, cuts, summarizes, inserts the marker after the summarized
/// messages, records usage, notifies. Never throws upward past the
/// registry cleanup (all failures are logged here). TS `compact`
/// (compaction.ts:185-300), laws mirrored literally.
async fn compact(app: &App, deps: CompactionDeps, chat_id: &str) {
    // The actual start seam: no await between this check and the
    // summary start; an already-running compaction is still awaited
    // by every preflight via the registry.
    if app.is_running(chat_id) {
        return;
    }
    let Some(record) = app.load_chat(chat_id).ok() else {
        return;
    };
    let messages: Vec<Value> = record.messages().to_vec();
    let tokens_before = {
        let projected: &[Value] = deps.project_messages.as_deref().unwrap_or(&messages);
        projected_context_tokens(
            projected,
            deps.system_prompt_tokens,
            deps.estimate_identity(),
        )
    };
    if tokens_before <= deps.threshold_tokens as f64 {
        return; // settled beneath while we waited
    }

    let cut = compaction_cut_index(&messages, KEEP_RECENT_TOKENS, deps.estimate_identity());
    if cut == 0 || cut >= messages.len() {
        return; // no history can be dropped (no-progress: no spend)
    }

    // The previous compaction's kept boundary (chained compactions
    // summarize the old summary + what rode after it).
    let previous = active_compaction_of(&messages).cloned();
    let prev_kept: i64 = previous
        .as_ref()
        .map(|p| kept_index_for(&messages, p))
        .unwrap_or(-1);
    // ANTI-CHURN GUARD: when the cut cannot advance past the previous
    // kept boundary, the kept tail alone carries the projection and
    // re-summarizing the same span cannot shrink it.
    if previous.is_some() && prev_kept != -1 && (cut as i64) <= prev_kept {
        tracing::info!(
            "[chat {chat_id}] compaction skipped — the kept tail alone exceeds the threshold (raise it or shrink the tail)"
        );
        return;
    }

    // The span: from the PREVIOUS kept boundary through the cut. Only
    // a resolved prior boundary (prevKept > 0) supplies the prior
    // summary separately; otherwise the legacy fallback retains any
    // summary markers inside the span (compaction.ts:222-232).
    let (span_start, prior_summary) = if previous.is_some() && prev_kept > 0 {
        let content = previous
            .as_ref()
            .and_then(|p| p.get("content").and_then(Value::as_str))
            .unwrap_or_default()
            .to_string();
        (prev_kept as usize, (!content.is_empty()).then_some(content))
    } else {
        (0, None)
    };
    let span: Vec<Value> = messages[span_start..cut].to_vec();
    // The separately supplied prior summary replaces all summary
    // markers in this span.
    let summary_messages: Vec<Value> = if prior_summary.is_some() {
        span.into_iter()
            .filter(|m| !(m.role() == "custom" && m.custom_type() == Some("compaction")))
            .collect()
    } else {
        span
    };
    let span_text = serialize_for_summary(&summary_messages);
    let full_span = match &prior_summary {
        Some(prior) => {
            format!("[SYSTEM NOTE — prior compaction summary, still authoritative where not superseded]\n{prior}\n\n{span_text}")
        }
        None => span_text,
    };
    let plan_text = plan_tree_to_text(record.tree().as_ref(), &messages);
    let prompt = build_compaction_prompt(&full_span, plan_text.as_deref(), deps.kind.as_str());

    // With no summarizer on these deps (hand-built, or the
    // switch-off production shape from the builder), no-op safely
    // BEFORE any event — no `running: true` survived without a run
    // behind it, no spend, record untouched; the next gate re-arms
    // exactly as after a failure.
    let Some(summarize) = deps.summarize.clone() else {
        tracing::warn!("[chat {chat_id}] compaction skipped — no summarizer wired");
        return;
    };

    app.emit(AppEvent::CompactionChanged {
        chat_id: chat_id.to_string(),
        running: true,
    });
    let outcome: Result<(), String> = async {
        let (summary, usage) = summarize.summarize(&prompt, &deps.engine).await?;
        let trimmed = summary.trim();
        if trimmed.is_empty() {
            return Ok(()); // an empty summary is a refusal artifact — leave the record honest
        }

        let first_kept_id = messages[cut]
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let details = CompactionDetails {
            first_kept_message_id: first_kept_id,
            tokens_before,
            model: Some(deps.model_id.clone()),
            at: now_iso(),
            extra: Default::default(),
        };
        let marker = new_compaction_marker(trimmed, &details);
        let marker_id = marker
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();

        // WRITE PHASE (brief chat_lock): re-read (the learner may
        // skip or toggle while the summary runs), insert the marker
        // where the summarized chat ended at run start so the result
        // matches compacting first and acting after (#518), and touch
        // `updatedAt` — TS `saveMessages` stamps it on every write
        // (src/store/chats.ts:138), which this save mirrors.
        let lock = app.chat_lock(chat_id);
        let _guard = lock.lock().await;
        let mut current = app
            .inner
            .chats
            .load(chat_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("Chat not found: {chat_id}"))?;
        let end = messages.len().min(current.messages().len());
        let mut merged: Vec<Value> = current.messages()[..end].to_vec();
        merged.push(marker);
        merged.extend_from_slice(&current.messages()[end..]);
        *current.messages_mut() = merged;
        current.touch(now_iso());
        app.inner.chats.save(&current).map_err(|e| e.to_string())?;

        // The money channel: the summary is a real model call on the
        // session's own engine — its usage keys to the marker.
        app.inner
            .chats
            .append_turn_usage(
                chat_id,
                TurnUsage {
                    id: uuid_v4(),
                    message_id: marker_id,
                    at: details.at.clone(),
                    model: deps.model_id.clone(),
                    steps: vec![CallUsage {
                        input_tokens: usage.input_tokens,
                        output_tokens: usage.output_tokens,
                        cache_read_tokens: usage.cache_read_tokens,
                        cache_write_tokens: usage.cache_write_tokens,
                        cache_write_1h_tokens: Some(usage.cache_write_1h_tokens.unwrap_or(0.0)),
                        reasoning_tokens: Some(usage.reasoning_tokens.unwrap_or(0.0)),
                        extra: Default::default(),
                    }],
                    extra: Default::default(),
                },
            )
            .map_err(|e| e.to_string())?;
        drop(_guard);
        // Notify-then-fetch: the record gained the marker (the
        // client's dividers appear). parity: compaction.ts:291 emits
        // `record-changed` after the marker + usage writes, before
        // the finally `compaction-changed {running:false}`.
        app.emit(AppEvent::Updated {
            chat_id: chat_id.to_string(),
        });
        app.emit(AppEvent::RecordChanged {
            chat_id: chat_id.to_string(),
        });
        Ok(())
    }
    .await;
    if let Err(err) = outcome {
        // A failed compaction leaves the record untouched — the next
        // turn-start gate retries (the same self-healing law as the
        // extraction trigger).
        tracing::error!("[chat {chat_id}] compaction failed: {err}");
    }
    // finally-equivalent: fires on success, empty summary, and
    // failure alike (but never on the pre-event early returns above).
    app.emit(AppEvent::CompactionChanged {
        chat_id: chat_id.to_string(),
        running: false,
    });
}

// ─── small Value helpers for the probe scan ─────────────────────────────────

trait ToolCallScan {
    fn content_of_tool_calls(&self) -> Vec<ProbeCallRef>;
}

struct ProbeCallRef {
    id: String,
    name: String,
}

impl ToolCallScan for Value {
    fn content_of_tool_calls(&self) -> Vec<ProbeCallRef> {
        let mut out = Vec::new();
        if let Some(blocks) = self.get("content").and_then(Value::as_array) {
            for b in blocks {
                if b.get("type").and_then(Value::as_str) == Some("toolCall") {
                    out.push(ProbeCallRef {
                        id: b
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        name: b
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                    });
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lh_core::subscription::{SubscriptionConnectionRegistry, SubscriptionConnectionStatus};

    fn status(connected: bool, allow_background_use: bool) -> SubscriptionConnectionStatus {
        SubscriptionConnectionStatus {
            connected,
            allow_background_use,
        }
    }

    // parity: learnharness/src/agent/subagents/pi-run.ts:136-140,
    // learnharness/src/server/compaction.ts:85-87 —
    // spec/spikes/subscription-cycle.md §3.2 (S2c): the summarizer's
    // usage is the last ADMITTED non-aborted completion; an assistant
    // whose message_end was DD-2-unadmitted never supplies it. With
    // an empty unadmitted set (BYOK) the read is unchanged.
    #[test]
    fn extract_summary_skips_unadmitted_usage() {
        let assistant = |id: &str, input: f64| {
            json!({
                "id": id, "role": "assistant", "stopReason": "stop",
                "content": [{"type": "text", "text": "summary"}],
                "usage": {"input": input, "output": 1, "cacheRead": 0, "cacheWrite": 0}
            })
        };
        let result = AgentRunResult {
            messages: vec![assistant("a1", 10.0), assistant("a2", 99.0)],
            error_message: None,
        };
        let mut unadmitted = HashSet::new();
        unadmitted.insert("a2".to_string());
        let (_text, usage) = extract_summary(&result, &unadmitted).expect("summary");
        assert_eq!(usage.input_tokens, Some(10.0), "falls back to admitted a1");

        let (_text, usage) = extract_summary(&result, &HashSet::new()).expect("summary");
        assert_eq!(usage.input_tokens, Some(99.0), "BYOK read unchanged");

        let mut both = HashSet::new();
        both.insert("a1".to_string());
        both.insert("a2".to_string());
        let (_text, usage) = extract_summary(&result, &both).expect("summary");
        assert_eq!(usage.input_tokens, None, "all unadmitted reads zero usage");
    }

    // parity: learnharness/src/server/chat-handler.ts:407,946,955 +
    // learnharness/src/agent/subscription-connections.ts:11-15 —
    // spec spikes/subscription-cycle.md §2.1/§3.2 (D14 consent half).
    // Fake connection state only; no real credentials (DD-8).
    #[test]
    fn can_start_matrix() {
        let disabled = SubscriptionConnectionRegistry::disabled();
        let enabled = |provider: &'static str, s: SubscriptionConnectionStatus| {
            SubscriptionConnectionRegistry::enabled_with_statuses([(provider, s)])
        };

        // BYOK unchanged: an ordinary provider starts whenever no
        // turn owns the chat, under any registry state.
        for registry in [&disabled, &SubscriptionConnectionRegistry::default()] {
            assert!(can_start_compaction(false, "openai", registry));
            assert!(can_start_compaction(false, "faux", registry));
            assert!(can_start_compaction(false, "claude-code", registry));
        }
        assert!(can_start_compaction(
            false,
            "openai",
            &enabled("chatgpt", status(true, true))
        ));

        // Turn running refuses regardless of provider/consent.
        assert!(!can_start_compaction(true, "openai", &disabled));
        assert!(!can_start_compaction(
            true,
            "chatgpt",
            &enabled("chatgpt", status(true, true))
        ));

        // Subscription, production (disabled registry): refuses.
        for provider in ["chatgpt", "github-copilot-subscription", "xai-subscription"] {
            assert!(
                !can_start_compaction(false, provider, &disabled),
                "{provider}"
            );
        }
        // Subscription, enabled but not connected / no status: refuses.
        assert!(!can_start_compaction(
            false,
            "chatgpt",
            &enabled("chatgpt", status(false, true))
        ));
        assert!(!can_start_compaction(
            false,
            "chatgpt",
            &SubscriptionConnectionRegistry::enabled_with_statuses([] as [(
                &str,
                SubscriptionConnectionStatus
            ); 0])
        ));
        // Subscription, connected without consent: refuses.
        assert!(!can_start_compaction(
            false,
            "xai-subscription",
            &enabled("xai-subscription", status(true, false))
        ));
        // Subscription, connected + consent (injected fake): passes,
        // for ChatGPT and both native logical ids.
        for provider in ["chatgpt", "github-copilot-subscription", "xai-subscription"] {
            assert!(
                can_start_compaction(false, provider, &enabled(provider, status(true, true))),
                "{provider}"
            );
        }
    }
}
