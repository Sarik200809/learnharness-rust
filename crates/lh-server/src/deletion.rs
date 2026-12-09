//! Session deletion orchestration: gates, extraction wind-down, the
//! audit-gated trace purge, and the chat-record finish.
//!
//! parity: `learnharness/src/server/chats.ts` `deleteChatSession` /
//! `runningWorkBlocker` / `finishChatDeletion` /
//! `finishChatRecordDeletion` (:35-190) — spec 04 §2.15 (session part).
//! The HTTP mapping (mode validation, status/code/error envelopes) is
//! the route's job (`app/api/chats/[id]/route.ts` DELETE :93-123);
//! [`ChatDeleteOutcome::code`] / [`ChatDeleteOutcome::message`] /
//! [`ChatDeleteOutcome::status`] carry exactly what that mapping needs.
//!
//! Choreography (TS order, owner-locked):
//! 1. Existence — an unknown chat is [`ChatDeleteOutcome::NotFound`].
//! 2. Gates — a running turn or a computing background job refuses
//!    (409); legacy completed work (a saved result, no live loop) is
//!    pending data, not computing work, and never blocks.
//! 3. Extraction wind-down — the chat's own pipeline run is aborted
//!    (true cancellation) and awaited off the registry; a timeout is a
//!    retryable [`ChatDeleteOutcome::ExtractionWindingDown`], never a
//!    forced race. Delegated D-DEL-a: the predicate is registry rows
//!    ∪ the single-flight claim, and the abort re-fires per poll tick.
//! 4. The sync block — with the extraction audit gate held (the Rust
//!    stand-in for TS's no-await event-loop atomicity: no merge can
//!    interleave while held, and no awaits run inside), recheck the
//!    gates, purge the ledgers through the DEL1 plan, delete the job
//!    records, and delete the chat record LAST (a crash mid-block
//!    leaves a deletable chat with a purged graph — re-running the
//!    delete fixes it — never a deleted chat with live traces).
//!
//! Delegated D-DEL-c (mirrors TS's single-session swallow): when the
//! chat-record delete reports failure, TS's `deleteChat` returning
//! `false` skips the post-delete cleanups and still reports success.
//! The Rust store returns `Err(NotFound)` for the same case; it takes
//! the swallow path too. A non-NotFound error is resolved by reload:
//! record gone → the cleanups honestly run (the chat is gone, so its
//! deliveries/failure/side runs must not linger); record present →
//! warn and swallow exactly like the TS `false` path.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use lh_core::graph_deletion::{plan_delete_node_traces, plan_delete_sources_traces};
use lh_core::ids::now_iso;
use lh_store::source_organization::{
    folder_is_empty, SourceDirectory, SourceEntryKind, SourceOrganization,
};
use serde_json::Value;

use crate::app::{App, AppError, AppEvent};

/// The two deletion modes and their stats, re-exported at the deletion
/// seam. TS: `ChatDeleteMode` / `ChatDeletionStats`
/// (`graph-deletion.ts:68,72-81`).
pub use lh_core::graph_deletion::{ChatDeleteMode, ChatDeletionStats, NodeDeletionStats};

/// How long the extraction wind-down may take before the caller gets a
/// retryable refusal (an aborted extraction ends at its next
/// model-call boundary; a wedged provider must never wedge deletion).
/// TS: `WIND_DOWN_TIMEOUT_MS` (`chats.ts:39`).
pub const WIND_DOWN_TIMEOUT_MS: u64 = 10_000;
/// The wind-down poll interval. TS: `WIND_DOWN_POLL_MS` (`chats.ts:40`).
pub const WIND_DOWN_POLL_MS: u64 = 50;

/// Stops a chat's live side answers when the chat record dies. TS:
/// `sideChats.stopAll(chatId)` (`chats.ts:187`, the side-chat service's
/// `stopAll`). The slot on `Inner` defaults to `None` until the
/// side-chat service registers its implementation (S2); deletion
/// falls back to the pre-DEL2 synchronous cancellation
/// (`crate::side_chat::cancel_all_side_chats_sync`) while no stopper
/// is registered, so live side runs keep dying with their chat.
pub trait SideChatStopper: Send + Sync {
    fn stop_all(&self, chat_id: &str);
}

/// What a session deletion did — the route maps it straight to HTTP.
/// TS: `ChatDeleteOutcome` (`chats.ts:43-53`).
#[derive(Debug, Clone, PartialEq)]
pub enum ChatDeleteOutcome {
    /// The session is gone (or its record reported gone): traces purged
    /// per `mode`, `jobs_removed` job records deleted, `graph_revision`
    /// the post-purge stamp (TS computes it after the finish).
    Deleted {
        mode: ChatDeleteMode,
        stats: ChatDeletionStats,
        jobs_removed: usize,
        graph_revision: f64,
    },
    /// No such session (404).
    NotFound,
    /// A turn is running in this session (409); `job_ids` is empty, as
    /// TS's `jobIds: []`.
    TurnInFlight { job_ids: Vec<String> },
    /// Background jobs are still computing in this session (409);
    /// `job_ids` in the job store's list order.
    JobsRunning { job_ids: Vec<String> },
    /// The session's extraction is still winding down (503).
    ExtractionWindingDown,
}

impl ChatDeleteOutcome {
    /// The TS error code, `None` on success. TS: the `code` fields of
    /// `chats.ts:44-46` (mapped by the route at `route.ts:110`).
    pub fn code(&self) -> Option<&'static str> {
        match self {
            ChatDeleteOutcome::Deleted { .. } => None,
            ChatDeleteOutcome::NotFound => Some("not_found"),
            ChatDeleteOutcome::TurnInFlight { .. } => Some("turn_in_flight"),
            ChatDeleteOutcome::JobsRunning { .. } => Some("jobs_running"),
            ChatDeleteOutcome::ExtractionWindingDown => Some("extraction_winding_down"),
        }
    }

    /// The exact TS error string, `None` on success. TS: `chats.ts`
    /// (:84, :98, :107, :120) — em-dashes verbatim.
    pub fn message(&self) -> Option<&'static str> {
        match self {
            ChatDeleteOutcome::Deleted { .. } => None,
            ChatDeleteOutcome::NotFound => Some("No such session"),
            ChatDeleteOutcome::TurnInFlight { .. } => {
                Some("A turn is running in this session — try again when it finishes")
            }
            ChatDeleteOutcome::JobsRunning { .. } => Some(
                "Background jobs are still running in this session — try again when they finish",
            ),
            ChatDeleteOutcome::ExtractionWindingDown => {
                Some("The session's extraction is still winding down — try again in a moment")
            }
        }
    }

    /// The HTTP status the route returns for this outcome. TS: the
    /// `status` fields of `chats.ts:44-46`.
    pub fn status(&self) -> u16 {
        match self {
            ChatDeleteOutcome::Deleted { .. } => 200,
            ChatDeleteOutcome::NotFound => 404,
            ChatDeleteOutcome::TurnInFlight { .. } | ChatDeleteOutcome::JobsRunning { .. } => 409,
            ChatDeleteOutcome::ExtractionWindingDown => 503,
        }
    }

    pub fn is_deleted(&self) -> bool {
        matches!(self, ChatDeleteOutcome::Deleted { .. })
    }
}

