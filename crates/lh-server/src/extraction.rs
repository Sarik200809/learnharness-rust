//! The extraction service: admission (single-flight, readiness), the
//! serialized audit gate, the extractor stage over Pi, the merger plan
//! application, per-batch usage persistence, and the automatic trigger.
//! TS: `src/agent/subagents/extraction.ts` (registry :617-811, readiness
//! :927-993, `extract` :1093-1130, usage :1185-1208, `runJob` :1216-1232,
//! `executeChatBatches` :1269-1366, `startExtraction` :1368-1449) and
//! `src/server/turn-service.ts:109-139` (trigger). Spec 04 §2.2-§2.12.
//!
//! F2b interim seams (recorded for F2c):
//! - The AUDITOR is a stub trait returning no links (every finding
//!   creates; usage records the TS default `{model:"unknown",steps:[]}`).
//!   F2c replaces [`StubAuditor`] with the agentic identity loop.
//! - The layout SETTLER is a no-op trait (production default
//!   [`NoopLayoutSettler`], called inside the audit lock after the
//!   merge, where TS runs `settleGraphLayout`). Deviation: graph layout
//!   does not settle until the d3 port lands in its own batch.
//! - Admission checks configuration + provider keys only; engine
//!   resolution (TS's third leg) surfaces at the first stage call
//!   (delegated F2 default). Notes extraction is not wired this wave
//!   (chat door only); the prompts/decls for it already live in
//!   `lh_agent::extraction`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use lh_core::chat::{ChatKind, ExtractionRunUsage, ExtractionStageUsage, ExtractionStages};
use lh_core::coverage::{batch_runs, coverage_of, CoverageEntry, CoverageOf, CoverageSlot};
use lh_core::graph::{
    get_graph, merge_findings_plan, mint_prefixed_id, source_digest, EmissionStats, IdentityLink,
    LedgerOp, SessionFindings,
};
use lh_core::ids::{new_id, now_iso, now_ms};
use lh_pi_client::RunHandler;
use lh_pi_protocol::{
    AgentRunParams, FinishTurnParams, FinishTurnResult, Hooks, ModelSpec, ToolExecuteParams,
    ToolResult,
};
use serde_json::{json, Value};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::app::{App, AppEvent};

/// The preparation-abort sentinel for the `prepareStages` seam: the
/// future resolves `Err(Aborted)` (or the row's cancel token fires) to
/// cancel admission. TS: the preparation row's `AbortController`
/// (`extraction.ts:1384-1395`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Aborted;

impl std::fmt::Display for Aborted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("aborted")
    }
}
impl std::error::Error for Aborted {}

/// The catalog-preparation hook awaited under a `queued` row before
/// readiness (subscription catalogs hydrate here in TS). `None` in
/// `AppConfig` = no preparation await.
pub type PrepareStages =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<(), Aborted>> + Send>> + Send + Sync>;

// ─── registry types ─────────────────────────────────────────────────────────

/// Pipeline phases, in order. TS: `ExtractionPhase` (`extraction.ts:630`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractionPhase {
    Queued,
    Extracting,
    Waiting,
    Auditing,
    Merging,
}

impl ExtractionPhase {
    pub fn as_str(&self) -> &'static str {
        match self {
            ExtractionPhase::Queued => "queued",
            ExtractionPhase::Extracting => "extracting",
            ExtractionPhase::Waiting => "waiting",
            ExtractionPhase::Auditing => "auditing",
            ExtractionPhase::Merging => "merging",
        }
    }
}

/// Which front door a run came through. Chat only this wave (notes land
/// with the F2 notes door). TS: `kind: "chat" | "notes"` (`extraction.ts:647`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractionKind {
    Chat,
    Notes,
}

/// One in-flight run, oldest-first feed shape. TS: `RunningExtraction`
/// (`extraction.ts:634-662`) minus the live controller/usage handles.
#[derive(Debug, Clone, PartialEq)]
pub struct RunningExtractionView {
    /// Registry key: the chat id, or `chatId#i` for multi-batch runs.
    pub key: String,
    pub chat_id: String,
    pub kind: ExtractionKind,
    pub phase: ExtractionPhase,
    pub label: Option<String>,
    /// `(i, n)` 1-based, present only when the source fanned out.
    pub part: Option<(usize, usize)>,
    /// Monotonic start stamp (also the usage idempotency key).
    pub started_at: i64,
}

/// The per-chat coverage read surface. TS: `sessionCoverage`
/// (`src/server/chats.ts:216-240`) — spec 04 §2.12.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionCoverage {
    /// ALL messages, invisible included (`slots.length`).
    pub total_messages: usize,
    pub covered_count: usize,
    pub uncovered_count: usize,
    pub covered_tokens: u64,
    pub uncovered_tokens: u64,
    pub running: bool,
    /// Lexicographic max `foldedAt` over the chat's coverage rows.
    pub last_folded_at: Option<String>,
    pub last_error: Option<String>,
}

/// Admission refusals carrying the TS envelope fields
/// (`settings.ts:112-199`). `Practice` is the manual-route refusal
/// (spec 04 §2.4) modeled at the App seam: TS's route answers 400
/// `{"error":"Practice sessions do not extract into the knowledge graph."}`
/// before `startExtraction` ever runs.
#[derive(Debug, thiserror::Error)]
pub enum AdmissionError {
    /// TS envelope `{error, code:"models_not_configured", missing}`.
    #[error("No model configured — set up your models first")]
    ModelsNotConfigured { missing: Vec<String> },
    /// TS envelope `{error, code:"provider_key_missing", provider, slots}`.
    #[error("{error}")]
    ProviderKeyMissing {
        provider: String,
        slots: Vec<String>,
        error: String,
    },
    #[error("Practice sessions do not extract into the knowledge graph.")]
    Practice,
}

/// `startExtraction`'s outcome. TS: `StartChatExtractionResult`
/// (`extraction.ts:852-857`).
pub enum StartOutcome {
    Started(oneshot::Receiver<EmissionStats>),
    AlreadyRunning,
    NothingUncovered,
    Cancelled,
    NotFound,
}

