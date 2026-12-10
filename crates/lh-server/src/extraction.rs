//! The extraction service: admission (single-flight, readiness), the
//! serialized audit gate, the extractor stage over Pi, the merger plan
//! application, per-batch usage persistence, and the automatic trigger.
//! TS: `src/agent/subagents/extraction.ts` (registry :617-811, readiness
//! :927-993, `extract` :1093-1130, usage :1185-1208, `runJob` :1216-1232,
//! `executeChatBatches` :1269-1366, `startExtraction` :1368-1449) and
//! `src/server/turn-service.ts:109-139` (trigger). Spec 04 §2.2-§2.12.
//!
//! Seams:
//! - The AUDITOR is the agentic identity loop ([`PiAuditor`]) behind
//!   the [`Auditor`] trait; [`StubAuditor`] remains as a test double.
//!   [`GraphLayoutSettler`], called inside the audit lock after the
//!   merge, where TS runs `settleGraphLayout` — the real d3-force port
//!   settle since S4 (wired in `App::start`); [`NoopLayoutSettler`]
//!   remains the `ExtractionRuntime::new` default for direct
//!   construction.
//! - Admission checks configuration + provider keys only; engine
//!   resolution (TS's third leg) surfaces at the first stage call
//!   (delegated F2 default). Both front doors run here: the chat door
//!   (`start_extraction`) and the notes import door (`import_notes_*`,
//!   F2d) — same extract/audit/merge lifecycle, notes prompts and
//!   `fill_notes_findings` at the submit seam, whole-file checkpoint.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use lh_core::chat::{ChatKind, ExtractionRunUsage, ExtractionStageUsage, ExtractionStages};
use lh_core::coverage::{batch_runs, coverage_of, CoverageEntry, CoverageOf, CoverageSlot};
use lh_core::graph::{
    chunk_notes, create_proposition_candidate_search, derive_view, get_graph, merge_findings_plan,
    mint_prefixed_id, proposition_candidate_batch, source_digest, CandidateProposition,
    CandidateRequest, EmissionStats, GraphNode, IdentityLink, LedgerOp, NotesSource, Position,
    PropositionCandidateSearch, SessionFindings,
};
use lh_core::ids::{new_id, now_iso, now_ms, uuid_v4};
use lh_core::layout::incremental_layout;
use lh_core::session_clusters::{attach_imp_to_communities, birth_session_partition};
use lh_pi_client::RunHandler;
use lh_pi_protocol::{
    AgentRunParams, FinishTurnParams, FinishTurnResult, Hooks, ModelSpec, ToolExecuteParams,
    ToolResult,
};
use serde_json::{json, Value};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::app::{App, AppError, AppEvent};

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

/// Which front door a run came through. TS: `kind: "chat" | "notes"`
/// (`extraction.ts:647`).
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

/// Why an audit ended without verdicts. `Aborted` mirrors TS's
/// AbortError path (batch uncovered, no stored error, later batches
/// never minted); `Failed` is an isolated batch failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditorError {
    Aborted(String),
    Failed(String),
}

impl std::fmt::Display for AuditorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AuditorError::Aborted(m) | AuditorError::Failed(m) => f.write_str(m),
        }
    }
}
impl std::error::Error for AuditorError {}

/// The identity auditor seam. Production is [`PiAuditor`] (the agentic
/// loop over the graph tools); tests inject doubles through
/// `App::set_auditor` (TS's direct `auditor` engine seam,
/// `extraction.ts:818`).
/// TS: `runAuditor` (`extraction.ts:590-615`) + `audit` (`:1132-1179`).
#[async_trait]
pub trait Auditor: Send + Sync {
    async fn audit(
        &self,
        app: &App,
        job_key: &str,
        source_id: &str,
        findings: &SessionFindings,
        cancel: &CancellationToken,
    ) -> Result<Vec<IdentityLink>, AuditorError>;
}

/// Test-double auditor: every finding creates a new node (`links: []`),
/// no steps billed (usage keeps the TS default for the stage).
pub struct StubAuditor;

#[async_trait]
impl Auditor for StubAuditor {
    async fn audit(
        &self,
        _app: &App,
        _job_key: &str,
        _source_id: &str,
        _findings: &SessionFindings,
        _cancel: &CancellationToken,
    ) -> Result<Vec<IdentityLink>, AuditorError> {
        Ok(Vec::new())
    }
}

/// The effective auditor for a run: the injected override slot when
/// set, else the runtime's production default.
fn effective_auditor(app: &App) -> Arc<dyn Auditor> {
    app.inner
        .extraction_auditor
        .lock()
        .unwrap()
        .clone()
        .unwrap_or_else(|| app.inner.extraction.auditor())
}

/// The post-merge layout settle seam, called INSIDE the audit lock
/// after the merge appends (TS `settleGraphLayout`, `extraction.ts:1323`,
/// `core/layout-settle.ts:26-54`). Production is [`GraphLayoutSettler`]
/// (wired in `App::start` since S4); [`NoopLayoutSettler`] remains the
/// `ExtractionRuntime::new` default for direct-construction tests.
#[async_trait]
pub trait LayoutSettler: Send + Sync {
    async fn settle(&self) -> Result<(), String>;
}

/// The no-op settler: the `ExtractionRuntime::new` default (tests that
/// construct a runtime directly; production goes through `App::start`,
/// which wires [`GraphLayoutSettler`]).
pub struct NoopLayoutSettler;

#[async_trait]
impl LayoutSettler for NoopLayoutSettler {
    async fn settle(&self) -> Result<(), String> {
        Ok(())
    }
}

/// The production settler: TS `settleGraphLayout`
/// (`core/layout-settle.ts:26-54`) over the typed graph store. The
/// settle is pure sequential compute (the d3-force port is
/// deterministic and single-threaded by design), so it runs on a
/// blocking thread via `spawn_blocking` — no parallelism, no async
/// store IO inside.
pub struct GraphLayoutSettler {
    pub graph: lh_store::GraphStore,
}

#[async_trait]
impl LayoutSettler for GraphLayoutSettler {
    async fn settle(&self) -> Result<(), String> {
        let graph = self.graph.clone();
        tokio::task::spawn_blocking(move || settle_blocking(&graph))
            .await
            .map_err(|e| e.to_string())?
    }
}

/// The settle body, synchronously: read the ledgers, derive the view,
/// partition birth sessions over the stored propositions with imp
/// nodes attached, run the incremental layout warm-started from the
/// positions ledger, and replace the ledger wholesale. An empty graph
/// (no stored nodes) returns without writing — TS parity
/// (`layout-settle.ts:32-33`). The TS pass-through of
/// `logicalEdges`/`impLinks` has no effect here: the settle passes no
/// depth anchor, and in off mode those lists feed only the depth
/// pass (`layout.ts:319,344` are both under `mode !== "off"`), so
/// `incremental_layout`'s off-mode signature is exact for this call.
fn settle_blocking(graph: &lh_store::GraphStore) -> Result<(), String> {
    let node_lines = graph.read_nodes().map_err(|e| e.to_string())?;
    let chain_lines = graph.read_chains().map_err(|e| e.to_string())?;
    let derived = get_graph(&node_lines, &chain_lines);
    if derived.nodes.is_empty() {
        return Ok(());
    }
    let view = derive_view(&derived);
    let previous: HashMap<String, Position> = graph.read_positions_typed().into_iter().collect();
    let mut communities = birth_session_partition(&derived.nodes);
    attach_imp_to_communities(&mut communities, &derived.nodes, &derived.chains);
    let node_ids: Vec<String> = view.nodes.iter().map(|n| n.id.clone()).collect();
    let out = incremental_layout(&node_ids, &view.edges, &previous, &communities)
        .map_err(|e| e.to_string())?;
    graph
        .write_positions_typed(&out, &now_iso())
        .map_err(|e| e.to_string())?;
    Ok(())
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
            auditor: Arc::new(PiAuditor),
            settler: Arc::new(NoopLayoutSettler),
        }
    }

    /// A runtime with an explicit layout settler (production:
    /// `GraphLayoutSettler`, wired in `App::start`). Additive over
    /// [`ExtractionRuntime::new`], which keeps the no-op default.
    pub fn with_settler(settler: Arc<dyn LayoutSettler>) -> Self {
        let mut runtime = Self::new();
        runtime.settler = settler;
        runtime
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
    set_phase_inner(app, key, chat_id, phase, ExtractionKind::Chat, None, part);
}

/// The notes door's `setPhase` (kind `notes`, label = the file path).
/// parity: extraction.ts:1000-1031 + `importNotes`/`runNotesExtraction`
/// call sites (:1556, :1649).
fn set_phase_notes(
    app: &App,
    key: &str,
    source_id: &str,
    phase: ExtractionPhase,
    file_path: &str,
    part: Option<(usize, usize)>,
) {
    set_phase_inner(
        app,
        key,
        source_id,
        phase,
        ExtractionKind::Notes,
        Some(file_path.to_string()),
        part,
    );
}