fn store_err(e: impl std::fmt::Display) -> AppError {
    AppError::Store(e.to_string())
}

/// The running-work gate (step 2). Synchronous by design: it runs
/// inside the audit-gated sync block, where the recheck must have no
/// await gap (a result wake or a worker may have started during the
/// wind-down; `chats.ts:127-130`).
///
/// Legacy law (`chats.ts:88-92`): a record still flagged `running` but
/// carrying a saved result with no live loop is pending session data,
/// not computing work — deletion must not depend on a prior recovery
/// poll to recognize it. The read is the job STORE's list (the TS
/// `jobStore.listJobs` port), never the recovering `App::list_jobs`:
/// the gate must not respawn the very work it is deciding about.
///
/// parity: `runningWorkBlocker` (`chats.ts:78-103`).
pub(crate) fn running_work_blocker(app: &App, chat_id: &str) -> Option<ChatDeleteOutcome> {
    if app.is_running(chat_id) {
        return Some(ChatDeleteOutcome::TurnInFlight {
            job_ids: Vec::new(),
        });
    }
    let running_jobs: Vec<String> = app
        .inner
        .jobs
        .list_jobs(chat_id)
        .into_iter()
        .filter(|job| {
            job.status() == "running"
                && (job.result().is_none() || crate::jobs::is_job_live(app, job.id()))
        })
        .map(|job| job.id().to_string())
        .collect();
    if !running_jobs.is_empty() {
        return Some(ChatDeleteOutcome::JobsRunning {
            job_ids: running_jobs,
        });
    }
    None
}

/// Whether the chat's extraction pipeline is still registered: any
/// registry row for the chat, or its single-flight claim. Delegated
/// D-DEL-a (rows ∪ inFlight). TS: the `extractionStatuses().some(...)`
/// predicate (`chats.ts:111,114`) — the Rust claim also covers the
/// admission window before the first row lands.
fn extraction_pending(app: &App, chat_id: &str) -> bool {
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
    app.extraction_statuses()
        .iter()
        .any(|run| run.chat_id == chat_id)
}

/// Abort the chat's extraction and await its exit, re-aborting per
/// tick (delegated D-DEL-a) until no rows and no claim remain, or the
/// deadline passes (`Err`). With nothing pending this returns `Ok`
/// immediately — TS only enters the loop when a run is registered
/// (`chats.ts:111-125`).
///
/// parity: the wind-down loop of `deleteChatSession` (`chats.ts:39-40,111-125`).
pub(crate) async fn wind_down_extraction(
    app: &App,
    chat_id: &str,
    timeout: Duration,
    poll: Duration,
) -> Result<(), ()> {
    if !extraction_pending(app, chat_id) {
        return Ok(());
    }
    app.abort_extraction(chat_id);
    let deadline = Instant::now() + timeout;
    loop {
        tokio::time::sleep(poll).await;
        if !extraction_pending(app, chat_id) {
            return Ok(());
        }
        // Re-abort per tick: a run admitted after the first abort (or
        // one whose first cancel raced its registration) is caught on
        // the next pass instead of slipping into the purge.
        app.abort_extraction(chat_id);
        if Instant::now() >= deadline {
            return Err(());
        }
    }
}

fn chat_exists(app: &App, chat_id: &str) -> Result<bool, AppError> {
    app.inner
        .chats
        .load(chat_id)
        .map(|record| record.is_some())
        .map_err(store_err)
}

/// Purge one chat's graph traces through the DEL1 plan: typed reads,
/// the pure plan, the single `rewriteLedgers` call, then the positions
/// write iff the plan carries one (the count-changed gate), stamped
/// with a fresh ISO time. parity: `deleteChatTraces`
/// (`graph-deletion.ts:95-97`, via `deleteSourcesTraces`).
fn purge_traces(
    app: &App,
    chat_id: &str,
    mode: ChatDeleteMode,
) -> Result<ChatDeletionStats, AppError> {
    let ids: HashSet<String> = [chat_id.to_string()].into_iter().collect();
    purge_traces_for(app, &ids, mode)
}

/// Purge a batch of sources' graph traces through the DEL1 plan in ONE
/// rewrite (the caller holds the audit gate). parity:
/// `deleteSourcesTraces` (`graph-deletion.ts:101-244`).
fn purge_traces_for(
    app: &App,
    ids: &HashSet<String>,
    mode: ChatDeleteMode,
) -> Result<ChatDeletionStats, AppError> {
    let graph = &app.inner.graph;
    let nodes = graph.read_nodes().map_err(store_err)?;
    let chains = graph.read_chains().map_err(store_err)?;
    let coverage = graph.read_coverage().map_err(store_err)?;
    let checkpoints = graph.read_checkpoints().map_err(store_err)?;
    let positions = graph.read_positions_typed();
    let plan = plan_delete_sources_traces(
        &nodes,
        &chains,
        &coverage,
        &checkpoints,
        &positions,
        ids,
        mode,
    );
    graph.apply_rewrite_plan(&plan.rewrite).map_err(store_err)?;
    if let Some(positions) = &plan.positions {
        graph
            .write_positions_typed(positions, &now_iso())
            .map_err(store_err)?;
    }
    Ok(plan.stats)
}

/// Post-record-delete cleanups, in TS order (`chats.ts:183-188`):
/// discard the chat's pending deliveries, clear its turn-failure
/// notice (the runtime entry holding it), clear its stored extraction
/// error, and stop its live side answers.
fn cleanup_after_record_gone(app: &App, chat_id: &str) {
    crate::jobs::discard_chat_deliveries(app, chat_id);
    // The runtime entry's `error` is the turn-failure notice; removing
    // the (idle — the gate rechecked) entry clears it with no stale
    // state left for a dead chat. TS: `clearTurnFailure` (chats.ts:185).
    app.inner.runtime.lock().unwrap().remove(chat_id);
    crate::extraction::clear_extraction_error(app, chat_id);
    match app.inner.side_stopper.lock().unwrap().clone() {
        Some(stopper) => stopper.stop_all(chat_id),
        // No stopper registered yet (S2 wires the real one): keep the
        // pre-DEL2 behavior so live side answers still die with the
        // chat instead of resurrecting it at settle.
        None => crate::side_chat::cancel_all_side_chats_sync(app, chat_id),
    }
}

/// Delete a chat's job records, then its chat record, running the
/// post-delete cleanups iff the record is gone. Returns the job-record
/// count removed. TS: `finishChatRecordDeletion` (`chats.ts:181-190`) —
/// the `deleteChat` false-report swallow (module doc, D-DEL-c) and the
/// honest-reload resolution live here so the single-session and batch
/// paths share them.
fn finish_chat_record_deletion(app: &App, chat_id: &str) -> usize {
    let jobs_removed = app.job_delete_for_chat(chat_id);

    // TS: `if (deleteChat(chatId)) { cleanups }` — a false report skips
    // the cleanups and is swallowed (see the module doc, D-DEL-c).
    let record_deleted = match app.inner.chats.delete(chat_id) {
        Ok(()) => true,
        Err(lh_store::StoreError::NotFound(_)) => false,
        Err(e) => {
            // Honest reload: gone → the cleanups run; present → they
            // are skipped, warn-logged, and the outcome still reports
            // the deletion (the TS swallow path).
            let gone = matches!(app.inner.chats.load(chat_id), Ok(None));
            tracing::warn!(
                chat_id,
                error = %e,
                record_gone = gone,
                "chat record delete failed; resolving by reload"
            );
            gone
        }
    };
    if record_deleted {
        cleanup_after_record_gone(app, chat_id);
    } else {
        tracing::warn!(
            chat_id,
            "chat record delete reported failure; skipping post-delete cleanups (TS swallow path)"
        );
    }
    jobs_removed
}