/// `runExtraction`'s error channel: TS throws `Chat not found: <id>` for
/// the not-found status and propagates the admission refusals; every
/// other non-started status resolves to zero stats.
#[derive(Debug, thiserror::Error)]
pub enum RunExtractionError {
    #[error("Chat not found: {0}")]
    ChatNotFound(String),
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    #[error("{0}")]
    Failed(String),
}

/// The identity auditor seam. F2b ships [`StubAuditor`] (no links);
/// F2c replaces it with the agentic loop over the graph tools.
/// TS: `runAuditor` (`extraction.ts:590-615`) + `audit` (`:1132-1179`).
#[async_trait]
pub trait Auditor: Send + Sync {
    async fn audit(&self, findings: &SessionFindings) -> Vec<IdentityLink>;
}

/// Interim auditor: every finding creates a new node (`links: []`).
/// The recorded auditor usage stays the TS default
/// `{model:"unknown",steps:[]}` because no step is ever billed.
pub struct StubAuditor;

#[async_trait]
impl Auditor for StubAuditor {
    async fn audit(&self, _findings: &SessionFindings) -> Vec<IdentityLink> {
        Vec::new()
    }
}

/// The post-merge layout settle seam, called INSIDE the audit lock
/// after the merge appends (TS `settleGraphLayout`, `extraction.ts:1323`).
/// Deviation (delegated F2 default): the production default is a no-op
/// until the d3 layout port lands in its own batch.
#[async_trait]
pub trait LayoutSettler: Send + Sync {
    async fn settle(&self) -> Result<(), String>;
}

/// The no-op production settler (see the trait doc deviation).
pub struct NoopLayoutSettler;

#[async_trait]
impl LayoutSettler for NoopLayoutSettler {
    async fn settle(&self) -> Result<(), String> {
        Ok(())
    }
}

/// Live per-stage usage accumulation on a registry row.
/// TS: `RunningExtraction.usage` (`extraction.ts:655-658`).
#[derive(Debug, Clone, Default)]
pub(crate) struct RunningUsage {
    extractor: Option<ExtractionStageUsage>,
    auditor: Option<ExtractionStageUsage>,
}

/// One in-flight pipeline run. TS: `RunningExtraction` (`extraction.ts:634-662`).
pub(crate) struct RunningExtraction {
    pub key: String,
    pub chat_id: String,
    pub kind: ExtractionKind,
    pub label: Option<String>,
    pub part: Option<(usize, usize)>,
    pub phase: ExtractionPhase,
    pub started_at: i64,
    pub cancel: CancellationToken,
    pub run_id: Mutex<Option<String>>,
    pub usage: Mutex<RunningUsage>,
}

/// The extraction registry + single-flight claims + stored errors +
/// the serialized audit gate. TS: `__lhExtractionRuns` +
/// `__lhAuditLock` + `__lhExtractionErrors` (`extraction.ts:664-687`).
pub struct ExtractionRuntime {
    pub(crate) rows: Mutex<HashMap<String, RunningExtraction>>,
    pub(crate) in_flight: Mutex<HashSet<String>>,
    pub(crate) last_started_at: Mutex<i64>,
    /// Insertion-ordered (oldest first), capped at 200 like TS's Map.
    pub(crate) errors: Mutex<VecDeque<(String, String)>>,
    /// The audit+merge critical section. Deviation from TS's deferred
    /// release: a waiter cancelled via `select!` dequeues immediately
    /// (tokio `Mutex` fairness) instead of holding its queue slot until
    /// its predecessor finishes — successors never hang either way.
    pub(crate) audit_gate: tokio::sync::Mutex<()>,
    auditor: Arc<dyn Auditor>,
    settler: Arc<dyn LayoutSettler>,
}

impl ExtractionRuntime {
    pub fn new() -> Self {
        Self {
            rows: Mutex::new(HashMap::new()),
            in_flight: Mutex::new(HashSet::new()),
            last_started_at: Mutex::new(0),
            errors: Mutex::new(VecDeque::new()),
            audit_gate: tokio::sync::Mutex::new(()),
            auditor: Arc::new(StubAuditor),
            settler: Arc::new(NoopLayoutSettler),
        }
    }

    pub(crate) fn auditor(&self) -> Arc<dyn Auditor> {
        self.auditor.clone()
    }

    pub(crate) fn settler(&self) -> Arc<dyn LayoutSettler> {
        self.settler.clone()
    }
}

impl Default for ExtractionRuntime {
    fn default() -> Self {
        Self::new()
    }
}

// ─── small helpers ──────────────────────────────────────────────────────────

fn load_opt(app: &App, chat_id: &str) -> Option<lh_core::chat::ChatRecord> {
    app.inner.chats.load(chat_id).ok().flatten()
}

fn coverage_now(app: &App, chat_id: &str, record: &lh_core::chat::ChatRecord) -> CoverageOf {
    let entries = app.inner.graph.read_coverage().unwrap_or_default();
    coverage_of(record.messages(), &entries, chat_id)
}

fn zero_stats() -> EmissionStats {
    EmissionStats {
        nodes: 0,
        chains: Some(0),
        dropped_chains: None,
        extra: Default::default(),
    }
}

/// Mint the next monotonic `startedAt` (usage idempotency key).
/// parity: extraction.ts:1009 (`Math.max(Date.now(), last + 1)`)
fn mint_started_at(app: &App) -> i64 {
    let mut last = app.inner.extraction.last_started_at.lock().unwrap();
    let v = now_ms().max(*last + 1);
    *last = v;
    v
}

/// Create-or-update a registry row at a phase, then announce.
/// parity: extraction.ts:1000-1031 (`setPhase` — phase changes never
/// lose the part/label/usage/controller; every transition emits).
fn set_phase(
    app: &App,
    key: &str,
    chat_id: &str,
    phase: ExtractionPhase,
    part: Option<(usize, usize)>,
) {
    let started_at = mint_started_at(app);
    {
        let mut rows = app.inner.extraction.rows.lock().unwrap();
        match rows.get_mut(key) {
            Some(row) => {
                row.phase = phase;
                if row.part.is_none() {
                    row.part = part;
                }
            }
            None => {
                rows.insert(
                    key.to_string(),
                    RunningExtraction {
                        key: key.to_string(),
                        chat_id: chat_id.to_string(),
                        kind: ExtractionKind::Chat,
                        label: None,
                        part,
                        phase,
                        started_at,
                        cancel: CancellationToken::new(),
                        run_id: Mutex::new(None),
                        usage: Mutex::new(RunningUsage::default()),
                    },
                );
            }
        }
    }
    app.emit(AppEvent::ExtractionChanged {
        chat_id: chat_id.to_string(),
        running: true,
    });
}