#[allow(clippy::too_many_arguments)]
fn set_phase_inner(
    app: &App,
    key: &str,
    chat_id: &str,
    phase: ExtractionPhase,
    kind: ExtractionKind,
    label: Option<String>,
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
                        kind,
                        label,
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

/// Stored-error LRU insert (cap 200; rewriting refreshes position).
/// parity: extraction.ts:691-700 (`setExtractionError`: delete, set,
/// evict oldest past 200).
fn lru_insert(errors: &mut VecDeque<(String, String)>, chat_id: &str, message: String) {
    errors.retain(|(id, _)| id != chat_id);
    errors.push_back((chat_id.to_string(), message));
    while errors.len() > 200 {
        errors.pop_front();
    }
}

fn set_extraction_error(app: &App, chat_id: &str, message: String) {
    let mut errors = app.inner.extraction.errors.lock().unwrap();
    lru_insert(&mut errors, chat_id, message);
}

pub(crate) fn clear_extraction_error(app: &App, chat_id: &str) {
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
/// diagnostic input only — never part of the returned status.
/// parity: extraction.ts:745-775 (`formatExtractionError`).
///
/// The typed-envelope passthroughs come first (TS checks the typed
/// errors before touching the message): in Rust the envelopes reach
/// this pure string seam as their `AdmissionError` Display forms, so
/// the models-not-configured line and the provider-key-missing tail
/// (settings.ts:166-187's own matcher) pass through verbatim. Then the
/// TS regex cascade in TS order — emulated faithfully without a regex
/// engine: `.?` is one non-line-terminator char, `.*` stays on one
/// line (JS `.` excludes `\n \r \u2028 \u2029`), matching is
/// case-insensitive.
pub fn format_extraction_error(raw: &str) -> String {
    // Typed-envelope passthrough (extraction.ts:746-748).
    if raw == "No model configured — set up your models first"
        || raw == "Claude Code is unavailable. Enable and set it up in Settings → Providers."
        || raw.ends_with("key is set — add one in Settings → Providers")
        || raw.ends_with("key is set — add one in Settings → Keys")
    {
        return raw.to_string();
    }
    let lower = raw.to_lowercase();
    let any = |needles: &[&str]| needles.iter().any(|n| lower.contains(n));
    // /background use (?:is off|disabled)/i
    if any(&["background use is off", "background use disabled"]) {
        return "Extraction requires background use. Enable it for the selected connection in Providers.".into();
    }
    // /never submitted findings/i — the extractor's own never-submit line.
    if lower.contains("never submitted findings") {
        return "The extractor did not submit findings. Try running extraction again.".into();
    }
    // /never submitted a review/i — the auditor's never-submit line.
    if lower.contains("never submitted a review") {
        return "The auditor did not submit a review. Try running extraction again.".into();
    }
    // /(?:429|rate.?limit|quota|usage limit)/i
    if any(&["429", "quota", "usage limit"]) || dot_join(&lower, "rate", "limit") {
        return "Extraction was rate-limited by the provider. Try again later.".into();
    }
    // /(?:401|403|unauthorized|forbidden|authentication|invalid.?api.?key|
    //   expired|permission is missing|authorization could not be refreshed)/i
    if any(&[
        "401",
        "403",
        "unauthorized",
        "forbidden",
        "authentication",
        "expired",
        "permission is missing",
        "authorization could not be refreshed",
    ]) || dot_chain(&lower, &["invalid", "api", "key"])
    {
        return "Extraction authentication failed. Check your provider credentials in Settings."
            .into();
    }
    // /(?:timeout|timed out|ETIMEDOUT|ECONNRESET|ECONNREFUSED|ENOTFOUND|
    //   network|fetch failed)/i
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
    // /(?:context.?length|maximum context|too many tokens)/i
    if any(&["maximum context", "too many tokens"]) || dot_join(&lower, "context", "length") {
        return "Extraction exceeded the model's context limit. Try lowering the extraction chunk size.".into();
    }
    // /(?:model.*not found|unknown model|catalog|unavailable)/i
    if any(&["unknown model", "catalog", "unavailable"]) || model_not_found_same_line(&lower) {
        return "The selected extraction model is unavailable. Check your model settings.".into();
    }
    "Extraction failed. Check the server logs for details.".into()
}

/// JS `.`: any char except a line terminator.
fn is_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// `left.?right` (case-folded haystack): `right` immediately after
/// `left`, or after exactly one non-line-terminator char.
fn dot_join(lower: &str, left: &str, right: &str) -> bool {
    for (idx, _) in lower.match_indices(left) {
        let rest = &lower[idx + left.len()..];
        if rest.starts_with(right) {
            return true;
        }
        let mut chars = rest.chars();
        if let Some(c) = chars.next() {
            if !is_line_terminator(c) && chars.as_str().starts_with(right) {
                return true;
            }
        }
    }
    false
}

/// `a.?b.?c` over the case-folded haystack (the `invalid.?api.?key`
/// branch): each gap is empty or one non-line-terminator char.
fn dot_chain(lower: &str, parts: &[&str]) -> bool {
    fn go(haystack: &str, parts: &[&str]) -> bool {
        let Some((first, rest_parts)) = parts.split_first() else {
            return true;
        };
        for (idx, _) in haystack.match_indices(first) {
            let rest = &haystack[idx + first.len()..];
            if go(rest, rest_parts) {
                return true;
            }
            let mut chars = rest.chars();
            if let Some(c) = chars.next() {
                if !is_line_terminator(c) && go(chars.as_str(), rest_parts) {
                    return true;
                }
            }
        }
        false
    }
    go(lower, parts)
}

/// `model.*not found` on one line (JS `.` never crosses a terminator).
fn model_not_found_same_line(lower: &str) -> bool {
    for (idx, _) in lower.match_indices("model") {
        let rest = &lower[idx + "model".len()..];
        let line_end = rest.find(is_line_terminator).unwrap_or(rest.len());
        if rest[..line_end].contains("not found") {
            return true;
        }
    }
    false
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

/// The notes half of `persistRunUsage`: the same entry shape lands in
/// the SOURCE record's log (`appendSourceUsage`, idempotent per
/// `startedAt`; an unknown source is a store-level no-op). Stats are
/// absent on failure, exactly as the chat door.
/// parity: extraction.ts:1185-1208 (`run.kind === "notes"` branch).
fn persist_source_usage(
    app: &App,
    job_key: &str,
    source_id: &str,
    duration_ms: i64,
    stats: Option<EmissionStats>,
) {
    let (started_at, usage) = {
        let rows = app.inner.extraction.rows.lock().unwrap();
        let Some(row) = rows.get(job_key) else { return };
        let snapshot = (row.started_at, row.usage.lock().unwrap().clone());
        snapshot
    };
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
    if let Err(e) = app.inner.graph.append_source_usage(source_id, &entry) {
        tracing::warn!(source_id, error = %e, "notes usage append failed");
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
/// no turn cap. `notes` selects the notes door's prompt/decl/fill and
/// drops the session anchor law (batch ids unused).
/// parity: extraction.ts:1093-1130 + :495-526 (session), :1483-1517
/// (notes), submit-agent.ts.
#[allow(clippy::too_many_arguments)]
async fn extract_stage(
    app: &App,
    job_key: &str,
    source_id: &str,
    view: &str,
    batch_ids: &HashSet<String>,
    cancel: &CancellationToken,
    notes: bool,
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
        notes,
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
        system_prompt: if notes {
            lh_agent::extraction::compose_notes_instructions()
        } else {
            lh_agent::extraction::compose_session_instructions()
        },
        tools: vec![if notes {
            lh_agent::extraction::submit_findings_notes_decl()
        } else {
            lh_agent::extraction::submit_findings_session_decl()
        }],
        messages: vec![],
        prompt: Some(vec![lh_core::messages::user_text(
            new_id("msg"),
            &prompt,
            now_ms(),
        )]),
        hooks: Hooks {
            finish_turn: true,
            prepare_arguments: true,
            context_updates: false,
            validate_context: false,
        },
        tool_execution: Some("parallel".into()),
        session_id: Some(new_id("run")),
        worker_concurrency: Some(concurrency),
        bypass_worker_admission: false,
        background: false,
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
    /// Notes door: `fill_notes_findings` (stray `messageId` stripped)
    /// and chain laws only — no session anchors.
    /// parity: extraction.ts:295-310, :547-550.
    notes: bool,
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
        let filled = if self.notes {
            lh_agent::extraction::fill_notes_findings(&healed)
        } else {
            lh_agent::extraction::fill_findings(&healed)
        };
        let findings: SessionFindings = match serde_json::from_value(filled.clone()) {
            Ok(f) => f,
            Err(e) => {
                return invalid_submit_result(&e.to_string());
            }
        };
        let problem = if self.notes {
            lh_agent::extraction::validate_findings_chains(&findings, &self.existing_ids)
        } else {
            lh_agent::extraction::validate_session_anchors(&findings, &self.batch_ids).or_else(
                || lh_agent::extraction::validate_findings_chains(&findings, &self.existing_ids),
            )
        };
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
    invalid_tool_input("submit_findings", problem)
}

/// The generic `invalidInputResult` shape for any tool of this pipeline.
fn invalid_tool_input(tool: &str, problem: &str) -> ToolResult {
    ToolResult::error(
        format!("Invalid tool input for tool \"{tool}\":\n- {problem}"),
        json!({"tool": tool, "problems": [problem]}),
    )
}

// ─── the auditor stage (real agentic identity loop) ─────────────────────────

/// One `find_candidates` request as parsed at the handler seam.
/// `hints`/`cursor` presence is preserved: TS distinguishes an absent
/// hints field from a present one (a continuation with hints — even
/// `[]` — is an error, tools/graph.ts:138).
struct CandidateLookupInput {
    id: String,
    hints: Option<Vec<String>>,
    cursor: Option<String>,
}

/// The per-audit candidate session: the BM25 index built ONCE for this
/// audit (TS builds it lazily on the first lookup — which is the
/// initial-candidates computation — and never refreshes it), plus the
/// continuation-token maps. Tokens are memoized per
/// `[id, hints ?? [], offset]` key, so repeating a request returns the
/// same `nextCursor`; a continuation binds the token to its exact
/// `{id, hints, offset}` query for this audit only.
/// parity: tools/graph.ts:132-160 (`prepareAuditorReview`) +
/// proposition-candidates.ts:128-169 (batch validation/paging).
struct AuditorSession {
    search: PropositionCandidateSearch,
    propositions: Vec<CandidateProposition>,
    continuations: HashMap<String, CandidateRequest>,
    tokens: HashMap<(String, Vec<String>, usize), String>,
}

impl AuditorSession {
    fn new(nodes: &[GraphNode], propositions: Vec<CandidateProposition>) -> Self {
        Self {
            search: create_proposition_candidate_search(nodes),
            propositions,
            continuations: HashMap::new(),
            tokens: HashMap::new(),
        }
    }

    /// The initial batch: one hints-less request per distinct finding
    /// id, first-occurrence order.
    /// parity: tools/graph.ts:160.
    fn initial(&mut self) -> Result<Value, String> {
        let mut ids: Vec<String> = Vec::new();
        for p in &self.propositions {
            if !ids.contains(&p.id) {
                ids.push(p.id.clone());
            }
        }
        let requests: Vec<CandidateLookupInput> = ids
            .into_iter()
            .map(|id| CandidateLookupInput {
                id,
                hints: None,
                cursor: None,
            })
            .collect();
        self.lookup(&requests)
    }

    /// Resolve cursors/hints into exact queries, run the batch, and
    /// reshape to the auditor's `{matches, candidates}` wire shape
    /// (key order: propositionId, candidateIds, nextCursor per match;
    /// id, name, statement, matchedAliases, sessions per candidate).
    fn lookup(&mut self, requests: &[CandidateLookupInput]) -> Result<Value, String> {
        let mut queries: Vec<CandidateRequest> = Vec::with_capacity(requests.len());
        for request in requests {
            match &request.cursor {
                None => queries.push(CandidateRequest {
                    id: request.id.clone(),
                    hints: request.hints.clone().unwrap_or_default(),
                    offset: 0.0,
                }),
                Some(cursor) => {
                    if request.hints.is_some() {
                        return Err("A continuation already fixes its query. Omit hints, or omit cursor to start a new search.".to_string());
                    }
                    let query = self.continuations.get(cursor);
                    match query {
                        Some(q) if q.id == request.id => queries.push(q.clone()),
                        _ => {
                            return Err("Unknown cursor for this finding and audit. Start a fresh lookup without cursor.".to_string());
                        }
                    }
                }
            }
        }
        let batch = proposition_candidate_batch(&self.search, &self.propositions, &queries)?;
        let mut matches: Vec<Value> = Vec::with_capacity(batch.matches.len());
        for (index, m) in batch.matches.iter().enumerate() {
            let next_cursor = m.next_offset.map(|offset| {
                let query = &queries[index];
                let key = (query.id.clone(), query.hints.clone(), offset);
                if let Some(existing) = self.tokens.get(&key) {
                    existing.clone()
                } else {
                    let token = uuid_v4();
                    self.tokens.insert(key, token.clone());
                    self.continuations.insert(
                        token.clone(),
                        CandidateRequest {
                            id: query.id.clone(),
                            hints: query.hints.clone(),
                            offset: offset as f64,
                        },
                    );
                    token
                }
            });
            matches.push(json!({
                "propositionId": m.proposition_id,
                "candidateIds": m.candidate_ids,
                "nextCursor": next_cursor,
            }));
        }
        Ok(json!({"matches": matches, "candidates": batch.candidates}))
    }
}

/// The derived graph nodes, read fresh (the session-list tools read
/// live; only the candidate index is a per-audit snapshot).
/// parity: tools/graph.ts:183,196-199 (getGraph per call).
fn derived_nodes(app: &App) -> Result<Vec<GraphNode>, String> {
    let node_lines = app.inner.graph.read_nodes().map_err(|e| e.to_string())?;
    let chain_lines = app.inner.graph.read_chains().map_err(|e| e.to_string())?;
    Ok(get_graph(&node_lines, &chain_lines).nodes)
}

/// One birth-session entry for the auditor's `list_sessions`.
struct AuditorSessionEntry {
    id: String,
    name: String,
    kind: &'static str,
    created_at: String,
    updated_at: String,
    propositions: usize,
}

/// The birth-session index: counts by first-provenance chatId, chat
/// title/kind/dates when the record exists, else the notes file path,
/// sorted most-recently-active first (undatable sink, id asc).
/// parity: core/graph.ts:638-675 (`graphSessionIndex`) +
/// core/session-clusters.ts:50-52 (`birthSessionOf`).
fn auditor_session_index(app: &App, nodes: &[GraphNode]) -> Vec<AuditorSessionEntry> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for node in nodes {
        if let Some(first) = node.provenance.first() {
            *counts.entry(first.chat_id.clone()).or_insert(0) += 1;
        }
    }
    let chats: HashMap<String, (String, String, String)> = app
        .inner
        .chats
        .list()
        .unwrap_or_default()
        .into_iter()
        .map(|r| {
            (
                r.id().to_string(),
                (
                    r.title().to_string(),
                    r.created_at().to_string(),
                    r.updated_at().to_string(),
                ),
            )
        })
        .collect();
    let sources: HashMap<String, (String, String)> = app
        .inner
        .graph
        .read_sources()
        .unwrap_or_default()
        .into_iter()
        .map(|s| (s.id.clone(), (s.file_path.clone(), s.imported_at.clone())))
        .collect();
    let mut entries: Vec<AuditorSessionEntry> = counts
        .into_iter()
        .map(|(id, propositions)| {
            if let Some((title, created_at, updated_at)) = chats.get(&id) {
                AuditorSessionEntry {
                    id: id.clone(),
                    name: title.clone(),
                    kind: "chat",
                    created_at: created_at.clone(),
                    updated_at: updated_at.clone(),
                    propositions,
                }
            } else {
                let (name, created_at) = sources
                    .get(&id)
                    .map(|(path, at)| (path.clone(), at.clone()))
                    .unwrap_or_else(|| (id.clone(), String::new()));
                AuditorSessionEntry {
                    id,
                    name,
                    kind: "file",
                    created_at,
                    updated_at: String::new(),
                    propositions,
                }
            }
        })
        .collect();
    entries.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    entries
}

/// Render the auditor's `list_sessions` text (no timestamps).
/// parity: tools/graph.ts:182-187.
fn render_auditor_sessions(entries: &[AuditorSessionEntry]) -> String {
    if entries.is_empty() {
        return "The knowledge graph is empty — no session has contributed propositions yet."
            .into();
    }
    let lines: Vec<String> = entries
        .iter()
        .enumerate()
        .map(|(i, s)| {
            format!(
                "{}. {} ({}, {} proposition{}) — id: {}",
                i + 1,
                s.name,
                s.kind,
                s.propositions,
                if s.propositions == 1 { "" } else { "s" },
                s.id
            )
        })
        .collect();
    format!("{} session(s):\n{}", entries.len(), lines.join("\n"))
}

/// Render the auditor's `list_propositions` text (full statements).
/// parity: tools/graph.ts:196-205.
fn render_auditor_propositions(nodes: &[GraphNode], session: &str) -> String {
    let mut born: Vec<&GraphNode> = nodes
        .iter()
        .filter(|n| n.provenance.first().is_some_and(|p| p.chat_id == session))
        .collect();
    born.sort_by(|a, b| a.id.cmp(&b.id));
    if born.is_empty() {
        return format!(
            "No propositions born in session \"{session}\". Call list_sessions for the current ids."
        );
    }
    let lines: Vec<String> = born
        .iter()
        .map(|n| format!("- {} :: {}\n  statement: {}", n.id, n.name, n.statement))
        .collect();
    format!(
        "{} proposition(s) born in this session:\n{}",
        born.len(),
        lines.join("\n")
    )
}

/// Strict submit_review shape gate mirroring the TypeBox schema
/// (extraction.ts:251-262): `links` present, an array of
/// `{id: string, linkTo: string}`. Pi validates before execute in-app;
/// this is the handler-side mirror (the extractor handler's serde
/// gate), returning a problem string for `invalidInputResult`.
fn review_shape_problem(args: &Value) -> Option<String> {
    let links = args.get("links")?;
    let items = links.as_array()?;
    for (i, item) in items.iter().enumerate() {
        if item.get("id").and_then(Value::as_str).is_none() {
            return Some(format!("links[{i}].id must be string"));
        }
        if item.get("linkTo").and_then(Value::as_str).is_none() {
            return Some(format!("links[{i}].linkTo must be string"));
        }
    }
    None
}

/// The production auditor: findings JSON + the initial candidate
/// batch as the prompt, the graph tools plus `submit_review`, no turn
/// cap, steps billed live into the row's auditor usage.
/// parity: extraction.ts:1132-1179 (`audit`) + :590-615 (`runAuditor`)
/// + submit-agent.ts:80-132 (encoded heal, capture, never-submit).
pub struct PiAuditor;

#[async_trait]
impl Auditor for PiAuditor {
    async fn audit(
        &self,
        app: &App,
        job_key: &str,
        source_id: &str,
        findings: &SessionFindings,
        cancel: &CancellationToken,
    ) -> Result<Vec<IdentityLink>, AuditorError> {
        if cancel.is_cancelled() {
            return Err(AuditorError::Aborted("aborted".to_string()));
        }
        let nodes = derived_nodes(app).map_err(AuditorError::Failed)?;
        let propositions: Vec<CandidateProposition> = findings
            .propositions
            .iter()
            .map(CandidateProposition::from)
            .collect();
        let mut session = AuditorSession::new(&nodes, propositions);
        let initial = session.initial().map_err(AuditorError::Failed)?;
        // The prompt: prefix + JSON.stringify({propositions, ...initial}, null, 2).
        // Proposition projection omits messageId (identity-only, :1155-1165).
        let mut input = serde_json::Map::new();
        input.insert(
            "propositions".into(),
            Value::Array(
                findings
                    .propositions
                    .iter()
                    .map(|p| {
                        json!({"id": p.id, "name": p.name, "statement": p.statement, "aliases": p.aliases})
                    })
                    .collect(),
            ),
        );
        if let Some(initial_obj) = initial.as_object() {
            for (key, value) in initial_obj {
                input.insert(key.clone(), value.clone());
            }
        }
        let prompt = format!(
            "Review these proposed findings against the supplied existing records. matches points from finding ids to candidateIds; candidates contains those records:\n\n{}",
            lh_agent::extraction::json_stringify_pretty(&Value::Object(input))
        );
        let engine = resolve_extraction_model(app, "auditor").map_err(AuditorError::Failed)?;
        let model_stamp = format!("{}:{}", engine.provider, engine.id);
        let handler = Arc::new(AuditorHandler {
            app: app.clone(),
            job_key: job_key.to_string(),
            model_stamp: model_stamp.clone(),
            cancel: cancel.clone(),
            session: Mutex::new(session),
            captured: Mutex::new(None),
        });
        let run_id = new_id("run");
        set_row_run_id(app, job_key, &run_id);
        let settings = app.inner.settings.load().unwrap_or_default();
        let concurrency = u32::try_from(settings.worker_request_concurrency()).unwrap_or(u32::MAX);
        let params = AgentRunParams {
            run_id: run_id.clone(),
            model: engine,
            system_prompt: lh_agent::extraction::AUDITOR_INSTRUCTIONS.to_string(),
            tools: vec![
                lh_agent::extraction::find_candidates_decl(),
                lh_agent::extraction::auditor_list_sessions_decl(),
                lh_agent::extraction::auditor_list_propositions_decl(),
                lh_agent::extraction::submit_review_decl(),
            ],
            messages: vec![],
            prompt: Some(vec![lh_core::messages::user_text(
                new_id("msg"),
                &prompt,
                now_ms(),
            )]),
            hooks: Hooks {
                finish_turn: true,
                prepare_arguments: true,
                context_updates: false,
                validate_context: false,
            },
            tool_execution: Some("parallel".into()),
            session_id: Some(new_id("run")),
            worker_concurrency: Some(concurrency),
            bypass_worker_admission: false,
            background: false,
        };
        app.sync_custom_key_env().await;
        let result = app
            .inner
            .pi
            .run_agent(params, handler.clone())
            .await
            .map_err(|e| AuditorError::Failed(e.to_string()))?;

        // Abort first (pi-run.ts:165), then the provider error, then
        // the never-submitted throw (submit-agent.ts:131).
        if cancel.is_cancelled() {
            return Err(AuditorError::Aborted("aborted".to_string()));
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
            return Err(AuditorError::Aborted("aborted".to_string()));
        }
        if let Some(err) = result.error_message.as_deref().filter(|e| !e.is_empty()) {
            return Err(AuditorError::Failed(err.to_string()));
        }
        if let Some(m) = assistants
            .iter()
            .find(|m| m.get("stopReason").and_then(Value::as_str) == Some("error"))
        {
            return Err(AuditorError::Failed(
                m.get("errorMessage")
                    .and_then(Value::as_str)
                    .unwrap_or("Subagent provider error")
                    .to_string(),
            ));
        }
        let _ = source_id;
        let captured = handler.captured.lock().unwrap().clone();
        match captured {
            Some(verdicts) => Ok(verdicts.links),
            None => Err(AuditorError::Failed(
                "the auditor never submitted a review".to_string(),
            )),
        }
    }
}

/// The auditor's tool handler. parity: submit-agent.ts:99-128 +
/// tools/graph.ts:161-208 (`serverExecute` bodies over live stores;
/// thrown lookup errors become error tool results with the exact
/// message).
struct AuditorHandler {
    app: App,
    job_key: String,
    model_stamp: String,
    cancel: CancellationToken,
    session: Mutex<AuditorSession>,
    captured: Mutex<Option<lh_core::graph::AuditVerdicts>>,
}

#[async_trait]
impl RunHandler for AuditorHandler {
    async fn execute_tool(&self, p: ToolExecuteParams) -> ToolResult {
        if self.cancel.is_cancelled() {
            return ToolResult::error("Operation aborted", json!({}));
        }
        match p.tool_name.as_str() {
            "find_candidates" => {
                let Some(items) = p.args.get("propositions").and_then(Value::as_array) else {
                    return invalid_tool_input("find_candidates", "propositions must be an array");
                };
                if items.is_empty() {
                    return invalid_tool_input(
                        "find_candidates",
                        "propositions must contain at least 1 item(s)",
                    );
                }
                let mut requests: Vec<CandidateLookupInput> = Vec::with_capacity(items.len());
                for item in items {
                    let Some(id) = item.get("id").and_then(Value::as_str) else {
                        return invalid_tool_input(
                            "find_candidates",
                            "propositions[].id must be string",
                        );
                    };
                    let hints = match item.get("hints") {
                        None => None,
                        Some(Value::Array(values)) => {
                            let mut hints = Vec::with_capacity(values.len());
                            for value in values {
                                let Some(hint) = value.as_str() else {
                                    return invalid_tool_input(
                                        "find_candidates",
                                        "propositions[].hints[] must be string",
                                    );
                                };
                                hints.push(hint.to_string());
                            }
                            Some(hints)
                        }
                        Some(_) => {
                            return invalid_tool_input(
                                "find_candidates",
                                "propositions[].hints must be an array",
                            );
                        }
                    };
                    let cursor = match item.get("cursor") {
                        None => None,
                        Some(Value::String(s)) => Some(s.clone()),
                        Some(_) => {
                            return invalid_tool_input(
                                "find_candidates",
                                "propositions[].cursor must be string",
                            );
                        }
                    };
                    requests.push(CandidateLookupInput {
                        id: id.to_string(),
                        hints,
                        cursor,
                    });
                }
                let mut session = self.session.lock().unwrap();
                match session.lookup(&requests) {
                    Ok(value) => {
                        let mut result = ToolResult::text(
                            serde_json::to_string(&value).unwrap_or_else(|_| "{}".to_string()),
                        );
                        result.details = value;
                        result
                    }
                    // TS: the lookup throws; pi turns the throw into an
                    // error result carrying the exact message.
                    Err(e) => ToolResult::error(e, json!({})),
                }
            }
            "list_sessions" => match derived_nodes(&self.app) {
                Ok(nodes) => {
                    let text = render_auditor_sessions(&auditor_session_index(&self.app, &nodes));
                    let mut result = ToolResult::text(text.clone());
                    result.details = json!(text);
                    result
                }
                Err(e) => ToolResult::error(e, json!({})),
            },
            "list_propositions" => {
                let session = p
                    .args
                    .get("session")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match derived_nodes(&self.app) {
                    Ok(nodes) => {
                        let text = render_auditor_propositions(&nodes, session);
                        let mut result = ToolResult::text(text.clone());
                        result.details = json!(text);
                        result
                    }
                    Err(e) => ToolResult::error(e, json!({})),
                }
            }
            "submit_review" => {
                // Post-heal args arrive from Pi (the sidecar mirror
                // already ran the encoded heal at prepareArguments);
                // applying the Rust heal again is the idempotent
                // second pass TS composes (submit-agent.ts:91-98).
                let healed = lh_agent::heal::heal_encoded_arguments(
                    p.args.clone(),
                    &lh_agent::extraction::submit_review_decl().parameters,
                );
                if healed.get("links").is_none() {
                    return invalid_tool_input("submit_review", "links is required");
                }
                if let Some(problem) = review_shape_problem(&healed) {
                    return invalid_tool_input("submit_review", &problem);
                }
                let verdicts = lh_agent::extraction::fill_audit(&healed);
                *self.captured.lock().unwrap() = Some(verdicts.clone());
                let details =
                    serde_json::to_value(&verdicts).unwrap_or_else(|_| json!({"links": []}));
                let mut result = ToolResult::text(
                    serde_json::to_string(&details).unwrap_or_else(|_| "{}".to_string()),
                );
                result.details = details;
                result
            }
            other => ToolResult::error(
                format!("Unknown tool: {other}"),
                json!({"tool": other, "toolCallId": p.tool_call_id}),
            ),
        }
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
            record_step(&self.app, &self.job_key, "auditor", step, model);
        }
    }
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
    let findings = extract_stage(app, job_key, chat_id, &view, &batch_ids, &cancel, false).await?;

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
    let links = effective_auditor(app)
        .audit(app, job_key, chat_id, &findings, &cancel)
        .await
        .map_err(|e| match e {
            AuditorError::Aborted(m) => abort_failure(m),
            AuditorError::Failed(m) => soft_failure(m),
        })?;
    set_phase(app, job_key, chat_id, ExtractionPhase::Merging, part);
    if cancel.is_cancelled() {
        return Err(abort_failure("aborted"));
    }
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
    // Layout settle, still inside the audit lock (see the trait doc).
    // A settle failure after the checkpoint still fails the batch
    // (TS chat-door asymmetry).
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

    /// Commit a live-physics rest state (TS `commitPositions`,
    /// `src/server/commit-positions.ts:34-72`; route
    /// `PUT /api/graph/positions`). Sanitizes the payload against the
    /// derived view's ids (propositions + `arg_` implication nodes):
    /// unknown ids and non-object or non-finite coordinates drop,
    /// finite coordinates clamp to ±`MAX_COORD`. A non-object payload
    /// sanitizes to the empty map (TS returns `{}`), writing nothing.
    /// An empty sanitized result writes nothing and returns the empty
    /// map. Otherwise the
    /// sanitized subset REPLACES the whole positions ledger — and if
    /// any known id is missing from it (the graph grew mid-drag), one
    /// settle runs with the client's positions as the warm-start
    /// anchors. Returns the PRE-settle sanitized map (TS return
    /// parity: `commitPositions` returns `positions` as written,
    /// before the absorbing settle replaces the file).
    pub async fn commit_positions(
        &self,
        payload: &Value,
    ) -> Result<serde_json::Map<String, Value>, AppError> {
        let empty_map = serde_json::Map::new();
        let raw = payload.as_object().unwrap_or(&empty_map);
        let store = &self.inner.graph;
        let node_lines = store
            .read_nodes()
            .map_err(|e| AppError::Store(e.to_string()))?;
        let chain_lines = store
            .read_chains()
            .map_err(|e| AppError::Store(e.to_string()))?;
        let view = derive_view(&get_graph(&node_lines, &chain_lines));
        let known: HashSet<&str> = view.nodes.iter().map(|n| n.id.as_str()).collect();

        let mut sanitized: Vec<(String, Position)> = Vec::new();
        let mut out = serde_json::Map::new();
        for (id, value) in raw {
            if !known.contains(id.as_str()) {
                continue;
            }
            let Some(point) = value.as_object() else {
                continue;
            };
            let (Some(x), Some(y)) = (
                point.get("x").and_then(Value::as_f64),
                point.get("y").and_then(Value::as_f64),
            ) else {
                continue;
            };
            if !x.is_finite() || !y.is_finite() {
                continue;
            }
            let clamped_x = x.clamp(-MAX_COORD, MAX_COORD);
            let clamped_y = y.clamp(-MAX_COORD, MAX_COORD);
            sanitized.push((
                id.clone(),
                Position {
                    x: clamped_x,
                    y: clamped_y,
                },
            ));
            let mut entry = serde_json::Map::new();
            entry.insert("x".to_string(), json!(clamped_x));
            entry.insert("y".to_string(), json!(clamped_y));
            out.insert(id.clone(), Value::Object(entry));
        }
        if sanitized.is_empty() {
            return Ok(out);
        }
        store
            .write_positions_typed(&sanitized, &now_iso())
            .map_err(|e| AppError::Store(e.to_string()))?;
        if view.nodes.iter().any(|n| !out.contains_key(&n.id)) {
            GraphLayoutSettler {
                graph: store.clone(),
            }
            .settle()
            .await
            .map_err(AppError::Store)?;
        }
        Ok(out)
    }
}

/// Max |x| or |y| accepted by the positions commit — TS `MAX_COORD`
/// (`commit-positions.ts:27`).
const MAX_COORD: f64 = 1e6;

// ─── the notes import door (F2d) ────────────────────────────────────────────

/// One uploaded notes file at the service seam (no multipart types
/// here; the HTTP route decomposes its form into these).
/// TS: a `File` in `app/api/graph/import/route.ts` plus its resolved
/// relative `filePath` (`:104-111`).
#[derive(Debug, Clone)]
pub struct ImportedFile {
    /// Folder-relative identity path (never a disk path).
    pub path: String,
    pub bytes: Vec<u8>,
}

/// Per-file import outcome. TS: the route's `ImportResult.outcome`
/// (`app/api/graph/import/route.ts:29-31`), spec 04 §2.11/§2.16.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportOutcome {
    Completed,
    Failed,
    Partial,
    Aborted,
    Busy,
}

impl ImportOutcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            ImportOutcome::Completed => "completed",
            ImportOutcome::Failed => "failed",
            ImportOutcome::Partial => "partial",
            ImportOutcome::Aborted => "aborted",
            ImportOutcome::Busy => "busy",
        }
    }
}