/// The audit-gated sync block: existence + gate recheck, ledger purge,
/// job-record deletion, chat-record deletion last, cleanups, revision.
/// The caller must hold the extraction audit gate, and nothing in
/// here may await — that is the atomicity argument (TS's single
/// synchronous block, `chats.ts:67-76,173-190`).
///
/// parity: `finishChatDeletion` + `finishChatRecordDeletion`
/// (`chats.ts:173-190`), plus the step-1 existence read (`:162` in the
/// sibling `deleteIdleChatRecord`) so a record that vanished under the
/// wind-down reports `NotFound` instead of purging orphan traces.
fn finish_block_locked(
    app: &App,
    chat_id: &str,
    mode: ChatDeleteMode,
) -> Result<ChatDeleteOutcome, AppError> {
    if !chat_exists(app, chat_id)? {
        return Ok(ChatDeleteOutcome::NotFound);
    }
    if let Some(blocker) = running_work_blocker(app, chat_id) {
        return Ok(blocker);
    }

    // Ledgers first, jobs next, the chat record LAST (chats.ts:174-178).
    let stats = purge_traces(app, chat_id, mode)?;
    let jobs_removed = finish_chat_record_deletion(app, chat_id);

    let graph_revision = app.inner.graph.revision();
    // Pre-existing Rust behavior (retained per the DEL2 design): the
    // GPUI chat list refreshes off `ChatsChanged`. TS's session DELETE
    // emits no event; the emission stays as the recorded deviation.
    app.emit(AppEvent::ChatsChanged);
    Ok(ChatDeleteOutcome::Deleted {
        mode,
        stats,
        jobs_removed,
        graph_revision,
    })
}

/// Delete a session: gates → extraction wind-down → the audit-gated
/// sync block. parity: `deleteChatSession` (`chats.ts:105-133`),
/// spec 04 §2.15. The `Err` arm carries only store failures from the
/// existence read / the purge; every gate outcome is an `Ok` outcome
/// value for the route layer to map.
pub async fn delete_chat_session(
    app: &App,
    chat_id: &str,
    mode: ChatDeleteMode,
) -> Result<ChatDeleteOutcome, AppError> {
    if !chat_exists(app, chat_id)? {
        return Ok(ChatDeleteOutcome::NotFound);
    }
    if let Some(blocker) = running_work_blocker(app, chat_id) {
        return Ok(blocker);
    }
    if wind_down_extraction(
        app,
        chat_id,
        Duration::from_millis(WIND_DOWN_TIMEOUT_MS),
        Duration::from_millis(WIND_DOWN_POLL_MS),
    )
    .await
    .is_err()
    {
        return Ok(ChatDeleteOutcome::ExtractionWindingDown);
    }
    // Hold the audit gate across recheck + purge + finish. The gate is
    // the extraction merge lock (TS's `withAuditLock`), so no merge can
    // interleave with the ledger rewrite; the block itself runs no
    // awaits. The only await here is the acquisition.
    let _gate = app.inner.extraction.audit_gate.lock().await;
    finish_block_locked(app, chat_id, mode)
}

/// The legacy synchronous `App::delete_chat` fast path (preserve-graph,
/// `Result<()>`): the same gates and gated block, but a synchronous
/// caller cannot wind extraction down, so a pending run is aborted and
/// refused `Busy` (retryable) instead of raced — and a contended audit
/// gate refuses the same way. The async [`delete_chat_session`] is the
/// primary surface; this exists so the pre-DEL2 sync callers (the
/// `lh-app` runtime bridge, in-crate tests) keep compiling unchanged.
pub(crate) fn delete_chat_legacy(app: &App, chat_id: &str) -> Result<(), AppError> {
    if running_work_blocker(app, chat_id).is_some() {
        return Err(AppError::Busy);
    }
    if extraction_pending(app, chat_id) {
        app.abort_extraction(chat_id);
        return Err(AppError::Busy);
    }
    let Ok(_gate) = app.inner.extraction.audit_gate.try_lock() else {
        app.abort_extraction(chat_id);
        return Err(AppError::Busy);
    };
    match finish_block_locked(app, chat_id, ChatDeleteMode::PreserveGraph)? {
        ChatDeleteOutcome::Deleted { .. } => Ok(()),
        ChatDeleteOutcome::NotFound => Err(AppError::NotFound),
        // A blocker that appeared between the pre-check and the block
        // (or a wind-down refusal) is the legacy `Busy`.
        _ => Err(AppError::Busy),
    }
}

// ─── single-node deletion (DEL3) ────────────────────────────────────────────

/// What a single-node deletion did — the route maps it straight to HTTP.
/// TS: `NodeDeleteOutcome` (`server/graph.ts:78-81`).
#[derive(Debug, Clone, PartialEq)]
pub enum NodeDeleteOutcome {
    /// The node (or argument) died: chain lines removed + the post-write
    /// revision stamp.
    Deleted {
        stats: NodeDeletionStats,
        graph_revision: f64,
    },
    /// No such node/argument (404).
    NotFound,
    /// An extraction is running somewhere (409; never aborted here).
    ExtractionRunning,
}

impl NodeDeleteOutcome {
    /// The TS error code, `None` on success. TS: the `code` fields of
    /// `server/graph.ts:79-80`.
    pub fn code(&self) -> Option<&'static str> {
        match self {
            NodeDeleteOutcome::Deleted { .. } => None,
            NodeDeleteOutcome::NotFound => Some("not_found"),
            NodeDeleteOutcome::ExtractionRunning => Some("extraction_running"),
        }
    }

    /// The exact TS error string, `None` on success. TS:
    /// `server/graph.ts:112,119`. NOTE the wording differs from the
    /// source-deletion gate ("…when the activity dock drains",
    /// `source-deletion.ts:34`) — both are pinned verbatim.
    pub fn message(&self) -> Option<&'static str> {
        match self {
            NodeDeleteOutcome::Deleted { .. } => None,
            NodeDeleteOutcome::NotFound => Some("No such node"),
            NodeDeleteOutcome::ExtractionRunning => {
                Some("An extraction is running — try again when it finishes")
            }
        }
    }

    /// The HTTP status the route returns for this outcome.
    pub fn status(&self) -> u16 {
        match self {
            NodeDeleteOutcome::Deleted { .. } => 200,
            NodeDeleteOutcome::NotFound => 404,
            NodeDeleteOutcome::ExtractionRunning => 409,
        }
    }

    pub fn is_deleted(&self) -> bool {
        matches!(self, NodeDeleteOutcome::Deleted { .. })
    }
}