fn is_chat_running(app: &App, chat_id: &str) -> bool {
    // parity: extraction.ts:713-720 (`isChatExtractionRunning`)
    if app
        .inner
        .extraction
        .in_flight
        .lock()
        .unwrap()
        .contains(chat_id)
    {
        return true;
    }
    app.inner
        .extraction
        .rows
        .lock()
        .unwrap()
        .values()
        .any(|r| r.kind == ExtractionKind::Chat && r.chat_id == chat_id)
}

/// Remove one row and announce the source's resulting liveness.
/// parity: extraction.ts:1028-1031 (`finishExtraction`)
fn finish_row(app: &App, key: &str, chat_id: &str) {
    app.inner.extraction.rows.lock().unwrap().remove(key);
    let running = is_chat_running(app, chat_id);
    app.emit(AppEvent::ExtractionChanged {
        chat_id: chat_id.to_string(),
        running,
    });
}

fn clear_chat_rows(app: &App, chat_id: &str) {
    // parity: extraction.ts:1035-1041 (`clearChatRunningEntries`)
    app.inner
        .extraction
        .rows
        .lock()
        .unwrap()
        .retain(|_, r| !(r.kind == ExtractionKind::Chat && r.chat_id == chat_id));
}

fn row_cancel(app: &App, key: &str) -> Option<CancellationToken> {
    app.inner
        .extraction
        .rows
        .lock()
        .unwrap()
        .get(key)
        .map(|r| r.cancel.clone())
}

fn set_row_run_id(app: &App, key: &str, run_id: &str) {
    let rows = app.inner.extraction.rows.lock().unwrap();
    if let Some(row) = rows.get(key) {
        *row.run_id.lock().unwrap() = Some(run_id.to_string());
    }
}

/// Accumulate one billed step into a row's stage usage (live).
/// parity: extraction.ts:1044-1049 (`recordStep`)
fn record_step(app: &App, key: &str, stage: &str, step: lh_core::chat::CallUsage, model: String) {
    let rows = app.inner.extraction.rows.lock().unwrap();
    let Some(row) = rows.get(key) else { return };
    let mut usage = row.usage.lock().unwrap();
    let slot = match stage {
        "auditor" => &mut usage.auditor,
        _ => &mut usage.extractor,
    };
    let stage_usage = slot.get_or_insert_with(|| ExtractionStageUsage {
        model,
        steps: Vec::new(),
        extra: Default::default(),
    });
    stage_usage.steps.push(step);
}

/// Stored-error LRU (cap 200; rewriting refreshes position).
/// parity: extraction.ts:684-710
fn set_extraction_error(app: &App, chat_id: &str, message: String) {
    let mut errors = app.inner.extraction.errors.lock().unwrap();
    errors.retain(|(id, _)| id != chat_id);
    errors.push_back((chat_id.to_string(), message));
    while errors.len() > 200 {
        errors.pop_front();
    }
}

fn clear_extraction_error(app: &App, chat_id: &str) {
    app.inner
        .extraction
        .errors
        .lock()
        .unwrap()
        .retain(|(id, _)| id != chat_id);
}

fn get_extraction_error(app: &App, chat_id: &str) -> Option<String> {
    app.inner
        .extraction
        .errors
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|(id, _)| id == chat_id)
        .map(|(_, m)| m.clone())
}

/// Classify a failure into the fixed user-facing line. Provider text is
/// diagnostic input only. parity: extraction.ts:745-775
/// (`formatExtractionError`, regex order preserved as substring checks).
fn format_extraction_error(raw: &str) -> String {
    let lower = raw.to_lowercase();
    let any = |needles: &[&str]| needles.iter().any(|n| lower.contains(n));
    if any(&["background use is off", "background use disabled"]) {
        return "Extraction requires background use. Enable it for the selected connection in Providers.".into();
    }
    if lower.contains("never submitted findings") {
        return "The extractor did not submit findings. Try running extraction again.".into();
    }
    if lower.contains("never submitted a review") {
        return "The auditor did not submit a review. Try running extraction again.".into();
    }
    if any(&[
        "429",
        "rate limit",
        "rate-limit",
        "ratelimit",
        "quota",
        "usage limit",
    ]) {
        return "Extraction was rate-limited by the provider. Try again later.".into();
    }
    if any(&[
        "401",
        "403",
        "unauthorized",
        "forbidden",
        "authentication",
        "invalid api key",
        "invalid-api-key",
        "expired",
        "permission is missing",
        "authorization could not be refreshed",
    ]) {
        return "Extraction authentication failed. Check your provider credentials in Settings."
            .into();
    }
    if any(&[
        "timeout",
        "timed out",
        "etimedout",
        "econnreset",
        "econnrefused",
        "enotfound",
        "network",
        "fetch failed",
    ]) {
        return "Extraction failed due to a network or provider timeout. Try again.".into();
    }
    if any(&[
        "context length",
        "context-length",
        "contextlength",
        "maximum context",
        "too many tokens",
    ]) {
        return "Extraction exceeded the model's context limit. Try lowering the extraction chunk size.".into();
    }
    if (lower.contains("model") && lower.contains("not found"))
        || any(&["unknown model", "catalog", "unavailable"])
    {
        return "The selected extraction model is unavailable. Check your model settings.".into();
    }
    "Extraction failed. Check the server logs for details.".into()
}

// ─── readiness + engine resolution ──────────────────────────────────────────