/// One file's result, mirroring the route's `ImportResult` wire shape
/// (spec 04 §2.16 step 7): `ok` is exactly `outcome == completed`;
/// config refusals carry `code` (+ `missing` / `provider`+`slots`);
/// pipeline (`NotesImportError`) outcomes carry `stats` = the partial
/// merge stats; pre-pipeline refusals carry neither.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportFileResult {
    pub request_index: usize,
    pub file_path: String,
    pub outcome: ImportOutcome,
    pub ok: bool,
    pub stats: Option<EmissionStats>,
    pub error: Option<String>,
    pub code: Option<String>,
    pub missing: Vec<String>,
    pub provider: Option<String>,
    pub slots: Vec<String>,
    pub notice: Option<String>,
}

impl ImportFileResult {
    fn refused(request_index: usize, file_path: String, error: String) -> Self {
        Self {
            request_index,
            file_path,
            outcome: ImportOutcome::Failed,
            ok: false,
            stats: None,
            error: Some(error),
            code: None,
            missing: Vec::new(),
            provider: None,
            slots: Vec::new(),
            notice: None,
        }
    }
}

/// The notes door's failure channel. TS: `NotesImportError`
/// (`extraction.ts:869-883`: outcome + partialStats + message), with
/// the readiness refusals rethrown as-is beside it (:1659-1670).
#[derive(Debug, thiserror::Error)]
pub enum NotesImportError {
    /// Same `src_` id already in flight. TS message verbatim
    /// (`extraction.ts:1637`).
    #[error("This file is already being imported. Try again when it finishes.")]
    Busy(String),
    #[error("{message}")]
    Aborted {
        stats: Box<EmissionStats>,
        message: String,
    },
    #[error("{message}")]
    Partial {
        stats: Box<EmissionStats>,
        message: String,
    },
    #[error("{message}")]
    Failed {
        stats: Box<EmissionStats>,
        message: String,
    },
    /// `refuseIfStagesUnready` refusals, passthrough (no source write).
    #[error(transparent)]
    Admission(#[from] AdmissionError),
}

impl NotesImportError {
    /// The TS outcome discriminator (`busy` carries no stats).
    pub fn outcome(&self) -> ImportOutcome {
        match self {
            NotesImportError::Busy(_) => ImportOutcome::Busy,
            NotesImportError::Aborted { .. } => ImportOutcome::Aborted,
            NotesImportError::Partial { .. } => ImportOutcome::Partial,
            NotesImportError::Failed { .. } | NotesImportError::Admission(_) => {
                ImportOutcome::Failed
            }
        }
    }