/// Delete one node by id — FULL DEATH (the `arg_` branch inside the DEL1
/// plan kills one argument's chains and spares its members). The
/// extraction gate refuses while ANY run is registered and never aborts
/// it (the run belongs to some session; its spend is outside this
/// deletion's blast radius); the gate is re-checked under the audit
/// lock so no merge can slip between the check and the rewrite.
/// parity: `deleteGraphNode` (`server/graph.ts:106-122`) +
/// `deleteNodeTraces` (`core/graph-deletion.ts:298-345`), spec 04 §2.15.
pub async fn delete_graph_node(app: &App, node_id: &str) -> Result<NodeDeleteOutcome, AppError> {
    if !app.extraction_statuses().is_empty() {
        return Ok(NodeDeleteOutcome::ExtractionRunning);
    }
    let _gate = app.inner.extraction.audit_gate.lock().await;
    if !app.extraction_statuses().is_empty() {
        return Ok(NodeDeleteOutcome::ExtractionRunning);
    }
    let graph = &app.inner.graph;
    let nodes = graph.read_nodes().map_err(store_err)?;
    let chains = graph.read_chains().map_err(store_err)?;
    let positions = graph.read_positions_typed();
    let Some(plan) = plan_delete_node_traces(&nodes, &chains, &positions, node_id) else {
        return Ok(NodeDeleteOutcome::NotFound);
    };
    graph.apply_rewrite_plan(&plan.rewrite).map_err(store_err)?;
    if let Some(positions) = &plan.positions {
        graph
            .write_positions_typed(positions, &now_iso())
            .map_err(store_err)?;
    }
    Ok(NodeDeleteOutcome::Deleted {
        stats: plan.stats,
        graph_revision: graph.revision(),
    })
}

// ─── source / folder deletion errors + parsing (DEL3) ───────────────────────

/// The refusal shape of the sources/folders DELETE routes. TS:
/// `SourceDeletionError` (`server/source-deletion.ts:10-12` — default
/// status 400, code `invalid_source_deletion`); the routes serialize
/// `{error: message, code}` at `status`. `job_ids` rides along from a
/// running-work blocker for the route layer's parity (TS's route drops
/// it; the service keeps it so a future mapping need not re-derive it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceDeletionError {
    pub status: u16,
    pub code: String,
    pub message: String,
    pub job_ids: Vec<String>,
}

impl SourceDeletionError {
    /// TS defaults: status 400, code `invalid_source_deletion`.
    pub fn new(message: impl Into<String>) -> Self {
        SourceDeletionError {
            status: 400,
            code: "invalid_source_deletion".to_string(),
            message: message.into(),
            job_ids: Vec::new(),
        }
    }

    fn shaped(message: impl Into<String>, status: u16, code: &str, job_ids: Vec<String>) -> Self {
        SourceDeletionError {
            status,
            code: code.to_string(),
            message: message.into(),
            job_ids,
        }
    }
}

impl std::fmt::Display for SourceDeletionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SourceDeletionError {}

fn source_err(message: impl Into<String>, status: u16, code: &str) -> SourceDeletionError {
    SourceDeletionError::shaped(message, status, code, Vec::new())
}

/// A store/directory failure escaping the service: TS propagates the
/// raw error and the route maps it to its 500 generic text; at this
/// seam it is status 500 / code `"error"` carrying the store's own
/// message (the route-level generic string lives in lh-http).
fn store_source_err(e: impl std::fmt::Display) -> SourceDeletionError {
    SourceDeletionError::shaped(e.to_string(), 500, "error", Vec::new())
}

fn app_source_err(e: AppError) -> SourceDeletionError {
    match e {
        AppError::Store(message) => store_source_err(message),
        other => store_source_err(other),
    }
}

fn read_directory(app: &App) -> Result<SourceDirectory, SourceDeletionError> {
    app.source_directory().map_err(store_source_err)
}

/// A parsed `DELETE /api/graph/sources` body. TS:
/// `SourceDeletionRequest` + `parseSourceDeletion`
/// (`server/source-deletion.ts:13-25`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceDeletionRequest {
    pub source_ids: Vec<String>,
    pub folder_ids: Vec<String>,
    pub delete_sessions: bool,
}

/// Parse the raw body exactly as TS, in TS order: object shape, then
/// the `deleteSessions` boolean (checked BEFORE the id arrays, so a
/// body failing both reports the boolean), then deduped
/// order-preserving id arrays, then the at-least-one check.
pub fn parse_source_deletion(raw: &Value) -> Result<SourceDeletionRequest, SourceDeletionError> {
    let Some(r) = raw.as_object() else {
        return Err(SourceDeletionError::new("Invalid source deletion request."));
    };
    let delete_sessions = match r.get("deleteSessions") {
        Some(Value::Bool(b)) => *b,
        _ => {
            return Err(SourceDeletionError::new(
                "Session deletion must be explicitly selected or declined.",
            ))
        }
    };
    let ids = |value: Option<&Value>| -> Result<Vec<String>, SourceDeletionError> {
        let invalid = || {
            SourceDeletionError::new("Source and folder IDs must be arrays of non-empty strings.")
        };
        let Some(Value::Array(items)) = value else {
            return Err(invalid());
        };
        let mut out: Vec<String> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        for item in items {
            match item {
                Value::String(s) if !s.is_empty() => {
                    if seen.insert(s.as_str()) {
                        out.push(s.clone());
                    }
                }
                _ => return Err(invalid()),
            }
        }
        Ok(out)
    };
    let source_ids = ids(r.get("sourceIds"))?;
    let folder_ids = ids(r.get("folderIds"))?;
    if source_ids.is_empty() && folder_ids.is_empty() {
        return Err(SourceDeletionError::new(
            "Select at least one source or folder.",
        ));
    }
    Ok(SourceDeletionRequest {
        source_ids,
        folder_ids,
        delete_sessions,
    })
}

// ─── idle chat-record deletion (DEL3 shared helper) ─────────────────────────

/// The outcome of [`delete_idle_chat_record`]: `Deleted`, or the refusal
/// the caller maps to its error shape. TS: the
/// `Extract<ChatDeleteOutcome, {ok:false}> | {ok:true}` return of
/// `deleteIdleChatRecord` (`server/chats.ts:161`), mirroring
/// [`ChatDeleteOutcome`]'s codes/messages/statuses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdleOutcome {
    Deleted,
    NotFound,
    TurnInFlight { job_ids: Vec<String> },
    JobsRunning { job_ids: Vec<String> },
    ExtractionWindingDown,
}

impl IdleOutcome {
    fn from_blocker(outcome: ChatDeleteOutcome) -> Self {
        match outcome {
            ChatDeleteOutcome::Deleted { .. } => IdleOutcome::Deleted,
            ChatDeleteOutcome::NotFound => IdleOutcome::NotFound,
            ChatDeleteOutcome::TurnInFlight { job_ids } => IdleOutcome::TurnInFlight { job_ids },
            ChatDeleteOutcome::JobsRunning { job_ids } => IdleOutcome::JobsRunning { job_ids },
            ChatDeleteOutcome::ExtractionWindingDown => IdleOutcome::ExtractionWindingDown,
        }
    }