/// The provider a stage resolves to, WITHOUT popping any faux script:
/// a queued `extractor`/`auditor` faux script counts as configured
/// (faux provider), else role override → cheap slot.
/// parity: extraction.ts:927-993 (config + key legs; `ROLE_SLOT` tiers:
/// extractor and auditor are both `"cheap"`, settings.ts:329-339).
fn stage_provider(app: &App, role: &str) -> Option<String> {
    if let Some(queues) = &app.inner.config.job_faux_scripts {
        let queues = queues.lock().unwrap();
        if queues.get(role).is_some_and(|q| !q.is_empty()) {
            return Some("faux".to_string());
        }
    }
    let settings = app.inner.settings.load().unwrap_or_default();
    if let Some(model) = settings.role_override(role).and_then(|o| o.model) {
        return Some(model.0);
    }
    settings.model_slot("cheap").map(|s| s.provider)
}

/// Configuration-then-key refusal, in [extractor, auditor] order.
/// Deviation (delegated F2 default): the engine-resolution leg is
/// deferred to the first stage call (`resolve_extraction_model`).
fn refuse_if_unready(app: &App) -> Result<(), AdmissionError> {
    let roles = [("extractor", "cheap"), ("auditor", "cheap")];
    let configured: Vec<(&str, &str, Option<String>)> = roles
        .iter()
        .map(|(role, tier)| (*role, *tier, stage_provider(app, role)))
        .collect();
    let mut missing: Vec<String> = Vec::new();
    for (_, tier, provider) in &configured {
        if provider.is_none() && !missing.iter().any(|t| t == tier) {
            missing.push((*tier).to_string());
        }
    }
    if !missing.is_empty() {
        tracing::info!(missing = ?missing, "extraction refused — no model configured");
        return Err(AdmissionError::ModelsNotConfigured { missing });
    }
    for (_, tier, provider) in &configured {
        let provider = provider.as_deref().expect("configured checked above");
        if !crate::jobs::provider_key_present(app, provider) {
            let error = crate::jobs::provider_key_missing_error(provider);
            tracing::info!(provider, tier, "extraction refused — provider key missing");
            return Err(AdmissionError::ProviderKeyMissing {
                provider: provider.to_string(),
                slots: vec![(*tier).to_string()],
                error,
            });
        }
    }
    Ok(())
}

/// Engine resolution for one stage call: per-role faux queue first
/// (pop), else role override → cheap slot with the key gate.
/// Mirrors `crate::jobs::resolve_job_model` for the extraction roles.
fn resolve_extraction_model(app: &App, role: &str) -> Result<ModelSpec, String> {
    if let Some(queues) = &app.inner.config.job_faux_scripts {
        let mut queues = queues.lock().unwrap();
        if let Some(queue) = queues.get_mut(role) {
            if let Some(script) = queue.pop_front() {
                return Ok(ModelSpec {
                    provider: "faux".to_string(),
                    id: "faux".to_string(),
                    thinking_level: None,
                    faux: Some(script),
                    custom_provider: None,
                });
            }
        }
    }
    let settings = app.inner.settings.load().unwrap_or_default();
    let slot = settings.model_slot("cheap");
    let override_ = settings.role_override(role);
    let model = override_
        .as_ref()
        .and_then(|o| o.model.clone())
        .or_else(|| slot.as_ref().map(|s| (s.provider.clone(), s.id.clone())));
    let Some((provider, id)) = model else {
        return Err("No model configured — set up your models first".to_string());
    };
    let thinking = override_
        .and_then(|o| o.thinking_level)
        .or_else(|| slot.and_then(|s| s.thinking_level));
    if !crate::jobs::provider_key_present(app, &provider) {
        return Err(crate::jobs::provider_key_missing_error(&provider));
    }
    let mut spec = ModelSpec {
        provider,
        id,
        thinking_level: thinking,
        faux: None,
        custom_provider: None,
    };
    crate::turn::attach_custom(app, &mut spec);
    Ok(spec)
}

// ─── batch execution ────────────────────────────────────────────────────────

struct BatchFailure {
    message: String,
    aborted: bool,
}

fn abort_failure(message: impl Into<String>) -> BatchFailure {
    BatchFailure {
        message: message.into(),
        aborted: true,
    }
}

fn soft_failure(message: impl Into<String>) -> BatchFailure {
    BatchFailure {
        message: message.into(),
        aborted: false,
    }
}

/// One batch's usage record, appended success-or-failure (stats absent
/// on failure); a vanished chat skips the write.
/// parity: extraction.ts:1185-1208 (`persistRunUsage`)
fn persist_run_usage(
    app: &App,
    job_key: &str,
    chat_id: &str,
    duration_ms: i64,
    stats: Option<EmissionStats>,
) {
    let (started_at, usage) = {
        let rows = app.inner.extraction.rows.lock().unwrap();
        let Some(row) = rows.get(job_key) else { return };
        let snapshot = (row.started_at, row.usage.lock().unwrap().clone());
        snapshot
    };
    if load_opt(app, chat_id).is_none() {
        return; // deleted mid-run: the partial spend logs with the record
    }
    let unknown = || ExtractionStageUsage {
        model: "unknown".to_string(),
        steps: Vec::new(),
        extra: Default::default(),
    };
    let entry = ExtractionRunUsage {
        started_at,
        at: now_iso(),
        duration_ms,
        stats,
        stages: ExtractionStages {
            extractor: usage.extractor.unwrap_or_else(unknown),
            auditor: usage.auditor.unwrap_or_else(unknown),
            extra: Default::default(),
        },
        extra: Default::default(),
    };
    if let Err(e) = app.inner.chats.append_extraction_usage(chat_id, &entry) {
        tracing::warn!(chat_id, error = %e, "extraction usage append failed");
    }
}

fn mint_random_id(prefix: &str) -> String {
    let hex: Vec<char> = new_id("x")
        .chars()
        .chain(std::iter::repeat('0'))
        .filter(|c| c.is_ascii_hexdigit())
        .take(12)
        .collect();
    let mut bytes = Vec::with_capacity(6);
    let digits: String = hex.into_iter().collect();
    for i in (0..12).step_by(2) {
        bytes.push(u8::from_str_radix(&digits[i..i + 2], 16).unwrap_or(0));
    }
    mint_prefixed_id(prefix, &bytes)
}