    /// What merged before the failure (zero for busy/admission).
    pub fn partial_stats(&self) -> EmissionStats {
        match self {
            NotesImportError::Aborted { stats, .. }
            | NotesImportError::Partial { stats, .. }
            | NotesImportError::Failed { stats, .. } => (**stats).clone(),
            NotesImportError::Busy(_) | NotesImportError::Admission(_) => zero_stats(),
        }
    }

    pub fn message(&self) -> String {
        match self {
            NotesImportError::Busy(m) => m.clone(),
            NotesImportError::Aborted { message, .. }
            | NotesImportError::Partial { message, .. }
            | NotesImportError::Failed { message, .. } => message.clone(),
            NotesImportError::Admission(e) => e.to_string(),
        }
    }
}

/// The notes view fed to the extractor. parity: extraction.ts:1455-1458
/// (`notesView` — part suffix only when the file actually chunked).
fn notes_view(file_path: &str, chunk: &str, part: Option<(usize, usize)>) -> String {
    let suffix = match part {
        Some((i, n)) if n > 1 => format!(" (part {i}/{n})"),
        _ => String::new(),
    };
    format!("SOURCE (the author's personal notes): {file_path}{suffix}\n\n{chunk}")
}

/// One chunk job: extract → (audit gate: audit → merge → settle).
/// `merged_stats` accumulates BEFORE settle runs, so a settle failure
/// still reports the committed merge in the partial stats — the
/// notes-only asymmetry (chat door counts the batch failed wholesale).
/// parity: extraction.ts:1552-1585 (`runJob` body + `withAuditLock`).
#[allow(clippy::too_many_arguments)]
async fn execute_one_notes_chunk(
    app: &App,
    job_key: &str,
    source_id: &str,
    file_path: &str,
    chunk: &str,
    part: Option<(usize, usize)>,
    imported_at: &str,
    merged_stats: &mut EmissionStats,
    chunk_cancel: &mut Option<CancellationToken>,
) -> Result<EmissionStats, BatchFailure> {
    let view = notes_view(file_path, chunk, part);
    set_phase_notes(
        app,
        job_key,
        source_id,
        ExtractionPhase::Extracting,
        file_path,
        part,
    );
    let cancel = row_cancel(app, job_key).ok_or_else(|| abort_failure("aborted"))?;
    *chunk_cancel = Some(cancel.clone());
    let findings = extract_stage(
        app,
        job_key,
        source_id,
        &view,
        &HashSet::new(),
        &cancel,
        true,
    )
    .await?;

    set_phase_notes(
        app,
        job_key,
        source_id,
        ExtractionPhase::Waiting,
        file_path,
        part,
    );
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
    set_phase_notes(
        app,
        job_key,
        source_id,
        ExtractionPhase::Auditing,
        file_path,
        part,
    );
    let links = effective_auditor(app)
        .audit(app, job_key, source_id, &findings, &cancel)
        .await
        .map_err(|e| match e {
            AuditorError::Aborted(m) => abort_failure(m),
            AuditorError::Failed(m) => soft_failure(m),
        })?;
    set_phase_notes(
        app,
        job_key,
        source_id,
        ExtractionPhase::Merging,
        file_path,
        part,
    );
    if cancel.is_cancelled() {
        return Err(abort_failure("aborted"));
    }
    let now = now_iso();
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
    // Notes path: no coverage entries — the checkpoint is the sessions
    // row stamped with the import's `imported_at`, not merge time.
    let plan = merge_findings_plan(
        &node_lines,
        &chain_lines,
        &findings,
        &links,
        source_id,
        imported_at,
        None,
        &now,
        &mut id_source,
    );
    for op in &plan.ops {
        let applied = match op {
            LedgerOp::AppendNode(node) => app.inner.graph.append_node(node),
            LedgerOp::AppendChain(chain) => app.inner.graph.append_chain(chain),
            LedgerOp::RewriteChains(kept) => app.inner.graph.rewrite_chains(kept),
            // The notes plan never emits coverage ops.
            LedgerOp::AppendCoverage(entry) => app.inner.graph.append_coverage(entry),
            LedgerOp::AppendCheckpoint(cp) => app.inner.graph.append_checkpoint(cp),
        };
        applied.map_err(|e| soft_failure(e.to_string()))?;
    }
    // Capture the committed merge BEFORE layout can fail (see fn doc).
    merged_stats.nodes += plan.stats.nodes;
    if let Some(chains) = merged_stats.chains.as_mut() {
        *chains += plan.stats.chains.unwrap_or(0);
    }
    if let Some(dropped) = plan.stats.dropped_chains {
        merged_stats.dropped_chains = Some(merged_stats.dropped_chains.unwrap_or(0) + dropped);
    }
    rt.settler().settle().await.map_err(soft_failure)?;
    Ok(plan.stats)
}

/// Serial per-chunk execution with the notes outcome law: an abort
/// stops the loop (later chunks never start); a non-abort failure is
/// isolated and the loop goes on; a non-abort failure whose chunk
/// signal IS aborted (cleanup masked the abort) is wrapped as an
/// abort so no later chunk starts either. Earlier merges and billed
/// usage are kept.
/// parity: extraction.ts:1520-1610 (`runNotesExtraction`).
#[allow(clippy::too_many_arguments)]
async fn run_notes_extraction(
    app: &App,
    source_id: &str,
    file_path: &str,
    text: &str,
    imported_at: &str,
) -> Result<EmissionStats, NotesImportError> {
    let settings = app.inner.settings.load().unwrap_or_default();
    let chunk_tokens = settings.extraction_chunk_tokens();
    let chunks = chunk_notes(text, chunk_tokens);
    let total = chunks.len();
    let mut merged_stats = zero_stats();
    let mut settled: Vec<Result<EmissionStats, BatchFailure>> = Vec::new();

    for (index, chunk) in chunks.iter().enumerate() {
        let part = if total > 1 {
            Some((index + 1, total))
        } else {
            None
        };
        let job_key = match part {
            Some((i, _)) => format!("{source_id}#{i}"),
            None => source_id.to_string(),
        };
        // The preparation row becomes the first real chunk, keeping
        // its controller/start stamp (extraction.ts:1549-1555).
        if index == 0 && part.is_some() {
            let mut rows = app.inner.extraction.rows.lock().unwrap();
            if let Some(mut row) = rows.remove(source_id) {
                row.key = job_key.clone();
                rows.insert(job_key.clone(), row);
            }
        }
        let mut chunk_cancel: Option<CancellationToken> = None;
        let t0 = Instant::now();
        let result = execute_one_notes_chunk(
            app,
            &job_key,
            source_id,
            file_path,
            chunk,
            part,
            imported_at,
            &mut merged_stats,
            &mut chunk_cancel,
        )
        .await;
        // Notes-only abort-wrap (extraction.ts:1593-1602).
        let result = match result {
            Err(f) if !f.aborted && chunk_cancel.as_ref().is_some_and(|t| t.is_cancelled()) => {
                Err(abort_failure(format!(
                    "Notes import aborted; job cleanup failed: {}",
                    f.message
                )))
            }
            other => other,
        };
        persist_source_usage(
            app,
            &job_key,
            source_id,
            t0.elapsed().as_millis() as i64,
            result.as_ref().ok().cloned(),
        );
        finish_row(app, &job_key, source_id);
        let aborted = matches!(&result, Err(f) if f.aborted);
        settled.push(result);
        if aborted {
            break;
        }
    }

    let rejected: Vec<&BatchFailure> = settled.iter().filter_map(|r| r.as_ref().err()).collect();
    if !rejected.is_empty() || settled.len() != total {
        let aborted = rejected.iter().any(|f| f.aborted);
        let any_ok = settled.iter().any(Result::is_ok);
        let details = rejected
            .iter()
            .map(|f| f.message.clone())
            .collect::<Vec<_>>()
            .join("; ");
        let message = if details.is_empty() {
            "Notes import did not complete".to_string()
        } else {
            details
        };
        let stats = Box::new(merged_stats.clone());
        return Err(if aborted {
            NotesImportError::Aborted { stats, message }
        } else if any_ok {
            NotesImportError::Partial { stats, message }
        } else {
            NotesImportError::Failed { stats, message }
        });
    }
    let mut stats = zero_stats();
    for result in &settled {
        let Ok(s) = result else {
            unreachable!("all fulfilled past the rejected check")
        };
        stats.nodes += s.nodes;
        if let Some(chains) = stats.chains.as_mut() {
            *chains += s.chains.unwrap_or(0);
        }
        if let Some(dropped) = s.dropped_chains {
            stats.dropped_chains = Some(stats.dropped_chains.unwrap_or(0) + dropped);
        }
    }
    Ok(stats)
}

/// The format-agnostic front door over ONE decoded text.
/// parity: extraction.ts:1634-1673 (`importNotes`) — claim the
/// source exclusion FIRST (busy refuses before any write), run
/// preparation under a queued row (abort → write-free aborted,
/// preparation failure → failed with the classified line), readiness
/// (`refuseIfStagesUnready`; `graph.enabled` does NOT gate imports),
/// then `on_admitted` (source-directory registration), then the
/// source upsert, then the chunked pipeline. The claim is released
/// and the source row finished in `finally` on every path.
pub async fn import_notes_text(
    app: &App,
    file_path: &str,
    text: &str,
) -> Result<EmissionStats, NotesImportError> {
    import_notes_text_admit(app, file_path, text, |path| {
        app.inner
            .source_organization
            .register_imported_source(&app.inner.graph, path)
            .map(|wrote| {
                // parity: src/store/source-organization.ts:28 — TS
                // `registerImport` writes via the org store
                // (server/source-organization.ts:63,67) only when the
                // document changed, and the store emits post-write.
                if wrote {
                    app.emit(AppEvent::SourcesChanged);
                }
            })
            .map_err(|e| e.to_string())
    })
    .await
}

async fn import_notes_text_admit<F>(
    app: &App,
    file_path: &str,
    text: &str,
    on_admitted: F,
) -> Result<EmissionStats, NotesImportError>
where
    F: FnOnce(&str) -> Result<(), String>,
{
    use lh_core::notes_limits::notes_source_id;
    let id = notes_source_id(file_path);
    let rt = app.inner.extraction.clone();
    {
        let mut in_flight = rt.in_flight.lock().unwrap();
        if in_flight.contains(&id) {
            return Err(NotesImportError::Busy(
                "This file is already being imported. Try again when it finishes.".to_string(),
            ));
        }
        in_flight.insert(id.clone());
    }
    let outcome: Result<EmissionStats, NotesImportError> = async {
        // Preparation (catalog hydration) inside the SAME exclusion,
        // advertised by a queued notes row so status/abort see it.
        let mut preparing = false;
        if let Some(prepare) = &app.inner.config.prepare_stages {
            set_phase_notes(app, &id, &id, ExtractionPhase::Queued, file_path, None);
            preparing = true;
            let cancel = row_cancel(app, &id).unwrap_or_else(CancellationToken::new);
            let mut fut = prepare();
            let prepared = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(Aborted),
                r = &mut fut => r,
            };
            if prepared.is_err() && !cancel.is_cancelled() {
                // Preparation threw without an abort (extraction.ts:1652-1655):
                // failed with the classified line, before any write. The
                // seam's sentinel carries no error text, so the classifier
                // sees "aborted" and lands on its generic line.
                return Err(NotesImportError::Failed {
                    stats: Box::new(zero_stats()),
                    message: format_extraction_error("aborted"),
                });
            }
            if cancel.is_cancelled() {
                return Err(NotesImportError::Aborted {
                    stats: Box::new(zero_stats()),
                    message: "Notes import cancelled before admission.".to_string(),
                });
            }
        }
        let _ = preparing;
        // Readiness refusals precede every persistent write; the
        // `graph.enabled` master switch is not consulted (TS law —
        // only the automatic trigger and graph tools read it).
        refuse_if_unready(app)?;
        on_admitted(file_path).map_err(|e| NotesImportError::Failed {
            stats: Box::new(zero_stats()),
            message: e,
        })?;
        let imported_at = now_iso();
        app.inner
            .graph
            .upsert_source(&NotesSource {
                id: id.clone(),
                file_path: file_path.to_string(),
                imported_at: imported_at.clone(),
                content_fp: None,
                extractions: None,
                extra: Default::default(),
            })
            .map_err(|e| NotesImportError::Failed {
                stats: Box::new(zero_stats()),
                message: e.to_string(),
            })?;
        run_notes_extraction(app, &id, file_path, text, &imported_at).await
    }
    .await;
    rt.in_flight.lock().unwrap().remove(&id);
    finish_row(app, &id, &id);
    outcome
}