    pub fn code(&self) -> Option<&'static str> {
        match self {
            IdleOutcome::Deleted => None,
            IdleOutcome::NotFound => Some("not_found"),
            IdleOutcome::TurnInFlight { .. } => Some("turn_in_flight"),
            IdleOutcome::JobsRunning { .. } => Some("jobs_running"),
            IdleOutcome::ExtractionWindingDown => Some("extraction_winding_down"),
        }
    }

    pub fn message(&self) -> Option<&'static str> {
        match self {
            IdleOutcome::Deleted => None,
            IdleOutcome::NotFound => Some("No such session"),
            IdleOutcome::TurnInFlight { .. } => {
                Some("A turn is running in this session — try again when it finishes")
            }
            IdleOutcome::JobsRunning { .. } => Some(
                "Background jobs are still running in this session — try again when they finish",
            ),
            IdleOutcome::ExtractionWindingDown => {
                Some("The session's extraction is still winding down — try again in a moment")
            }
        }
    }

    pub fn status(&self) -> u16 {
        match self {
            IdleOutcome::Deleted => 200,
            IdleOutcome::NotFound => 404,
            IdleOutcome::TurnInFlight { .. } | IdleOutcome::JobsRunning { .. } => 409,
            IdleOutcome::ExtractionWindingDown => 503,
        }
    }

    pub fn job_ids(&self) -> &[String] {
        match self {
            IdleOutcome::TurnInFlight { job_ids } | IdleOutcome::JobsRunning { job_ids } => job_ids,
            _ => &[],
        }
    }
}

/// Remove one session's remaining record after its traces are already
/// purged: existence → running-work gate → extraction-row refusal →
/// jobs + record + cleanups, then an honest still-exists check (the
/// store can swallow an unlink failure; TS throws
/// `"Could not remove the selected session record."`, `chats.ts:169`,
/// which the batch callers surface as their 500). Synchronous: the
/// caller holds the audit gate. parity: `deleteIdleChatRecord`
/// (`server/chats.ts:161-171`), spec 04 §2.15.
pub(crate) fn delete_idle_chat_record(app: &App, chat_id: &str) -> Result<IdleOutcome, AppError> {
    if !chat_exists(app, chat_id)? {
        return Ok(IdleOutcome::NotFound);
    }
    if let Some(blocker) = running_work_blocker(app, chat_id) {
        return Ok(IdleOutcome::from_blocker(blocker));
    }
    if extraction_pending(app, chat_id) {
        return Ok(IdleOutcome::ExtractionWindingDown);
    }
    finish_chat_record_deletion(app, chat_id);
    if chat_exists(app, chat_id)? {
        return Err(AppError::Store(
            "Could not remove the selected session record.".to_string(),
        ));
    }
    Ok(IdleOutcome::Deleted)
}

fn chat_outcome_source_error(outcome: &ChatDeleteOutcome) -> SourceDeletionError {
    let job_ids = match outcome {
        ChatDeleteOutcome::TurnInFlight { job_ids }
        | ChatDeleteOutcome::JobsRunning { job_ids } => job_ids.clone(),
        _ => Vec::new(),
    };
    SourceDeletionError::shaped(
        outcome.message().unwrap_or_default(),
        outcome.status(),
        outcome.code().unwrap_or("error"),
        job_ids,
    )
}

fn idle_outcome_source_error(outcome: &IdleOutcome) -> SourceDeletionError {
    SourceDeletionError::shaped(
        outcome.message().unwrap_or_default(),
        outcome.status(),
        outcome.code().unwrap_or("error"),
        outcome.job_ids().to_vec(),
    )
}

// ─── raw organization surgery (DEL3) ────────────────────────────────────────

fn org_has_folder(state: &SourceOrganization, id: &str) -> bool {
    state
        .0
        .get("folders")
        .and_then(Value::as_array)
        .is_some_and(|folders| {
            folders
                .iter()
                .any(|f| f.get("id").and_then(Value::as_str) == Some(id))
        })
}

fn org_remove_folder(state: &mut SourceOrganization, id: &str) {
    if let Some(folders) = state.0.get_mut("folders").and_then(Value::as_array_mut) {
        folders.retain(|f| f.get("id").and_then(Value::as_str) != Some(id));
    }
}

/// Rebuild the placements map keeping only entries `keep` accepts, in
/// file order (raw-map surgery: key order and unknown keys survive).
fn org_retain_placements(state: &mut SourceOrganization, keep: impl Fn(&str, &Value) -> bool) {
    let Some(map) = state.0.get_mut("placements").and_then(Value::as_object_mut) else {
        return;
    };
    let old = std::mem::take(map);
    for (id, placement) in old {
        if keep(&id, &placement) {
            map.insert(id, placement);
        }
    }
}

// ─── batch source deletion (DEL3) ───────────────────────────────────────────

/// The sources DELETE success payload: the fresh directory plus the
/// graph revision stamp. TS: `SourceDirectory & {graphRevision}`
/// (`server/source-deletion.ts:30`).
#[derive(Debug, Clone, PartialEq)]
pub struct SourceDirectoryPlusRevision {
    pub directory: SourceDirectory,
    pub graph_revision: f64,
}