/// The extractor stage: digest-aware prompt, one `submit_findings` tool,
/// no turn cap. parity: extraction.ts:1093-1130 + :495-526, submit-agent.ts.
async fn extract_stage(
    app: &App,
    job_key: &str,
    source_id: &str,
    view: &str,
    batch_ids: &HashSet<String>,
    cancel: &CancellationToken,
) -> Result<SessionFindings, BatchFailure> {
    if cancel.is_cancelled() {
        return Err(abort_failure("aborted"));
    }
    let node_lines = app
        .inner
        .graph
        .read_nodes()
        .map_err(|e| soft_failure(e.to_string()))?;
    let chain_lines = app
        .inner
        .graph
        .read_chains()
        .map_err(|e| soft_failure(e.to_string()))?;
    let graph = get_graph(&node_lines, &chain_lines);
    let digest = source_digest(&graph, source_id);
    let prompt = if digest.is_empty() {
        view.to_string()
    } else {
        format!("{digest}\n\n{view}")
    };
    let existing_ids: HashSet<String> = graph.nodes.iter().map(|n| n.id.clone()).collect();
    let engine = resolve_extraction_model(app, "extractor").map_err(soft_failure)?;
    let model_stamp = format!("{}:{}", engine.provider, engine.id);

    let handler = Arc::new(ExtractionHandler {
        app: app.clone(),
        job_key: job_key.to_string(),
        model_stamp: model_stamp.clone(),
        cancel: cancel.clone(),
        batch_ids: batch_ids.clone(),
        existing_ids: Arc::new(existing_ids),
        captured: Mutex::new(None),
    });
    let run_id = new_id("run");
    set_row_run_id(app, job_key, &run_id);
    let settings = app.inner.settings.load().unwrap_or_default();
    let concurrency = u32::try_from(settings.worker_request_concurrency()).unwrap_or(u32::MAX);
    let params = AgentRunParams {
        run_id: run_id.clone(),
        model: engine,
        system_prompt: lh_agent::extraction::compose_session_instructions(),
        tools: vec![lh_agent::extraction::submit_findings_session_decl()],
        messages: vec![],
        prompt: Some(vec![lh_core::messages::user_text(
            new_id("msg"),
            &prompt,
            now_ms(),
        )]),
        hooks: Hooks {
            finish_turn: true,
            prepare_arguments: true,
        },
        tool_execution: Some("parallel".into()),
        session_id: Some(new_id("run")),
        worker_concurrency: Some(concurrency),
        bypass_worker_admission: false,
    };
    app.sync_custom_key_env().await;
    let result = app
        .inner
        .pi
        .run_agent(params, handler.clone())
        .await
        .map_err(|e| soft_failure(e.to_string()))?;

    // Abort first (pi-run.ts:165), then the provider error, then the
    // never-submitted throw (submit-agent.ts:131).
    if cancel.is_cancelled() {
        return Err(abort_failure("aborted"));
    }
    let assistants: Vec<&Value> = result
        .messages
        .iter()
        .filter(|m| lh_core::messages::role(m) == "assistant")
        .collect();
    if assistants
        .iter()
        .any(|m| m.get("stopReason").and_then(Value::as_str) == Some("aborted"))
    {
        return Err(abort_failure("aborted"));
    }
    if let Some(err) = result.error_message.as_deref().filter(|e| !e.is_empty()) {
        return Err(soft_failure(err.to_string()));
    }
    if let Some(m) = assistants
        .iter()
        .find(|m| m.get("stopReason").and_then(Value::as_str) == Some("error"))
    {
        return Err(soft_failure(
            m.get("errorMessage")
                .and_then(Value::as_str)
                .unwrap_or("Subagent provider error")
                .to_string(),
        ));
    }
    let captured = handler.captured.lock().unwrap().clone();
    match captured {
        Some(findings) => Ok(findings),
        None => Err(soft_failure("the extractor never submitted findings")),
    }
}

/// The extractor's submit handler. parity: submit-agent.ts:99-128 —
/// heal → fill → validate (error result back to the model) → capture;
/// the run ends on the first NON-ERROR submit (no turn cap).
struct ExtractionHandler {
    app: App,
    job_key: String,
    model_stamp: String,
    cancel: CancellationToken,
    batch_ids: HashSet<String>,
    existing_ids: Arc<HashSet<String>>,
    captured: Mutex<Option<SessionFindings>>,
}

#[async_trait]
impl RunHandler for ExtractionHandler {
    async fn execute_tool(&self, p: ToolExecuteParams) -> ToolResult {
        if self.cancel.is_cancelled() {
            return ToolResult::error("Operation aborted", json!({}));
        }
        if p.tool_name != "submit_findings" {
            return ToolResult::error(
                format!("Unknown tool: {}", p.tool_name),
                json!({"tool": p.tool_name, "toolCallId": p.tool_call_id}),
            );
        }
        let healed = lh_agent::extraction::heal_stringified_arrays(&p.args);
        let filled = lh_agent::extraction::fill_findings(&healed);
        let findings: SessionFindings = match serde_json::from_value(filled.clone()) {
            Ok(f) => f,
            Err(e) => {
                return invalid_submit_result(&e.to_string());
            }
        };
        let problem = lh_agent::extraction::validate_session_anchors(&findings, &self.batch_ids)
            .or_else(|| {
                lh_agent::extraction::validate_findings_chains(&findings, &self.existing_ids)
            });
        if let Some(problem) = problem {
            return invalid_submit_result(&problem);
        }
        *self.captured.lock().unwrap() = Some(findings);
        // parity: tool-execute.ts:162-180 (`toToolResult`): object results
        // carry JSON text + the raw value as details.
        let mut result =
            ToolResult::text(serde_json::to_string(&filled).unwrap_or_else(|_| "{}".to_string()));
        result.details = filled;
        result
    }

    async fn finish_turn(&self, _params: FinishTurnParams) -> FinishTurnResult {
        FinishTurnResult {
            action: self
                .captured
                .lock()
                .unwrap()
                .is_some()
                .then(|| "end".to_string()),
        }
    }