/// A PDF becomes page-marked Markdown for the chunker; refusals carry
/// the route's exact strings. The page cap is checked before any page
/// is read (count probe only). Markdown itself comes from the
/// lh-media pdfium port (`PdfiumEngine::extract` — the D4 engine; its
/// divergence from pdfjs text items is deviation D28), re-shaped from
/// `pdf_extract`'s per-page stream into `joinPages` form (text pages
/// only, `--- Page N ---\n\n…` joined by blank lines). Image-only
/// census rides `PdfInfo` (no text glyphs + at least one image).
/// parity: app/api/graph/import/route.ts:60-82, pdf-markdown.ts:294-296.
fn pdf_notes_text(bytes: &[u8]) -> Result<(String, String), String> {
    use lh_core::notes_limits::{
        check_pdf_page_count, pdf_import_notice, PDF_OCR_UNSUPPORTED_MESSAGE,
        PDF_UNREADABLE_MESSAGE,
    };
    use lh_media::PdfEngine;
    let unreadable = || PDF_UNREADABLE_MESSAGE.to_string();
    let page_count = lh_media::PdfiumEngine
        .page_count(bytes)
        .map_err(|_| unreadable())?;
    check_pdf_page_count(page_count)?;
    let info = lh_media::PdfiumEngine
        .info(bytes, "import.pdf")
        .map_err(|_| unreadable())?;
    let extracted = lh_media::PdfiumEngine
        .extract(bytes, "all")
        .map_err(|_| unreadable())?;

    // Split the extract stream back into (page, markdown) pairs.
    let mut pages: Vec<(usize, Vec<String>)> = Vec::new();
    for line in extracted.lines() {
        let header = line
            .strip_prefix("--- Page ")
            .and_then(|rest| rest.strip_suffix(" ---"))
            .and_then(|n| n.parse::<usize>().ok());
        match header {
            Some(n) => pages.push((n, Vec::new())),
            None => {
                if let Some((_, body)) = pages.last_mut() {
                    body.push(line.to_string());
                }
            }
        }
    }
    let text_length: std::collections::HashMap<usize, usize> =
        info.pages.iter().map(|p| (p.page, p.text_length)).collect();
    let parts: Vec<String> = pages
        .iter()
        .filter(|(n, _)| text_length.get(n).copied().unwrap_or(0) > 0)
        .map(|(n, body)| format!("--- Page {n} ---\n\n{}", body.join("\n")))
        .collect();
    if parts.is_empty() {
        return Err(PDF_OCR_UNSUPPORTED_MESSAGE.to_string());
    }
    let skipped = info
        .pages
        .iter()
        .filter(|p| p.text_length == 0 && p.image_count > 0)
        .count();
    Ok((parts.join("\n\n"), pdf_import_notice(skipped)))
}