/// Delete a selected batch: parse → directory read (organization
/// validated before any destructive write) → extraction gate (only
/// when a selected id resolves to a directory source; metadata-only
/// folder pruning proceeds during extraction) → running-work preflight
/// for opted-in session deletions → ONE delete-nodes trace purge for
/// the whole batch (kept chats lose coverage too, so their messages
/// can re-extract) → notes source records → per-target session-record
/// deletion when opted in → placement prune → bottom-up empty-folder
/// fixed point over the REQUESTED folders only → org write iff the
/// serialized document changed. Idempotent: missing entries are
/// harmless on retry. parity: `deleteSources`
/// (`server/source-deletion.ts:30-69`), spec 04 §2.15. The bounded-body
/// read is transport (lh-http); this service takes the parsed value.
pub async fn delete_sources(
    app: &App,
    raw: &Value,
) -> Result<SourceDirectoryPlusRevision, SourceDeletionError> {
    let request = parse_source_deletion(raw)?;
    let directory = read_directory(app)?;
    let requested: HashSet<&str> = request.source_ids.iter().map(|s| s.as_str()).collect();
    let targets: Vec<lh_store::source_organization::SourceEntry> = directory
        .sources
        .iter()
        .filter(|s| requested.contains(s.id.as_str()))
        .cloned()
        .collect();
    if !targets.is_empty() && !app.extraction_statuses().is_empty() {
        return Err(source_err(
            "An extraction is running — try again when the activity dock drains.",
            409,
            "extraction_running",
        ));
    }
    if request.delete_sessions {
        for entry in &targets {
            if entry.kind == SourceEntryKind::Chat {
                if let Some(blocker) = running_work_blocker(app, &entry.id) {
                    return Err(chat_outcome_source_error(&blocker));
                }
            }
        }
    }
    // One gated stretch for the destructive writes (the Rust stand-in
    // for TS's no-await atomicity): re-check the extraction gate under
    // the gate; no abort — the refused run keeps its spend.
    let _gate = app.inner.extraction.audit_gate.lock().await;
    if !targets.is_empty() && !app.extraction_statuses().is_empty() {
        return Err(source_err(
            "An extraction is running — try again when the activity dock drains.",
            409,
            "extraction_running",
        ));
    }
    // Per-target recheck under the gate: `extraction_pending` also
    // covers the single-flight claim, which precedes any registry
    // row — a target admitted between the outer check and the gate
    // must still refuse BEFORE its traces are purged.
    for entry in &targets {
        if entry.kind == SourceEntryKind::Chat && extraction_pending(app, &entry.id) {
            return Err(source_err(
                "An extraction is running — try again when the activity dock drains.",
                409,
                "extraction_running",
            ));
        }
    }
    let target_ids: HashSet<String> = targets.iter().map(|s| s.id.clone()).collect();
    purge_traces_for(app, &target_ids, ChatDeleteMode::DeleteNodes).map_err(app_source_err)?;
    let notes_ids: Vec<String> = targets
        .iter()
        .filter(|s| s.kind == SourceEntryKind::Notes)
        .map(|s| s.id.clone())
        .collect();
    app.inner
        .graph
        .delete_sources(&notes_ids)
        .map_err(store_source_err)?;
    // Requested ids that never resolved are already-gone entries:
    // their placements prune too (retry after a partial failure).
    let directory_ids: HashSet<String> = directory.sources.iter().map(|s| s.id.clone()).collect();
    let mut removed: HashSet<String> = request
        .source_ids
        .iter()
        .filter(|id| !directory_ids.contains(*id))
        .cloned()
        .collect();
    for entry in &targets {
        match entry.kind {
            SourceEntryKind::Chat if request.delete_sessions => {
                match delete_idle_chat_record(app, &entry.id) {
                    Ok(IdleOutcome::Deleted) => {
                        removed.insert(entry.id.clone());
                    }
                    Ok(outcome) => return Err(idle_outcome_source_error(&outcome)),
                    Err(e) => return Err(app_source_err(e)),
                }
            }
            SourceEntryKind::Chat => {}
            _ => {
                removed.insert(entry.id.clone());
            }
        }
    }
    let mut state = directory.organization.clone();
    org_retain_placements(&mut state, |id, _| !removed.contains(id));
    // Re-read AFTER the deletions: emptiness is judged on what remains.
    let remaining_dir = read_directory(app)?;
    let remaining: Vec<String> = remaining_dir.sources.iter().map(|s| s.id.clone()).collect();
    // Bottom-up fixed point over the requested folders only: remove
    // selected empty descendants, then their emptied ancestors.
    let mut changed = true;
    while changed {
        changed = false;
        for id in &request.folder_ids {
            if org_has_folder(&state, id) && folder_is_empty(&state, id, &remaining) {
                org_remove_folder(&mut state, id);
                org_retain_placements(&mut state, |_, p| {
                    p.get("folderId") != Some(&Value::String(id.clone()))
                });
                changed = true;
            }
        }
    }
    // TS compares JSON.stringify(state) to the original organization.
    let serialized =
        |org: &SourceOrganization| serde_json::to_string(&org.to_value()).unwrap_or_default();
    if serialized(&state) != serialized(&directory.organization) {
        app.inner
            .source_organization
            .write(&state)
            .map_err(store_source_err)?;
    }
    let fresh = read_directory(app)?;
    Ok(SourceDirectoryPlusRevision {
        directory: fresh,
        graph_revision: app.graph_revision(),
    })
}

// ─── folder deletion with sessions (DEL3) ───────────────────────────────────

/// The reviewed folder contents the client confirms against. TS:
/// `FolderDeletionScope` (`core/session-folders.ts:169-174`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderDeletionScope {
    pub parent_id: Option<String>,
    pub folder_ids: Vec<String>,
    pub chat_ids: Vec<String>,
    pub note_ids: Vec<String>,
}

/// The folder DELETE success payload. TS:
/// `SourceDirectory & {graphRevision, deletedChatIds}`
/// (`server/source-deletion.ts:116`); `deleted_chat_ids` is in scope
/// (sorted) order.
#[derive(Debug, Clone, PartialEq)]
pub struct FolderDeleteResult {
    pub directory: SourceDirectory,
    pub graph_revision: f64,
    pub deleted_chat_ids: Vec<String>,
}

/// Parse the route's `mode` query value. TS: the mode guard of
/// `deleteFolderWithSessions` (`server/source-deletion.ts:117`).
pub fn parse_chat_delete_mode(mode: &str) -> Result<ChatDeleteMode, SourceDeletionError> {
    match mode {
        "preserve-graph" => Ok(ChatDeleteMode::PreserveGraph),
        "delete-nodes" => Ok(ChatDeleteMode::DeleteNodes),
        _ => Err(source_err(
            "mode must be \"preserve-graph\" or \"delete-nodes\"",
            400,
            "bad_mode",
        )),
    }
}

/// Parse the reviewed scope from the request body: `parentId` must be
/// present (null or a non-empty string); each id array is sorted (NOT
/// deduped — a duplicated id simply never matches the recomputed
/// scope). parity: `parseFolderDeletionScope`
/// (`server/source-deletion.ts:71-81`).
pub fn parse_folder_deletion_scope(
    raw: &Value,
) -> Result<FolderDeletionScope, SourceDeletionError> {
    let invalid = || {
        source_err(
            "A folder deletion must include the reviewed scope.",
            400,
            "bad_folder_scope",
        )
    };
    let Some(r) = raw.as_object() else {
        return Err(invalid());
    };
    let parent_id = match r.get("parentId") {
        Some(Value::Null) => None,
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => return Err(invalid()),
    };
    let ids = |value: Option<&Value>| -> Result<Vec<String>, SourceDeletionError> {
        let Some(Value::Array(items)) = value else {
            return Err(invalid());
        };
        let mut out: Vec<String> = Vec::with_capacity(items.len());
        for item in items {
            match item {
                Value::String(s) if !s.is_empty() => out.push(s.clone()),
                _ => return Err(invalid()),
            }
        }
        out.sort();
        Ok(out)
    };
    Ok(FolderDeletionScope {
        parent_id,
        folder_ids: ids(r.get("folderIds"))?,
        chat_ids: ids(r.get("chatIds"))?,
        note_ids: ids(r.get("noteIds"))?,
    })
}

/// A folder plus every descendant folder, in BFS discovery order over
/// the folder list (cycle-safe). TS: `folderAndDescendants`
/// (`core/session-folders.ts:121-130`).
pub fn folder_and_descendants(organization: &SourceOrganization, id: &str) -> Vec<String> {
    let folders = organization.folders();
    let mut out: Vec<String> = vec![id.to_string()];
    let mut seen: HashSet<String> = out.iter().cloned().collect();
    let mut i = 0;
    while i < out.len() {
        let current = out[i].clone();
        for folder in &folders {
            if folder.parent_id.as_deref() == Some(current.as_str())
                && seen.insert(folder.id.clone())
            {
                out.push(folder.id.clone());
            }
        }
        i += 1;
    }
    out
}

/// The current contents of a folder: folder subtree (sorted), and the
/// chat/notes sources placed anywhere inside it (sorted; `missing`
/// provenance ghosts are excluded). `None` when the folder is gone.
/// parity: `folderDeletionScope` (`core/session-folders.ts:178-192`).
pub fn folder_deletion_scope(
    directory: &SourceDirectory,
    folder_id: &str,
) -> Option<FolderDeletionScope> {
    let folder = directory.organization.folder(folder_id)?;
    let mut folder_ids = folder_and_descendants(&directory.organization, folder_id);
    folder_ids.sort();
    let inside: HashSet<&str> = folder_ids.iter().map(|s| s.as_str()).collect();
    let mut chat_ids: Vec<String> = Vec::new();
    let mut note_ids: Vec<String> = Vec::new();
    for source in &directory.sources {
        let Some(placed) = directory
            .organization
            .placement_of(&source.id)
            .and_then(|p| p.folder_id)
        else {
            continue;
        };
        if !inside.contains(placed.as_str()) {
            continue;
        }
        match source.kind {
            SourceEntryKind::Chat => chat_ids.push(source.id.clone()),
            SourceEntryKind::Notes => note_ids.push(source.id.clone()),
            SourceEntryKind::Missing => {}
        }
    }
    chat_ids.sort();
    note_ids.sort();
    Some(FolderDeletionScope {
        parent_id: folder.parent_id,
        folder_ids,
        chat_ids,
        note_ids,
    })
}