    async fn convert_to_llm(&self, messages: Vec<Value>) -> Vec<Value> {
        lh_agent::to_llm_messages(&messages)
    }

    fn on_event(&self, event: Value) {
        // Money channel (pi-run.ts:126-141): admitted, non-aborted
        // assistant completions record one step each, model-stamped
        // `provider:model` from the message itself.
        if let Some(step) = crate::turn::call_usage_from_message_end(&event) {
            let message = event.get("message");
            let model = message
                .and_then(|m| {
                    Some(format!(
                        "{}:{}",
                        m.get("provider")?.as_str()?,
                        m.get("model")?.as_str()?
                    ))
                })
                .unwrap_or_else(|| self.model_stamp.clone());
            record_step(&self.app, &self.job_key, "extractor", step, model);
        }
    }
}

/// parity: tool-execute.ts:117-131 (`invalidInputResult`) for the one
/// submit tool: `Invalid tool input for tool "submit_findings":\n- {p}`
/// with details `{tool, problems:[p]}`.
fn invalid_submit_result(problem: &str) -> ToolResult {
    ToolResult::error(
        format!("Invalid tool input for tool \"submit_findings\":\n- {problem}"),
        json!({"tool": "submit_findings", "problems": [problem]}),
    )
}

/// One batch job body: extract → (audit gate: audit → deleted check →
/// merge plan apply → settle) → stats. Usage persistence and row
/// teardown live in the caller (`runJob` law).
/// parity: extraction.ts:1293-1328.
#[allow(clippy::too_many_arguments)]
async fn execute_one_batch(
    app: &App,
    job_key: &str,
    chat_id: &str,
    title: Option<&str>,
    part: Option<(usize, usize)>,
    batch: &[CoverageSlot],
    failed_output_calls: &HashSet<String>,
) -> Result<EmissionStats, BatchFailure> {
    let messages: Vec<Value> = batch.iter().map(|s| s.message.clone()).collect();
    let view = lh_core::graph::prose_view(&messages, title, Some(failed_output_calls));
    let mut batch_ids: HashSet<String> = HashSet::new();
    for m in &messages {
        let id = m.get("id").and_then(Value::as_str).unwrap_or_default();
        if !lh_core::coverage::message_view_lines(m, id, Some(failed_output_calls)).is_empty() {
            batch_ids.insert(id.to_string());
        }
    }
    set_phase(app, job_key, chat_id, ExtractionPhase::Extracting, part);
    let cancel = row_cancel(app, job_key).ok_or_else(|| abort_failure("aborted"))?;
    let findings = extract_stage(app, job_key, chat_id, &view, &batch_ids, &cancel).await?;

    // The audit lock serializes audit + merge process-wide; a waiter
    // aborted while queued leaves without auditing.
    set_phase(app, job_key, chat_id, ExtractionPhase::Waiting, part);
    let rt = app.inner.extraction.clone();
    let _guard = tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            return Err(abort_failure(
                "extraction aborted while waiting for the audit gate",
            ));
        }
        guard = rt.audit_gate.lock() => guard,
    };
    if cancel.is_cancelled() {
        return Err(abort_failure(
            "extraction aborted while waiting for the audit gate",
        ));
    }
    set_phase(app, job_key, chat_id, ExtractionPhase::Auditing, part);
    let links = rt.auditor().audit(&findings).await;
    set_phase(app, job_key, chat_id, ExtractionPhase::Merging, part);
    if load_opt(app, chat_id).is_none() {
        return Err(abort_failure(format!("chat deleted mid-run: {chat_id}")));
    }
    // One merge timestamp: appended lines and coverage rows share it.
    let now = now_iso();
    let coverage_entries: Vec<CoverageEntry> = batch
        .iter()
        .filter(|s| s.tokens > 0)
        .map(|s| CoverageEntry {
            chat_id: chat_id.to_string(),
            fp: s.fp.clone(),
            tokens: s.tokens,
            folded_at: now.clone(),
        })
        .collect();
    let node_lines = app
        .inner
        .graph
        .read_nodes()
        .map_err(|e| soft_failure(e.to_string()))?;
    let chain_lines = app
        .inner
        .graph
        .read_chains()
        .map_err(|e| soft_failure(e.to_string()))?;
    let mut id_source = |prefix: &str| mint_random_id(prefix);
    let plan = merge_findings_plan(
        &node_lines,
        &chain_lines,
        &findings,
        &links,
        chat_id,
        &now,
        Some(&coverage_entries),
        &now,
        &mut id_source,
    );
    // Apply in plan order: node appends → chain appends → optional
    // chains rewrite → coverage appends (crash seams preserved).
    for op in &plan.ops {
        let applied = match op {
            LedgerOp::AppendNode(node) => app.inner.graph.append_node(node),
            LedgerOp::AppendChain(chain) => app.inner.graph.append_chain(chain),
            LedgerOp::RewriteChains(kept) => app.inner.graph.rewrite_chains(kept),
            LedgerOp::AppendCoverage(entry) => app.inner.graph.append_coverage(entry),
            LedgerOp::AppendCheckpoint(cp) => app.inner.graph.append_checkpoint(cp),
        };
        applied.map_err(|e| soft_failure(e.to_string()))?;
    }
    // Layout settle, still inside the audit lock (no-op production
    // default this wave — see the trait doc). A settle failure after
    // the checkpoint still fails the batch (TS chat-door asymmetry).
    rt.settler().settle().await.map_err(soft_failure)?;
    Ok(plan.stats)
}