enum PreparedNotes {
    Ready {
        text: String,
        notice: Option<String>,
    },
    Refused(String),
}

/// Per-file pre-pipeline validation + decoding, in TS order: unsafe
/// path, unsupported extension, per-file size, then PDF-by-magic or
/// the plain-text zero-byte heuristic + WHATWG decode. Refusals never
/// register a source or call a model.
/// parity: app/api/graph/import/route.ts:60-82,109-111 (path check is
/// whole-request there; at this service seam it is per-file so one
/// bad path cannot block its siblings — the HTTP route keeps the
/// pre-flight law), lib/notes-import-limits.ts (lh-core mirror).
fn prepare_notes_file(file: &ImportedFile) -> PreparedNotes {
    use lh_core::notes_limits::{
        check_file_size, check_plain_text_bytes, is_pdf_bytes, supported_import_extension,
        valid_notes_path, NOT_PLAIN_TEXT_MESSAGE, UNSAFE_IMPORT_PATH_MESSAGE,
        UNSUPPORTED_TYPE_MESSAGE,
    };
    let file_name = file.path.rsplit('/').next().unwrap_or_default();
    if !valid_notes_path(&file.path, file_name) {
        return PreparedNotes::Refused(UNSAFE_IMPORT_PATH_MESSAGE.to_string());
    }
    if !supported_import_extension(file_name) {
        return PreparedNotes::Refused(UNSUPPORTED_TYPE_MESSAGE.to_string());
    }
    if let Err(e) = check_file_size(file.bytes.len() as u64) {
        return PreparedNotes::Refused(e);
    }
    if is_pdf_bytes(&file.bytes) {
        return match pdf_notes_text(&file.bytes) {
            Ok((text, notice)) => PreparedNotes::Ready {
                text,
                notice: Some(notice),
            },
            Err(e) => PreparedNotes::Refused(e),
        };
    }
    if let Err(e) = check_plain_text_bytes(&file.bytes) {
        // NOT_PLAIN_TEXT_MESSAGE ("This file isn't plain text.").
        debug_assert_eq!(e, NOT_PLAIN_TEXT_MESSAGE);
        return PreparedNotes::Refused(e);
    }
    PreparedNotes::Ready {
        text: lh_core::text_decode::decode(&file.bytes),
        notice: None,
    }
}