/// The reviewed-scope guard: recompute and require exact equality
/// (parent + all three sorted id lists, order-sensitive). parity:
/// `requireFolderDeletionScope` (`server/source-deletion.ts:83-92`).
pub fn require_folder_deletion_scope(
    directory: &SourceDirectory,
    folder_id: &str,
    expected: &FolderDeletionScope,
) -> Result<FolderDeletionScope, SourceDeletionError> {
    let Some(actual) = folder_deletion_scope(directory, folder_id) else {
        return Err(source_err(
            "This folder no longer exists.",
            404,
            "not_found",
        ));
    };
    if actual != *expected {
        return Err(source_err(
            "The folder changed. Nothing was deleted. Open Delete again to review its current contents.",
            409,
            "folder_scope_changed",
        ));
    }
    Ok(actual)
}

/// The folder-scoped refusal naming its session: curly-quoted title
/// (`"Untitled"` fallback), winding-down at 503, everything else 409.
/// parity: `blockedIn` (`server/source-deletion.ts:94-101`).
pub fn blocked_in(title: Option<&str>, code: &str, error: &str) -> SourceDeletionError {
    let name = format!("“{}”", title.unwrap_or("Untitled"));
    let message = match code {
        "turn_in_flight" => {
            format!("A turn is running in {name} — try again when it finishes")
        }
        "jobs_running" => {
            format!("Background jobs are still running in {name} — try again when they finish")
        }
        "extraction_winding_down" => {
            format!("The extraction of {name} is still winding down — try again in a moment")
        }
        _ => error.to_string(),
    };
    let status = if code == "extraction_winding_down" {
        503
    } else {
        409
    };
    source_err(message, status, code)
}

/// A settle refusal: the session that blocked and its failure outcome
/// (the caller names it via [`blocked_in`]). TS: the return of
/// `settleChatsForDeletion` (`server/chats.ts:140-141`).
#[derive(Debug, Clone, PartialEq)]
pub struct BlockedIn {
    pub chat_id: String,
    pub failure: ChatDeleteOutcome,
}

/// Folder deletion's gates + extraction wind-down for several sessions
/// at once: the running-work sweep first (the first blocker in scope
/// order wins, nothing touched), then every listed session's
/// extraction is aborted and all are awaited off the registry under
/// ONE shared 10s deadline (50ms polls; a timeout names the first
/// still-winding session in registry order). The abort re-fires per
/// tick per delegated D-DEL-a (a run admitted after the first sweep
/// is caught on the next pass). parity: `settleChatsForDeletion`
/// (`server/chats.ts:140-157`).
pub async fn settle_chats_for_deletion(app: &App, chat_ids: &[String]) -> Result<(), BlockedIn> {
    for chat_id in chat_ids {
        if let Some(blocker) = running_work_blocker(app, chat_id) {
            return Err(BlockedIn {
                chat_id: chat_id.clone(),
                failure: blocker,
            });
        }
    }
    let ids: HashSet<&str> = chat_ids.iter().map(|s| s.as_str()).collect();
    for run in app.extraction_statuses() {
        if ids.contains(run.chat_id.as_str()) {
            app.abort_extraction(&run.chat_id);
        }
    }
    let deadline = Instant::now() + Duration::from_millis(WIND_DOWN_TIMEOUT_MS);
    loop {
        let Some(winding) = app
            .extraction_statuses()
            .into_iter()
            .find(|run| ids.contains(run.chat_id.as_str()))
        else {
            return Ok(());
        };
        if Instant::now() > deadline {
            return Err(BlockedIn {
                chat_id: winding.chat_id,
                failure: ChatDeleteOutcome::ExtractionWindingDown,
            });
        }
        app.abort_extraction(&winding.chat_id);
        tokio::time::sleep(Duration::from_millis(WIND_DOWN_POLL_MS)).await;
    }
}

