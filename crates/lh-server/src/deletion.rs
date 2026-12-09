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

use std::collections::HashSet;
use std::time::{Duration, Instant};

use lh_core::graph_deletion::plan_delete_sources_traces;
use lh_core::ids::now_iso;

use crate::app::{App, AppError, AppEvent};

/// The two deletion modes and their stats, re-exported at the deletion
/// seam. TS: `ChatDeleteMode` / `ChatDeletionStats`
/// (`graph-deletion.ts:68,72-81`).
pub use lh_core::graph_deletion::{ChatDeleteMode, ChatDeletionStats};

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
    let graph = &app.inner.graph;
    let nodes = graph.read_nodes().map_err(store_err)?;
    let chains = graph.read_chains().map_err(store_err)?;
    let coverage = graph.read_coverage().map_err(store_err)?;
    let checkpoints = graph.read_checkpoints().map_err(store_err)?;
    let positions = graph.read_positions_typed();
    let ids: HashSet<String> = [chat_id.to_string()].into_iter().collect();
    let plan = plan_delete_sources_traces(
        &nodes,
        &chains,
        &coverage,
        &checkpoints,
        &positions,
        &ids,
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