/// The batch door behind `App::import_notes`: files are prepared and
/// imported strictly in order (one file's failure never blocks the
/// next; the TS route's 3-wide pool is transport concurrency — the
/// client sends one file per request — and serial service calls keep
/// faux/extractor queue order deterministic). Results are in request
/// order (the route's completion order differs; clients key on
/// `requestIndex` either way). An empty batch is the route's
/// whole-request `"no files"` refusal, surfaced as the typed error.
pub async fn import_notes_batch(
    app: &App,
    files: Vec<ImportedFile>,
) -> Result<Vec<ImportFileResult>, NotesImportError> {
    if files.is_empty() {
        return Err(NotesImportError::Failed {
            stats: Box::new(zero_stats()),
            message: lh_core::notes_limits::NO_FILES_MESSAGE.to_string(),
        });
    }
    let mut results = Vec::with_capacity(files.len());
    for (request_index, file) in files.into_iter().enumerate() {
        let file_path = file.path.clone();
        let prepared = prepare_notes_file(&file);
        let result = match prepared {
            PreparedNotes::Refused(error) => {
                ImportFileResult::refused(request_index, file_path, error)
            }
            PreparedNotes::Ready { text, notice } => {
                match import_notes_text(app, &file_path, &text).await {
                    Ok(stats) => ImportFileResult {
                        request_index,
                        file_path,
                        outcome: ImportOutcome::Completed,
                        ok: true,
                        stats: Some(stats),
                        error: None,
                        code: None,
                        missing: Vec::new(),
                        provider: None,
                        slots: Vec::new(),
                        notice,
                    },
                    Err(NotesImportError::Admission(
                        e @ AdmissionError::ModelsNotConfigured { .. },
                    )) => {
                        let AdmissionError::ModelsNotConfigured { missing } = e else {
                            unreachable!()
                        };
                        ImportFileResult {
                            request_index,
                            file_path,
                            outcome: ImportOutcome::Failed,
                            ok: false,
                            stats: None,
                            error: Some(
                                "No model configured — set up your models first".to_string(),
                            ),
                            code: Some("models_not_configured".to_string()),
                            missing,
                            provider: None,
                            slots: Vec::new(),
                            notice: None,
                        }
                    }
                    Err(NotesImportError::Admission(
                        e @ AdmissionError::ProviderKeyMissing { .. },
                    )) => {
                        let AdmissionError::ProviderKeyMissing {
                            provider,
                            slots,
                            error,
                        } = e
                        else {
                            unreachable!()
                        };
                        ImportFileResult {
                            request_index,
                            file_path,
                            outcome: ImportOutcome::Failed,
                            ok: false,
                            stats: None,
                            error: Some(error),
                            code: Some("provider_key_missing".to_string()),
                            missing: Vec::new(),
                            provider: Some(provider),
                            slots,
                            notice: None,
                        }
                    }
                    Err(e @ NotesImportError::Admission(_)) => ImportFileResult {
                        request_index,
                        file_path,
                        outcome: ImportOutcome::Failed,
                        ok: false,
                        stats: None,
                        error: Some(e.message()),
                        code: None,
                        missing: Vec::new(),
                        provider: None,
                        slots: Vec::new(),
                        notice: None,
                    },
                    Err(e) => ImportFileResult {
                        request_index,
                        file_path,
                        outcome: e.outcome(),
                        ok: false,
                        stats: Some(e.partial_stats()),
                        error: Some(e.message()),
                        code: None,
                        missing: Vec::new(),
                        provider: None,
                        slots: Vec::new(),
                        notice: None,
                    },
                }
            }
        };
        // parity: app/api/graph/import/route.ts:140 — the per-file
        // `finally` emits `sources-changed` on every completion path
        // (completed, refused, failed), after the file's pipeline.
        app.emit(AppEvent::SourcesChanged);
        results.push(result);
    }
    Ok(results)
}