/// Delete a folder, its subfolders and every session inside (practice
/// included); notes and other non-session placements inside move out
/// to the folder's parent, keeping name/extras and their graph
/// contribution. `mode` (validated by the caller via
/// [`parse_chat_delete_mode`]) applies to every session's traces.
/// Choreography: reviewed scope → settle (gates + wind-down) → ONE
/// gated sync block that re-requires the scope, re-checks every
/// target before any write, purges traces once, deletes the session
/// records, then rewrites the organization unconditionally. A failure
/// after the trace purge is honest partial progress (retry re-runs
/// idempotently; the record that cannot die surfaces its 500).
/// parity: `deleteFolderWithSessions` (`server/source-deletion.ts:116-157`),
/// spec 04 §2.15.
pub async fn delete_folder_with_sessions(
    app: &App,
    folder_id: &str,
    mode: ChatDeleteMode,
    raw_scope: &Value,
) -> Result<FolderDeleteResult, SourceDeletionError> {
    let expected = parse_folder_deletion_scope(raw_scope)?;
    let initial = read_directory(app)?;
    let before = require_folder_deletion_scope(&initial, folder_id, &expected)?;
    if let Err(blocked) = settle_chats_for_deletion(app, &before.chat_ids).await {
        let title = initial
            .sources
            .iter()
            .find(|s| s.id == blocked.chat_id)
            .and_then(|s| s.label.clone());
        return Err(blocked_in(
            title.as_deref(),
            blocked.failure.code().unwrap_or_default(),
            blocked.failure.message().unwrap_or_default(),
        ));
    }

    // THE SYNC BLOCK — the audit gate stands in for TS's no-await
    // stretch; nothing below awaits. Re-read and re-require: the
    // folder's contents may have changed during the wind-down.
    let _gate = app.inner.extraction.audit_gate.lock().await;
    let directory = read_directory(app)?;
    let targets = require_folder_deletion_scope(&directory, folder_id, &expected)?;
    let running: HashSet<String> = app
        .extraction_statuses()
        .into_iter()
        .map(|run| run.chat_id)
        .collect();
    let labels: HashMap<String, Option<String>> = directory
        .sources
        .iter()
        .map(|s| (s.id.clone(), s.label.clone()))
        .collect();
    for id in &targets.chat_ids {
        let title = labels.get(id).cloned().flatten();
        if let Some(blocker) = running_work_blocker(app, id) {
            return Err(blocked_in(
                title.as_deref(),
                blocker.code().unwrap_or_default(),
                blocker.message().unwrap_or_default(),
            ));
        }
        if running.contains(id) {
            return Err(blocked_in(title.as_deref(), "extraction_winding_down", ""));
        }
        // Per-target recheck under the gate (rows ∪ single-flight
        // claim, see `extraction_pending`): refuse as winding-down
        // BEFORE any trace purge if this chat's extraction is
        // pending in a form the registry rows do not yet show.
        if extraction_pending(app, id) {
            return Err(blocked_in(title.as_deref(), "extraction_winding_down", ""));
        }
    }
    let chat_set: HashSet<String> = targets.chat_ids.iter().cloned().collect();
    purge_traces_for(app, &chat_set, mode).map_err(app_source_err)?;
    for id in &targets.chat_ids {
        match delete_idle_chat_record(app, id) {
            Ok(IdleOutcome::Deleted) => {}
            Ok(outcome) => return Err(idle_outcome_source_error(&outcome)),
            Err(e) => return Err(app_source_err(e)),
        }
    }
    // Organization: the folders go; chats' placements go with them;
    // everything else placed inside moves to the top folder's parent
    // (raw-map surgery — name/extras and key order preserved).
    let folder_set: HashSet<String> = targets.folder_ids.iter().cloned().collect();
    let parent_value = match &targets.parent_id {
        Some(parent) => Value::String(parent.clone()),
        None => Value::Null,
    };
    let mut state = directory.organization.clone();
    if let Some(folders) = state.0.get_mut("folders").and_then(Value::as_array_mut) {
        folders.retain(
            |f| !matches!(f.get("id").and_then(Value::as_str), Some(id) if folder_set.contains(id)),
        );
    }
    if let Some(map) = state.0.get_mut("placements").and_then(Value::as_object_mut) {
        let old = std::mem::take(map);
        for (id, mut placement) in old {
            if chat_set.contains(&id) {
                continue;
            }
            let reparent = matches!(
                placement.get("folderId"),
                Some(Value::String(fid)) if folder_set.contains(fid)
            );
            if reparent {
                if let Some(object) = placement.as_object_mut() {
                    object.insert("folderId".to_string(), parent_value.clone());
                }
            }
            map.insert(id, placement);
        }
    }
    app.inner
        .source_organization
        .write(&state)
        .map_err(store_source_err)?;
    let fresh = read_directory(app)?;
    Ok(FolderDeleteResult {
        directory: fresh,
        graph_revision: app.graph_revision(),
        deleted_chat_ids: targets.chat_ids.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex as StdMutex};

    use lh_core::chat::ChatRecord;
    use lh_core::jobs::CreateJobInit;
    use serde_json::{json, Map};

    async fn test_app() -> (App, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let config = crate::app::AppConfig {
            data_dir: dir.path().join("data"),
            auth_file: dir.path().join("auth.json"),
            sidecar: lh_pi_client::SidecarConfig::discover(),
            faux_scripts: Some(Arc::new(StdMutex::new(std::collections::VecDeque::new()))),
            job_faux_scripts: Some(Arc::new(StdMutex::new(HashMap::new()))),
            enable_compaction: true,
            enable_extraction: true,
            prepare_stages: None,
        };
        (App::start(config).await.unwrap(), dir)
    }

    fn seed_chat(app: &App, id: &str) {
        let record = ChatRecord::new(
            id.into(),
            "Live chat".into(),
            "2026-01-01T00:00:00.000Z".into(),
        );
        app.inner.chats.save(&record).unwrap();
    }

    // parity: graph.test.ts:972-976 (turn gate) — the outcome carries
    // the exact TS code/message/status and an empty job list.
    #[tokio::test]
    async fn blocker_turn_in_flight_outcome_strings() {
        let (app, _dir) = test_app().await;
        seed_chat(&app, "chat_turn");
        app.inner.runtime.lock().unwrap().insert(
            "chat_turn".into(),
            crate::app::ChatRuntime {
                running: true,
                streaming: None,
                error: Some("stale failure".into()),
                run_id: Some("run_1".into()),
                turn_log: None,
                started_seq: 0,
            },
        );
        let outcome =
            crate::deletion::delete_chat_session(&app, "chat_turn", ChatDeleteMode::DeleteNodes)
                .await
                .unwrap();
        assert_eq!(outcome, ChatDeleteOutcome::TurnInFlight { job_ids: vec![] });
        assert_eq!(outcome.code(), Some("turn_in_flight"));
        assert_eq!(
            outcome.message(),
            Some("A turn is running in this session — try again when it finishes")
        );
        assert_eq!(outcome.status(), 409);
        // The refusal touches nothing.
        assert!(app.inner.chats.load("chat_turn").unwrap().is_some());
    }

    // parity: job-delivery-recovery.test.ts:299-319 — a computing
    // worker (running, no result) blocks; the same record with a saved
    // result and no live loop is legacy completed work and passes.
    #[tokio::test]
    async fn blocker_jobs_legacy_completed_law() {
        let (app, _dir) = test_app().await;
        seed_chat(&app, "chat_jobs");
        let job = app
            .inner
            .jobs
            .create_job(CreateJobInit {
                kind: "research".into(),
                chat_id: "chat_jobs".into(),
                tool_call_id: "call_1".into(),
                input: Some(json!({"question": "q?"})),
                activity: None,
                plugin: None,
            })
            .unwrap();
        let outcome = running_work_blocker(&app, "chat_jobs").unwrap();
        assert_eq!(
            outcome,
            ChatDeleteOutcome::JobsRunning {
                job_ids: vec![job.id().to_string()]
            }
        );
        assert_eq!(outcome.code(), Some("jobs_running"));
        assert_eq!(
            outcome.message(),
            Some("Background jobs are still running in this session — try again when they finish")
        );

        let mut patch = Map::new();
        patch.insert("result".into(), json!({"summary": "done"}));
        app.inner.jobs.update_job(job.id(), &patch).unwrap();
        assert_eq!(
            running_work_blocker(&app, "chat_jobs"),
            None,
            "legacy completed work never blocks"
        );
    }

    // parity: chats.ts:111-125 wind-down timeout -> retryable refusal.
    // A registry row that never clears (its cancel is never observed)
    // wedges the wait past the deadline.
    #[tokio::test]
    async fn wind_down_wedged_row_times_out() {
        let (app, _dir) = test_app().await;
        seed_chat(&app, "chat_wedge");
        app.inner
            .extraction
            .in_flight
            .lock()
            .unwrap()
            .insert("chat_wedge".into());
        app.inner.extraction.rows.lock().unwrap().insert(
            "chat_wedge".into(),
            crate::extraction::RunningExtraction {
                key: "chat_wedge".into(),
                chat_id: "chat_wedge".into(),
                kind: crate::extraction::ExtractionKind::Chat,
                label: None,
                part: None,
                phase: crate::extraction::ExtractionPhase::Extracting,
                started_at: 1,
                cancel: tokio_util::sync::CancellationToken::new(),
                run_id: StdMutex::new(None),
                usage: StdMutex::new(crate::extraction::RunningUsage::default()),
            },
        );
        let wedged = wind_down_extraction(
            &app,
            "chat_wedge",
            Duration::from_millis(150),
            Duration::from_millis(20),
        )
        .await;
        assert_eq!(wedged, Err(()), "a wedged run times out, never races");

        app.inner
            .extraction
            .rows
            .lock()
            .unwrap()
            .remove("chat_wedge");
        app.inner
            .extraction
            .in_flight
            .lock()
            .unwrap()
            .remove("chat_wedge");
        let clear = wind_down_extraction(
            &app,
            "chat_wedge",
            Duration::from_millis(150),
            Duration::from_millis(20),
        )
        .await;
        assert_eq!(clear, Ok(()));
    }
}