/// Serial per-batch execution with failure isolation, stored-error
/// summaries, and the claim release in `finally`.
/// parity: extraction.ts:1269-1366 (`executeChatBatches`).
async fn execute_chat_batches(
    app: &App,
    chat_id: String,
    title: Option<String>,
    batches: Vec<Vec<CoverageSlot>>,
    failed_output_calls: HashSet<String>,
) -> EmissionStats {
    let total = batches.len();
    let mut settled: Vec<Result<EmissionStats, BatchFailure>> = Vec::new();
    for (index, batch) in batches.iter().enumerate() {
        let part = if total > 1 {
            Some((index + 1, total))
        } else {
            None
        };
        let job_key = match part {
            Some((i, _)) => format!("{chat_id}#{i}"),
            None => chat_id.clone(),
        };
        let t0 = Instant::now();
        let result = execute_one_batch(
            app,
            &job_key,
            &chat_id,
            title.as_deref(),
            part,
            batch,
            &failed_output_calls,
        )
        .await;
        persist_run_usage(
            app,
            &job_key,
            &chat_id,
            t0.elapsed().as_millis() as i64,
            result.as_ref().ok().cloned(),
        );
        finish_row(app, &job_key, &chat_id);
        let aborted = matches!(&result, Err(f) if f.aborted);
        settled.push(result);
        if aborted {
            break; // an abort never mints later jobs
        }
    }

    // Aggregate + stored-error summary (partial vs all-failed).
    let mut stats = zero_stats();
    let mut failures: Vec<&BatchFailure> = Vec::new();
    let mut any_ok = false;
    for result in &settled {
        match result {
            Ok(s) => {
                any_ok = true;
                stats.nodes += s.nodes;
                if let Some(chains) = stats.chains.as_mut() {
                    *chains += s.chains.unwrap_or(0);
                }
                if let Some(dropped) = s.dropped_chains {
                    stats.dropped_chains = Some(stats.dropped_chains.unwrap_or(0) + dropped);
                }
            }
            Err(f) => {
                if !f.aborted {
                    failures.push(f);
                }
            }
        }
    }
    if !failures.is_empty() && load_opt(app, &chat_id).is_some() {
        let reason_text = format_extraction_error(&failures[0].message);
        let summary = if any_ok {
            format!(
                "Partial extraction: {} of {} batches failed. {}",
                failures.len(),
                total,
                reason_text
            )
        } else {
            reason_text
        };
        set_extraction_error(app, &chat_id, summary);
    }

    // finally: release the claim, clear rows, announce.
    app.inner
        .extraction
        .in_flight
        .lock()
        .unwrap()
        .remove(&chat_id);
    clear_chat_rows(app, &chat_id);
    app.emit(AppEvent::ExtractionChanged {
        chat_id: chat_id.clone(),
        running: false,
    });
    stats
}

// ─── the App surface ────────────────────────────────────────────────────────

impl App {
    /// Admit one chat extraction run. TS: `startExtraction`
    /// (`extraction.ts:1368-1438`). Practice is refused here (the TS
    /// route's 400, spec 04 §2.4); the manual route does NOT check
    /// `graph.enabled` (matching TS).
    pub async fn start_extraction(&self, chat_id: &str) -> Result<StartOutcome, AdmissionError> {
        let rt = self.inner.extraction.clone();
        {
            let mut in_flight = rt.in_flight.lock().unwrap();
            if in_flight.contains(chat_id) {
                return Ok(StartOutcome::AlreadyRunning);
            }
            in_flight.insert(chat_id.to_string());
        }
        let outcome: Result<StartOutcome, AdmissionError> = async {
            let mut record = match load_opt(self, chat_id) {
                Some(r) => r,
                None => return Ok(StartOutcome::NotFound),
            };
            if record.kind() == ChatKind::Practice {
                return Err(AdmissionError::Practice);
            }
            clear_extraction_error(self, chat_id);
            let mut covered = coverage_now(self, chat_id, &record);
            if covered.uncovered.is_empty() {
                return Ok(StartOutcome::NothingUncovered);
            }

            // Preparation (catalog hydration) awaits under a queued,
            // cancellable row; transcript/coverage may move meanwhile.
            let mut preparing = false;
            if let Some(prepare) = &self.inner.config.prepare_stages {
                set_phase(self, chat_id, chat_id, ExtractionPhase::Queued, None);
                preparing = true;
                let cancel = row_cancel(self, chat_id).unwrap_or_else(|| CancellationToken::new());
                let mut fut = prepare();
                let prepared = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => Err(Aborted),
                    r = &mut fut => r,
                };
                if prepared.is_err() || cancel.is_cancelled() {
                    return Ok(StartOutcome::Cancelled);
                }
                record = match load_opt(self, chat_id) {
                    Some(r) => r,
                    None => return Ok(StartOutcome::NotFound),
                };
                covered = coverage_now(self, chat_id, &record);
                if covered.uncovered.is_empty() {
                    return Ok(StartOutcome::NothingUncovered);
                }
            }
            let _ = preparing;

            refuse_if_unready(self)?;
            let settings = self.inner.settings.load().unwrap_or_default();
            let chunk = settings.extraction_chunk_tokens();
            let batches = batch_runs(&covered.slots, &covered.uncovered, chunk);
            if batches.is_empty() {
                return Ok(StartOutcome::NothingUncovered);
            }

            // The preparation row becomes the first batch job, keeping
            // its controller/start stamp (no separate prep usage record).
            let first_part = if batches.len() > 1 {
                Some((1usize, batches.len()))
            } else {
                None
            };
            let first_key = match first_part {
                Some((i, _)) => format!("{chat_id}#{i}"),
                None => chat_id.to_string(),
            };
            if preparing && first_key != chat_id {
                let mut rows = rt.rows.lock().unwrap();
                if let Some(mut row) = rows.remove(chat_id) {
                    row.key = first_key.clone();
                    rows.insert(first_key.clone(), row);
                }
            }
            set_phase(
                self,
                &first_key,
                chat_id,
                ExtractionPhase::Queued,
                first_part,
            );

            let title_raw = record.title().to_string();
            let title = (!title_raw.is_empty()).then_some(title_raw);
            let failed_output_calls = lh_core::coverage::failed_output_call_ids(record.messages());
            let (done_tx, done_rx) = oneshot::channel();
            let app2 = self.clone();
            let chat_owned = chat_id.to_string();
            tokio::spawn(async move {
                let stats =
                    execute_chat_batches(&app2, chat_owned, title, batches, failed_output_calls)
                        .await;
                let _ = done_tx.send(stats);
            });
            Ok(StartOutcome::Started(done_rx))
        }
        .await;