/// The source directory read: chats + notes sources + missing
/// provenance ghosts, over the organization document.
/// parity: src/server/source-organization.ts:15-28 (`read()`).
/// `change()` stays deferred (folder/source organization actions are
/// store-level already; the chat-rename branch routes to
/// `App::rename_chat`).
pub fn source_directory(
    app: &App,
) -> Result<lh_store::source_organization::SourceDirectory, String> {
    use lh_store::source_organization::{
        source_file_label, SourceDirectory, SourceEntry, SourceEntryKind,
    };
    let organization = app
        .inner
        .source_organization
        .read()
        .map_err(|e| e.to_string())?;
    let mut entries: Vec<SourceEntry> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let put =
        |entry: SourceEntry, entries: &mut Vec<SourceEntry>, index: &mut HashMap<String, usize>| {
            // JS Map semantics: rewriting an id keeps its first position.
            match index.get(&entry.id) {
                Some(&i) => entries[i] = entry,
                None => {
                    index.insert(entry.id.clone(), entries.len());
                    entries.push(entry);
                }
            }
        };
    let chats = app.inner.chats.list().map_err(|e| e.to_string())?;
    for record in &chats {
        let chat_kind = match record.kind() {
            ChatKind::Teach => "teach",
            ChatKind::Practice => "practice",
        };
        put(
            SourceEntry {
                id: record.id().to_string(),
                kind: SourceEntryKind::Chat,
                chat_kind: Some(chat_kind.to_string()),
                label: Some(record.title().to_string()),
                created_at: Some(record.created_at().to_string()),
                file_path: None,
            },
            &mut entries,
            &mut index,
        );
    }
    let sources = app.inner.graph.read_sources().map_err(|e| e.to_string())?;
    for source in &sources {
        let label = organization
            .placement_of(&source.id)
            .and_then(|p| p.name)
            .unwrap_or_else(|| source_file_label(&source.file_path));
        put(
            SourceEntry {
                id: source.id.clone(),
                kind: SourceEntryKind::Notes,
                chat_kind: None,
                label: Some(label),
                created_at: Some(source.imported_at.clone()),
                file_path: Some(source.file_path.clone()),
            },
            &mut entries,
            &mut index,
        );
    }
    let node_lines = app.inner.graph.read_nodes().map_err(|e| e.to_string())?;
    let chain_lines = app.inner.graph.read_chains().map_err(|e| e.to_string())?;
    for node in get_graph(&node_lines, &chain_lines).nodes {
        for point in node.provenance {
            if !index.contains_key(&point.chat_id) {
                put(
                    SourceEntry {
                        id: point.chat_id.clone(),
                        kind: SourceEntryKind::Missing,
                        chat_kind: None,
                        label: None,
                        created_at: None,
                        file_path: None,
                    },
                    &mut entries,
                    &mut index,
                );
            }
        }
    }
    Ok(SourceDirectory {
        organization,
        sources: entries,
    })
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

#[cfg(test)]
mod tests {
    use super::*;
    use lh_core::graph::ProvenancePoint;

    fn widget_node(i: usize) -> GraphNode {
        GraphNode {
            id: format!("n_w{i:02}"),
            name: format!("Widget w{i:02}"),
            statement: "Widget calibration alpha beta gamma delta epsilon".into(),
            aliases: vec![],
            created_at: "2026-01-01T00:00:00Z".into(),
            provenance: vec![ProvenancePoint {
                chat_id: "old_chat".into(),
                message_id: "m0".into(),
                extra: Default::default(),
            }],
            extra: Default::default(),
        }
    }

    fn lookup(id: &str) -> CandidateLookupInput {
        CandidateLookupInput {
            id: id.into(),
            hints: None,
            cursor: None,
        }
    }

    // parity: tools/graph.ts:135-160 — page size 5, stable tokens,
    // continuation binding, exact lookup errors; §2.8 wire key order.
    #[test]
    fn auditor_session_paginates_binds_cursors_and_repeats_tokens() {
        let nodes: Vec<GraphNode> = (1..=7).map(widget_node).collect();
        let props = vec![CandidateProposition {
            id: "p1".into(),
            name: "Widget proposal".into(),
            statement: "Widget calibration alpha beta gamma delta epsilon zeta".into(),
            aliases: vec![],
        }];
        let mut session = AuditorSession::new(&nodes, props);

        let initial = session.initial().expect("initial batch");
        let matches = initial["matches"].as_array().unwrap();
        assert_eq!(matches.len(), 1);
        let page1: Vec<&str> = matches[0]["candidateIds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(page1.len(), 5);
        let cursor = matches[0]["nextCursor"].as_str().expect("nextCursor");
        assert!(!cursor.is_empty());
        // Wire key order (TS object literals).
        let match_keys: Vec<&str> = matches[0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(match_keys, ["propositionId", "candidateIds", "nextCursor"]);
        let cand_keys: Vec<&str> = initial["candidates"][0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            cand_keys,
            ["id", "name", "statement", "matchedAliases", "sessions"]
        );
        assert_eq!(initial["candidates"][0]["sessions"], json!(["old_chat"]));
        // Equal scores tie-break by node id asc: page 1 is w01..=w05.
        assert_eq!(page1, ["n_w01", "n_w02", "n_w03", "n_w04", "n_w05"]);

        // Repeating the fresh request returns the SAME page and token.
        let again = session.lookup(&[lookup("p1")]).expect("repeat");
        assert_eq!(again["matches"][0]["nextCursor"], json!(cursor));
        assert_eq!(
            again["matches"][0]["candidateIds"],
            initial["matches"][0]["candidateIds"]
        );

        // Continuation: disjoint page 2, no further cursor.
        let page2 = session
            .lookup(&[CandidateLookupInput {
                id: "p1".into(),
                hints: None,
                cursor: Some(cursor.to_string()),
            }])
            .expect("page 2");
        assert_eq!(
            page2["matches"][0]["candidateIds"],
            json!(["n_w06", "n_w07"])
        );
        assert_eq!(page2["matches"][0]["nextCursor"], Value::Null);

        // Exact TS error strings.
        assert_eq!(
            session
                .lookup(&[CandidateLookupInput {
                    id: "p1".into(),
                    hints: None,
                    cursor: Some("bogus".into()),
                }])
                .unwrap_err(),
            "Unknown cursor for this finding and audit. Start a fresh lookup without cursor."
        );
        assert_eq!(
            session
                .lookup(&[CandidateLookupInput {
                    id: "p1".into(),
                    hints: Some(vec!["x".into()]),
                    cursor: Some(cursor.to_string()),
                }])
                .unwrap_err(),
            "A continuation already fixes its query. Omit hints, or omit cursor to start a new search."
        );
        assert_eq!(
            session.lookup(&[lookup("ghost")]).unwrap_err(),
            "Unknown proposition id \"ghost\". Use an id from the proposed findings."
        );
        assert_eq!(
            session.lookup(&[lookup("p1"), lookup("p1")]).unwrap_err(),
            "Repeated proposition id \"p1\". Combine its hints in one request."
        );
    }

    // parity: extraction.ts:684-700 — 200 cap, rewrite refreshes position.
    #[test]
    fn error_lru_caps_at_200_and_refreshes_on_rewrite() {
        let mut errors: VecDeque<(String, String)> = VecDeque::new();
        lru_insert(&mut errors, "first", "e1".into());
        for i in 0..200 {
            lru_insert(&mut errors, &format!("d{i}"), "e".into());
        }
        assert_eq!(errors.len(), 200);
        assert!(
            !errors.iter().any(|(id, _)| id == "first"),
            "oldest evicted"
        );
        // Rewrite refreshes: d0 survives the next insert, d1 evicts.
        lru_insert(&mut errors, "d0", "fresh".into());
        lru_insert(&mut errors, "last", "e".into());
        assert!(errors.iter().any(|(id, m)| id == "d0" && m == "fresh"));
        assert!(!errors.iter().any(|(id, _)| id == "d1"));
        assert_eq!(errors.front().map(|(id, _)| id.as_str()), Some("d2"));
    }

    // parity: extraction.ts:750-774 — `.?`/`.*` JS regex semantics.
    #[test]
    fn classifier_regex_dot_semantics() {
        let rate = "Extraction was rate-limited by the provider. Try again later.";
        assert_eq!(format_extraction_error("rate_limit hit"), rate);
        assert_eq!(format_extraction_error("RATE-LIMIT hit"), rate);
        let auth = "Extraction authentication failed. Check your provider credentials in Settings.";
        assert_eq!(format_extraction_error("invalidapikey"), auth);
        assert_eq!(format_extraction_error("invalid_api-key"), auth);
        // `.*` does not cross a line terminator.
        assert_eq!(
            format_extraction_error("model does\nnot found"),
            "Extraction failed. Check the server logs for details."
        );
        assert_eq!(
            format_extraction_error("model does not found"),
            "The selected extraction model is unavailable. Check your model settings."
        );
        // Cascade order beats position: 429 anywhere wins over 401.
        assert_eq!(format_extraction_error("401 then later 429"), rate);
    }
}