        if !matches!(outcome, Ok(StartOutcome::Started(_))) {
            match &outcome {
                Err(AdmissionError::ModelsNotConfigured { .. })
                | Err(AdmissionError::ProviderKeyMissing { .. }) => {}
                Err(e) => {
                    // Stored-error law: admission failures other than
                    // the envelope refusals record the sanitized line.
                    if !matches!(e, AdmissionError::Practice) && load_opt(self, chat_id).is_some() {
                        set_extraction_error(
                            self,
                            chat_id,
                            format_extraction_error(&e.to_string()),
                        );
                    }
                }
                _ => {}
            }
            rt.in_flight.lock().unwrap().remove(chat_id);
            clear_chat_rows(self, chat_id);
            self.emit(AppEvent::ExtractionChanged {
                chat_id: chat_id.to_string(),
                running: false,
            });
        }
        outcome
    }

    /// Run to completion (the trigger's entry). TS: `runExtraction`
    /// (`extraction.ts:1440-1449`): not-found throws; every other
    /// non-started status resolves to zero stats.
    pub async fn run_extraction(&self, chat_id: &str) -> Result<EmissionStats, RunExtractionError> {
        match self.start_extraction(chat_id).await? {
            StartOutcome::Started(done) => done
                .await
                .map_err(|_| RunExtractionError::Failed("extraction runner dropped".into())),
            StartOutcome::NotFound => Err(RunExtractionError::ChatNotFound(chat_id.to_string())),
            _ => Ok(zero_stats()),
        }
    }

    /// The coverage read surface for one chat (`None` when the chat is
    /// gone). TS: `sessionCoverage` (`src/server/chats.ts:216-240`).
    pub fn session_coverage(&self, chat_id: &str) -> Option<SessionCoverage> {
        let record = load_opt(self, chat_id)?;
        let entries = self.inner.graph.read_coverage().unwrap_or_default();
        let cov = coverage_of(record.messages(), &entries, chat_id);
        let last_folded_at = entries
            .iter()
            .filter(|e| e.chat_id == chat_id)
            .map(|e| e.folded_at.clone())
            .max();
        Some(SessionCoverage {
            total_messages: cov.slots.len(),
            covered_count: cov.covered_count,
            uncovered_count: cov.uncovered_count,
            covered_tokens: cov.covered_tokens,
            uncovered_tokens: cov.uncovered_tokens,
            running: is_chat_running(self, chat_id),
            last_folded_at,
            last_error: get_extraction_error(self, chat_id),
        })
    }

    /// The last sanitized extraction failure recorded for a chat.
    /// TS: `extractionError` (`extraction.ts:703-705`).
    pub fn extraction_error(&self, chat_id: &str) -> Option<String> {
        get_extraction_error(self, chat_id)
    }

    /// In-flight runs, oldest first. TS: `extractionStatuses`
    /// (`extraction.ts:790-793`).
    pub fn extraction_statuses(&self) -> Vec<RunningExtractionView> {
        let mut views: Vec<RunningExtractionView> = self
            .inner
            .extraction
            .rows
            .lock()
            .unwrap()
            .values()
            .map(|r| RunningExtractionView {
                key: r.key.clone(),
                chat_id: r.chat_id.clone(),
                kind: r.kind,
                phase: r.phase,
                label: r.label.clone(),
                part: r.part,
                started_at: r.started_at,
            })
            .collect();
        views.sort_by_key(|v| v.started_at);
        views
    }

    /// Abort every run owned by a source: cancel tokens fire now, and
    /// each live Pi run is aborted. Returns false when nothing is in
    /// flight (idempotent). TS: `abortExtraction` (`extraction.ts:800-811`).
    pub fn abort_extraction(&self, source_id: &str) -> bool {
        let targets: Vec<(CancellationToken, Option<String>)> = {
            let rows = self.inner.extraction.rows.lock().unwrap();
            rows.values()
                .filter(|r| r.chat_id == source_id)
                .map(|r| (r.cancel.clone(), r.run_id.lock().unwrap().clone()))
                .collect()
        };
        if targets.is_empty() {
            return false;
        }
        for (cancel, run_id) in &targets {
            cancel.cancel();
            if let Some(run_id) = run_id {
                let pi = self.inner.pi.clone();
                let run_id = run_id.clone();
                if tokio::runtime::Handle::try_current().is_ok() {
                    tokio::spawn(async move {
                        let _ = pi.abort(&run_id).await;
                    });
                }
            }
        }
        true
    }
}

/// The graph write channel after a settled turn: fire extraction once
/// the chat's uncovered tokens reach the chunk budget. All gates live
/// here (config switch, practice, graph master switch, threshold);
/// the run itself is fire-and-forget. TS: `triggerExtraction`
/// (`turn-service.ts:109-139`) + the chat-handler gate
/// (`chat-handler.ts:904-909`).The `NODE_ENV==="test"` skip has no Rust
/// analogue: the config switch is the test seam, and direct calls
/// bypass it exactly as TS's injected deps did.
pub fn trigger_extraction(app: &App, chat_id: &str) {
    if !app.inner.config.enable_extraction {
        return;
    }
    let Some(record) = load_opt(app, chat_id) else {
        return;
    };
    if record.kind() == ChatKind::Practice {
        return;
    }
    let settings = app.inner.settings.load().unwrap_or_default();
    if !settings.graph_enabled() {
        return;
    }
    let chunk = settings.extraction_chunk_tokens();
    let covered = coverage_now(app, chat_id, &record);
    if covered.uncovered_tokens < chunk {
        return;
    }
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    let app2 = app.clone();
    let chat_owned = chat_id.to_string();
    tokio::spawn(async move {
        match app2.run_extraction(&chat_owned).await {
            Err(RunExtractionError::Admission(
                e @ (AdmissionError::ModelsNotConfigured { .. }
                | AdmissionError::ProviderKeyMissing { .. }),
            )) => {
                tracing::info!(
                    chat_id = %chat_owned,
                    "extraction skipped — {e}"
                );
            }
            Err(e) => {
                tracing::error!(chat_id = %chat_owned, error = %e, "extraction pipeline failed");
            }
            Ok(_) => {}
        }
    });
}
