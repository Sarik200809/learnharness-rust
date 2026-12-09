//! Session deletion orchestration: gates, the legacy-completed-job
//! law, extraction wind-down, the audit-gated trace purge in both
//! modes, the side-stopper seam, and pending-delivery discard.
//! Parity: learnharness/tests/graph.test.ts:967-1002 (gates + sync
//! block), tests/job-delivery-recovery.test.ts:299-331 (legacy
//! completed passes, computing worker + live turn refuse, pending
//! deliveries discarded without a wake), src/server/chats.ts
//! `deleteChatSession`/`runningWorkBlocker` — spec 04 §2.15.
//! Temp data dirs + faux queues only; no network, no real keys.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use lh_core::chat::ChatRecord;
use lh_core::coverage::CoverageEntry;
use lh_core::graph::NotesSource;
use lh_core::graph::{GraphChain, GraphNode, Position, ProvenancePoint, SessionCheckpoint};
use lh_core::ids::now_iso;
use lh_core::jobs::{CreateJobInit, JobRecord};
use lh_pi_client::SidecarConfig;
use lh_pi_protocol::{FauxScript, FauxStep};
use lh_server::deletion::{
    folder_and_descendants, folder_deletion_scope, parse_folder_deletion_scope,
    parse_source_deletion, require_folder_deletion_scope, NodeDeleteOutcome,
};
use lh_server::jobs::{WakeRunner, WakeStatus};
use lh_server::*;
use serde_json::{json, Map, Value};

fn step(content: Vec<Value>) -> FauxScript {
    FauxScript {
        steps: vec![FauxStep {
            content,
            ..Default::default()
        }],
    }
}

async fn app_with(
    turn_scripts: Vec<FauxScript>,
    prepare_stages: Option<PrepareStages>,
) -> (App, tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let config = AppConfig {
        data_dir: data_dir.clone(),
        auth_file: dir.path().join("auth.json"),
        sidecar: SidecarConfig::discover(),
        faux_scripts: Some(Arc::new(Mutex::new(VecDeque::from(turn_scripts)))),
        job_faux_scripts: Some(Arc::new(Mutex::new(HashMap::new()))),
        enable_compaction: true,
        enable_extraction: true,
        prepare_stages,
    };
    (App::start(config).await.expect("start"), dir, data_dir)
}

fn seed_chat(data_dir: &Path, id: &str, messages: Vec<Value>) {
    let mut record = ChatRecord::new(id.to_string(), "Test session".into(), now_iso());
    *record.messages_mut() = messages;
    lh_store::ChatStore::new(data_dir).save(&record).unwrap();
}

fn user(id: &str, text: &str) -> Value {
    json!({"id": id, "role": "user", "content": text, "timestamp": 1})
}

fn teacher(id: &str, text: &str) -> Value {
    json!({"id": id, "role": "assistant", "content": [{"type": "text", "text": text}], "timestamp": 2})
}

fn graph(data_dir: &Path) -> lh_store::GraphStore {
    lh_store::GraphStore::new(data_dir)
}

fn patch(pairs: Vec<(&str, Value)>) -> Map<String, Value> {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    m
}

fn seed_job(data_dir: &Path, chat_id: &str, tool_call_id: &str) -> JobRecord {
    lh_store::JobStore::new(data_dir)
        .create_job(CreateJobInit {
            kind: "research".into(),
            chat_id: chat_id.into(),
            tool_call_id: tool_call_id.into(),
            input: Some(json!({"question": "q?"})),
            activity: None,
            plugin: None,
        })
        .unwrap()
}

fn update_job(data_dir: &Path, job_id: &str, patch: Map<String, Value>) {
    lh_store::JobStore::new(data_dir)
        .update_job(job_id, &patch)
        .unwrap()
        .expect("job exists");
}

fn point(chat_id: &str, message_id: &str) -> ProvenancePoint {
    ProvenancePoint {
        chat_id: chat_id.into(),
        message_id: message_id.into(),
        extra: Default::default(),
    }
}

fn chain(id: &str, premises: &[&str], conclusion: &str, prov: Vec<ProvenancePoint>) -> GraphChain {
    GraphChain {
        id: id.into(),
        premises: premises.iter().map(|p| p.to_string()).collect(),
        conclusion: conclusion.into(),
        created_at: "2026-01-01T00:00:00.000Z".into(),
        provenance: prov,
        extra: Default::default(),
    }
}

/// Two-session ledger scenario: A-only node, a shared node (A create +
/// B link), a B-only node, A's chain through the dead node, and a
/// shared chain asserted by both — plus coverage/checkpoint rows and
/// positions for both sessions. Deleting A (delete-nodes) must kill
/// exactly `n_a` + `arg_a` and strip A's provenance elsewhere.
fn seed_two_session_graph(data_dir: &Path) {
    let g = graph(data_dir);
    let node = |id: &str, name: &str, aliases: &[&str], prov: Vec<ProvenancePoint>| GraphNode {
        id: id.into(),
        name: name.into(),
        statement: format!("{name} statement."),
        aliases: aliases.iter().map(|a| a.to_string()).collect(),
        created_at: "2026-01-01T00:00:00.000Z".into(),
        provenance: prov,
        extra: Default::default(),
    };
    g.append_node(&node("n_a", "Alpha", &[], vec![point("chat_a", "ma1")]))
        .unwrap();
    g.append_node(&node(
        "n_shared",
        "Shared",
        &["shared alias"],
        vec![point("chat_a", "ma2")],
    ))
    .unwrap();
    g.append_node(&node(
        "n_shared",
        "Shared",
        &["b phrasing"],
        vec![point("chat_b", "mb1")],
    ))
    .unwrap();
    g.append_node(&node("n_b", "Beta", &[], vec![point("chat_b", "mb2")]))
        .unwrap();
    g.append_chain(&chain(
        "arg_a",
        &["n_a"],
        "n_shared",
        vec![point("chat_a", "")],
    ))
    .unwrap();
    g.append_chain(&chain(
        "arg_both",
        &["n_b"],
        "n_shared",
        vec![point("chat_a", ""), point("chat_b", "")],
    ))
    .unwrap();
    for chat in ["chat_a", "chat_b"] {
        g.append_coverage(&CoverageEntry {
            chat_id: chat.into(),
            fp: format!("fp_{chat}"),
            tokens: 10,
            folded_at: "2026-01-01T00:00:00.000Z".into(),
        })
        .unwrap();
        g.append_checkpoint(&SessionCheckpoint {
            chat_id: chat.into(),
            folded_at: "2026-01-01T00:00:00.000Z".into(),
            extra: Default::default(),
        })
        .unwrap();
    }
    g.write_positions_typed(
        &[
            ("n_a".to_string(), Position { x: 1.0, y: 1.0 }),
            ("arg_a".to_string(), Position { x: 2.0, y: 2.0 }),
            ("n_shared".to_string(), Position { x: 3.0, y: 3.0 }),
            ("arg_both".to_string(), Position { x: 4.0, y: 4.0 }),
            ("n_ghost".to_string(), Position { x: 5.0, y: 5.0 }),
        ],
        "2026-01-01T00:00:00.000Z",
    )
    .unwrap();
}

fn seed_two_chats(data_dir: &Path) {
    seed_chat(
        data_dir,
        "chat_a",
        vec![user("ua", "hi"), teacher("ta", "Alpha.")],
    );
    seed_chat(
        data_dir,
        "chat_b",
        vec![user("ub", "hi"), teacher("tb", "Beta.")],
    );
    seed_two_session_graph(data_dir);
}

async fn wait_until<F: Fn() -> bool>(what: &str, pred: F) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while std::time::Instant::now() < deadline {
        if pred() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("timed out waiting for {what}");
}

// parity: graph.test.ts:969,1001 — unknown chat, and a second delete
// after a successful one, are the same honest 404 outcome.
#[tokio::test]
async fn unknown_chat_and_second_delete_are_not_found() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    let outcome = app
        .delete_chat_session("chat_missing", ChatDeleteMode::DeleteNodes)
        .await
        .unwrap();
    assert_eq!(outcome, ChatDeleteOutcome::NotFound);
    assert_eq!(outcome.code(), Some("not_found"));
    assert_eq!(outcome.message(), Some("No such session"));
    assert_eq!(outcome.status(), 404);

    seed_chat(&data_dir, "chat_once", vec![]);
    let first = app
        .delete_chat_session("chat_once", ChatDeleteMode::PreserveGraph)
        .await
        .unwrap();
    assert!(first.is_deleted(), "got {first:?}");
    let second = app
        .delete_chat_session("chat_once", ChatDeleteMode::DeleteNodes)
        .await
        .unwrap();
    assert_eq!(second, ChatDeleteOutcome::NotFound);
}

// parity: job-delivery-recovery.test.ts:299-319 — a computing worker
// (running, no result, no live loop needed) blocks with its id; the
// same record once it carries a result is legacy completed work and
// the delete proceeds, taking the job record with it.
#[tokio::test]
async fn jobs_running_gate_then_legacy_completed_passes() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    seed_chat(&data_dir, "chat_owner", vec![]);
    let job = seed_job(&data_dir, "chat_owner", "call_compute");

    let blocked = app
        .delete_chat_session("chat_owner", ChatDeleteMode::PreserveGraph)
        .await
        .unwrap();
    assert_eq!(
        blocked,
        ChatDeleteOutcome::JobsRunning {
            job_ids: vec![job.id().to_string()]
        }
    );
    assert_eq!(blocked.code(), Some("jobs_running"));
    assert_eq!(
        blocked.message(),
        Some("Background jobs are still running in this session — try again when they finish")
    );
    assert_eq!(blocked.status(), 409);
    assert!(
        app.load_chat("chat_owner").is_ok(),
        "a refused delete touches nothing"
    );

    update_job(
        &data_dir,
        job.id(),
        patch(vec![("result", json!({"summary": "legacy"}))]),
    );
    let outcome = app
        .delete_chat_session("chat_owner", ChatDeleteMode::PreserveGraph)
        .await
        .unwrap();
    match &outcome {
        ChatDeleteOutcome::Deleted { jobs_removed, .. } => assert_eq!(*jobs_removed, 1),
        other => panic!("expected Deleted, got {other:?}"),
    }
    assert!(app.load_chat("chat_owner").is_err());
    assert!(lh_store::JobStore::new(&data_dir)
        .get_job(job.id())
        .is_none());
}

// parity: graph.test.ts:972-976 + job-delivery-recovery.test.ts:315-318
// — a live turn refuses with an empty job list. The claim lands
// synchronously inside `create_chat` before the turn task is polled
// (current-thread test runtime), so the gate read is deterministic.
#[tokio::test]
async fn turn_in_flight_gate() {
    let script = step(vec![json!({"type": "text", "text": "Teaching."})]);
    let (app, _dir, _data_dir) = app_with(vec![script], None).await;
    let chat = app
        .create_chat(false, "Teach me sums".into())
        .await
        .unwrap();

    let mut seen_running = app.is_running(&chat);
    if !seen_running {
        // Belt and braces on a loaded machine: poll briefly for the claim.
        for _ in 0..2000 {
            if app.is_running(&chat) {
                seen_running = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
    assert!(
        seen_running,
        "the faux turn should be in flight right after create"
    );

    let outcome = app
        .delete_chat_session(&chat, ChatDeleteMode::DeleteNodes)
        .await
        .unwrap();
    assert_eq!(outcome, ChatDeleteOutcome::TurnInFlight { job_ids: vec![] });
    assert_eq!(outcome.code(), Some("turn_in_flight"));
    assert_eq!(
        outcome.message(),
        Some("A turn is running in this session — try again when it finishes")
    );
    assert_eq!(outcome.status(), 409);
    assert!(
        app.load_chat(&chat).is_ok(),
        "a refused delete touches nothing"
    );

    // Cleanup: stop the turn and let it settle so the sidecar is quiet.
    let _ = app.abort(&chat).await;
    wait_until("turn settles after abort", || !app.is_running(&chat)).await;
}

// parity: graph.test.ts:986-999 — success in delete-nodes mode: exact
// stats, the terminal job rides along, the chat record dies, the
// graph revision moves, and B's contributions survive stripped of A.
#[tokio::test]
async fn delete_nodes_purges_traces_and_keeps_survivors() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    seed_two_chats(&data_dir);
    let job = seed_job(&data_dir, "chat_a", "call_done");
    update_job(&data_dir, job.id(), patch(vec![("status", json!("done"))]));

    let outcome = app
        .delete_chat_session("chat_a", ChatDeleteMode::DeleteNodes)
        .await
        .unwrap();
    match &outcome {
        ChatDeleteOutcome::Deleted {
            mode,
            stats,
            jobs_removed,
            graph_revision,
        } => {
            assert_eq!(*mode, ChatDeleteMode::DeleteNodes);
            assert_eq!(
                *stats,
                ChatDeletionStats {
                    nodes_removed: 1,
                    chains_removed: 1,
                    coverage_removed: 1,
                    checkpoints_removed: 1,
                }
            );
            assert_eq!(*jobs_removed, 1);
            assert!(*graph_revision > 0.0, "the version stamp moved");
        }
        other => panic!("expected Deleted, got {other:?}"),
    }

    assert!(app.load_chat("chat_a").is_err(), "the chat record is gone");
    assert!(!data_dir.join("chats/chat_a.json").exists());
    assert!(lh_store::JobStore::new(&data_dir)
        .get_job(job.id())
        .is_none());
    assert!(
        app.load_chat("chat_b").is_ok(),
        "the other session is untouched"
    );

    let g = graph(&data_dir);
    let nodes = g.read_nodes().unwrap();
    // n_a died entirely; n_shared's A-create line kept identity with
    // aliases+provenance stripped; B's link line and n_b untouched.
    assert!(
        nodes.iter().all(|n| n.id != "n_a"),
        "dead node lines die: {nodes:?}"
    );
    let shared: Vec<&GraphNode> = nodes.iter().filter(|n| n.id == "n_shared").collect();
    assert_eq!(shared.len(), 2);
    assert_eq!(shared[0].name, "Shared");
    assert!(
        shared[0].aliases.is_empty(),
        "the deleted session's phrasings die"
    );
    assert!(shared[0].provenance.is_empty());
    assert_eq!(shared[1].provenance, vec![point("chat_b", "mb1")]);

    let chains = g.read_chains().unwrap();
    assert_eq!(chains.len(), 1, "arg_a died with its member: {chains:?}");
    assert_eq!(chains[0].id, "arg_both");
    assert_eq!(chains[0].provenance, vec![point("chat_b", "")]);

    let coverage = g.read_coverage().unwrap();
    assert_eq!(coverage.len(), 1);
    assert_eq!(coverage[0].chat_id, "chat_b");
    let checkpoints = g.read_checkpoints().unwrap();
    assert_eq!(checkpoints.len(), 1);
    assert_eq!(checkpoints[0].chat_id, "chat_b");

    let positions: Vec<String> = g
        .read_positions_typed()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(
        positions,
        vec![
            "n_shared".to_string(),
            "arg_both".to_string(),
            "n_ghost".to_string()
        ],
        "dead node/chain positions pruned, survivors + unknown ids kept"
    );
    assert!(g.revision() > 0.0);
}

// parity: graph-deletion.ts:118-123 (preserve-graph) — nodes and
// chains stay byte-identical; only coverage/checkpoint rows die.
#[tokio::test]
async fn preserve_graph_keeps_nodes_and_chains_bytes() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    seed_two_chats(&data_dir);
    let nodes_before = std::fs::read(data_dir.join("graph/nodes.jsonl")).unwrap();
    let chains_before = std::fs::read(data_dir.join("graph/chains.jsonl")).unwrap();

    let outcome = app
        .delete_chat_session("chat_a", ChatDeleteMode::PreserveGraph)
        .await
        .unwrap();
    match &outcome {
        ChatDeleteOutcome::Deleted { stats, .. } => {
            assert_eq!(
                *stats,
                ChatDeletionStats {
                    nodes_removed: 0,
                    chains_removed: 0,
                    coverage_removed: 1,
                    checkpoints_removed: 1,
                }
            );
        }
        other => panic!("expected Deleted, got {other:?}"),
    }
    assert_eq!(
        std::fs::read(data_dir.join("graph/nodes.jsonl")).unwrap(),
        nodes_before
    );
    assert_eq!(
        std::fs::read(data_dir.join("graph/chains.jsonl")).unwrap(),
        chains_before
    );
    assert!(app.load_chat("chat_a").is_err());
    assert!(app.load_chat("chat_b").is_ok());
    let g = graph(&data_dir);
    assert!(g
        .read_coverage()
        .unwrap()
        .iter()
        .all(|r| r.chat_id == "chat_b"));
    assert!(g
        .read_checkpoints()
        .unwrap()
        .iter()
        .all(|r| r.chat_id == "chat_b"));
}

/// Records every stop call with whether the chat file still existed at
/// call time (TS order: the record dies before `stopAll` runs).
struct RecordingStopper {
    calls: Arc<Mutex<Vec<(String, bool)>>>,
    data_dir: PathBuf,
}

impl SideChatStopper for RecordingStopper {
    fn stop_all(&self, chat_id: &str) {
        let exists = self.data_dir.join(format!("chats/{chat_id}.json")).exists();
        self.calls
            .lock()
            .unwrap()
            .push((chat_id.to_string(), exists));
    }
}

// parity: chats.ts:187 — the stopper seam fires on success only,
// after the record delete; gate refusals never reach it.
#[tokio::test]
async fn side_stopper_called_on_success_after_record_gone_only() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    seed_chat(&data_dir, "chat_side", vec![]);
    let calls = Arc::new(Mutex::new(Vec::new()));
    app.set_side_stopper(Arc::new(RecordingStopper {
        calls: calls.clone(),
        data_dir: data_dir.clone(),
    }));

    let job = seed_job(&data_dir, "chat_side", "call_block");
    let blocked = app
        .delete_chat_session("chat_side", ChatDeleteMode::PreserveGraph)
        .await
        .unwrap();
    assert!(matches!(blocked, ChatDeleteOutcome::JobsRunning { .. }));
    assert!(
        calls.lock().unwrap().is_empty(),
        "no stop on a gate refusal"
    );

    update_job(&data_dir, job.id(), patch(vec![("status", json!("done"))]));
    let outcome = app
        .delete_chat_session("chat_side", ChatDeleteMode::PreserveGraph)
        .await
        .unwrap();
    assert!(outcome.is_deleted(), "got {outcome:?}");
    assert_eq!(
        *calls.lock().unwrap(),
        vec![("chat_side".to_string(), false)],
        "stopAll runs once, after the record is gone"
    );
}

/// Counting wake runner: proves a deletion never wakes a turn.
struct CountingWakeRunner {
    wakes: Arc<AtomicUsize>,
}

#[async_trait]
impl WakeRunner for CountingWakeRunner {
    async fn run_wake(&self, _app: App, _chat_id: &str, _steers: Vec<Value>) -> WakeStatus {
        self.wakes.fetch_add(1, Ordering::SeqCst);
        WakeStatus::Accepted
    }
}

// parity: job-delivery-recovery.test.ts:321-331 — deleting a session
// with a pending delivery discards the obligation: the job record and
// the chat die, and no wake turn ever starts. (The gate read here is
// the job store's, so the delete itself never triggers the recovery
// poll that would restore-and-pump the delivery.)
#[tokio::test]
async fn delete_discards_pending_delivery_without_wake() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    seed_chat(&data_dir, "chat_pending", vec![]);
    let wakes = Arc::new(AtomicUsize::new(0));
    app.set_wake_runner(Some(Arc::new(CountingWakeRunner {
        wakes: wakes.clone(),
    })));

    let job = seed_job(&data_dir, "chat_pending", "call_pending");
    update_job(
        &data_dir,
        job.id(),
        patch(vec![
            ("status", json!("done")),
            ("result", json!({"summary": "ready"})),
            ("delivery", json!({"kind": "result", "status": "pending"})),
        ]),
    );

    let outcome = app
        .delete_chat_session("chat_pending", ChatDeleteMode::PreserveGraph)
        .await
        .unwrap();
    assert!(outcome.is_deleted(), "got {outcome:?}");
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(
        wakes.load(Ordering::SeqCst),
        0,
        "deletion never wakes a deleted chat"
    );
    assert!(app.load_chat("chat_pending").is_err());
    assert!(lh_store::JobStore::new(&data_dir)
        .get_job(job.id())
        .is_none());
}

// parity: chats.ts:111-125 — a live extraction run for the chat is
// aborted and awaited off the registry before the purge. The Rust
// prepare seam selects on the row's cancel token, so the deleter's
// abort alone winds admission down (Cancelled; rows + claim clear).
#[tokio::test]
async fn extraction_wind_down_aborts_and_delete_proceeds() {
    let prepare: PrepareStages = Arc::new(|| {
        Box::pin(async move {
            std::future::pending::<Result<(), lh_server::extraction::Aborted>>().await
        })
            as Pin<Box<dyn Future<Output = Result<(), lh_server::extraction::Aborted>> + Send>>
    });
    let (app, _dir, data_dir) = app_with(vec![], Some(prepare)).await;
    seed_chat(
        &data_dir,
        "chat_wind",
        vec![
            user("u1", "teach"),
            teacher("t1", "Alpha is the foundation."),
        ],
    );
    graph(&data_dir)
        .append_coverage(&CoverageEntry {
            chat_id: "chat_wind".into(),
            fp: "fp_wind".into(),
            tokens: 3,
            folded_at: "2026-01-01T00:00:00.000Z".into(),
        })
        .unwrap();

    let app2 = app.clone();
    let extraction = tokio::spawn(async move { app2.start_extraction("chat_wind").await });
    wait_until("queued extraction row", || {
        app.extraction_statuses()
            .iter()
            .any(|r| r.chat_id == "chat_wind")
    })
    .await;

    // The delete aborts the run and awaits its exit before purging:
    // admission settles Cancelled (never Started), so nothing merges
    // and the purge below sees a quiet registry.
    let outcome = app
        .delete_chat_session("chat_wind", ChatDeleteMode::DeleteNodes)
        .await
        .unwrap();
    assert!(outcome.is_deleted(), "got {outcome:?}");
    let admitted = extraction.await.unwrap().expect("admission settles");
    assert!(
        matches!(admitted, StartOutcome::Cancelled),
        "admission must settle cancelled, not started"
    );
    assert!(app.extraction_statuses().is_empty());
    assert!(app.load_chat("chat_wind").is_err());
    assert!(
        graph(&data_dir).read_coverage().unwrap().is_empty(),
        "the purge removed the coverage row after the wind-down"
    );
}

// Legacy sync wrapper: the pre-DEL2 `delete_chat` signature keeps
// working for its existing callers (lh-app bridge, in-crate tests) as
// preserve-graph, with the same gates mapped to Busy/NotFound.
#[tokio::test]
async fn legacy_sync_delete_chat_wrapper() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    seed_chat(&data_dir, "chat_legacy", vec![]);
    seed_two_session_graph(&data_dir);

    app.delete_chat("chat_legacy").expect("sync delete works");
    assert!(app.load_chat("chat_legacy").is_err());
    // Preserve-graph default: the seeded nodes survive.
    assert!(!graph(&data_dir).read_nodes().unwrap().is_empty());

    let err = app.delete_chat("chat_legacy").unwrap_err();
    assert!(matches!(err, AppError::NotFound), "got {err:?}");

    // A computing job refuses Busy on the sync path too.
    seed_chat(&data_dir, "chat_busy", vec![]);
    let _job = seed_job(&data_dir, "chat_busy", "call_busy");
    let err = app.delete_chat("chat_busy").unwrap_err();
    assert!(matches!(err, AppError::Busy), "got {err:?}");
    assert!(app.load_chat("chat_busy").is_ok());
}

// ─── DEL3: single-node deletion ─────────────────────────────────────────────

fn seed_node(data_dir: &Path, id: &str, sources: &[&str], aliases: &[&str]) {
    graph(data_dir)
        .append_node(&GraphNode {
            id: id.into(),
            name: id.into(),
            statement: format!("{id} statement"),
            aliases: aliases.iter().map(|a| a.to_string()).collect(),
            created_at: "2026-10-30".into(),
            provenance: sources.iter().map(|s| point(s, "m")).collect(),
            extra: Default::default(),
        })
        .unwrap();
}

fn position_ids(data_dir: &Path) -> Vec<String> {
    let mut ids: Vec<String> = graph(data_dir)
        .read_positions_typed()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    ids.sort();
    ids
}

// parity: graph.ts:106-122 — unknown node and unknown argument are the
// same honest 404 outcome; an arg_ death kills only the argument's
// chains and spares its member propositions (graph-deletion.ts:304-314).
#[tokio::test]
async fn node_unknown_404_and_arg_death_spares_members() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    for id in ["n_missing", "arg_missing"] {
        let outcome = app.delete_graph_node(id).await.unwrap();
        assert_eq!(outcome, NodeDeleteOutcome::NotFound, "{id}");
        assert_eq!(outcome.code(), Some("not_found"));
        assert_eq!(outcome.message(), Some("No such node"));
        assert_eq!(outcome.status(), 404);
    }

    seed_node(&data_dir, "n1", &["chat_a"], &[]);
    seed_node(&data_dir, "n2", &["chat_a"], &[]);
    let g = graph(&data_dir);
    g.append_chain(&chain("arg_dead", &["n1"], "n2", vec![point("chat_a", "")]))
        .unwrap();
    g.append_chain(&chain("arg_keep", &["n1"], "n2", vec![point("chat_a", "")]))
        .unwrap();
    g.write_positions_typed(
        &[
            ("arg_dead".into(), Position { x: 1.0, y: 1.0 }),
            ("arg_keep".into(), Position { x: 2.0, y: 2.0 }),
            ("n1".into(), Position { x: 3.0, y: 3.0 }),
            ("n2".into(), Position { x: 4.0, y: 4.0 }),
        ],
        "2026-10-30",
    )
    .unwrap();

    let outcome = app.delete_graph_node("arg_dead").await.unwrap();
    match &outcome {
        NodeDeleteOutcome::Deleted {
            stats,
            graph_revision,
        } => {
            assert_eq!(stats.chains_removed, 1);
            assert!(*graph_revision > 0.0);
        }
        other => panic!("expected Deleted, got {other:?}"),
    }
    let chains: Vec<String> = g.read_chains().unwrap().into_iter().map(|c| c.id).collect();
    assert_eq!(chains, vec!["arg_keep".to_string()]);
    let nodes: Vec<String> = g.read_nodes().unwrap().into_iter().map(|n| n.id).collect();
    assert_eq!(
        nodes,
        vec!["n1".to_string(), "n2".to_string()],
        "members survive"
    );
    assert_eq!(
        position_ids(&data_dir),
        vec!["arg_keep".to_string(), "n1".to_string(), "n2".to_string()],
        "only the dead argument's resting spot is pruned"
    );

    // Idempotent in outcome: the dead argument is now unknown.
    assert_eq!(
        app.delete_graph_node("arg_dead").await.unwrap(),
        NodeDeleteOutcome::NotFound
    );
}

// parity: graph-deletion.ts:319-345 — full death takes every chain
// referencing the node (premise or conclusion) and prunes the node +
// dead chains' positions; unrelated nodes/chains stay untouched.
#[tokio::test]
async fn node_full_death_cascades_chains_and_positions() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    seed_node(&data_dir, "n_dead", &["chat_a"], &[]);
    seed_node(&data_dir, "n_keep", &["chat_b"], &[]);
    seed_node(&data_dir, "n_other", &["chat_b"], &[]);
    let g = graph(&data_dir);
    g.append_chain(&chain(
        "arg_1",
        &["n_dead"],
        "n_keep",
        vec![point("chat_a", "")],
    ))
    .unwrap();
    g.append_chain(&chain(
        "arg_2",
        &["n_keep"],
        "n_dead",
        vec![point("chat_b", "")],
    ))
    .unwrap();
    g.append_chain(&chain(
        "arg_3",
        &["n_keep"],
        "n_other",
        vec![point("chat_b", "")],
    ))
    .unwrap();
    g.write_positions_typed(
        &[
            ("n_dead".into(), Position { x: 1.0, y: 1.0 }),
            ("arg_1".into(), Position { x: 1.0, y: 1.0 }),
            ("arg_2".into(), Position { x: 1.0, y: 1.0 }),
            ("arg_3".into(), Position { x: 1.0, y: 1.0 }),
            ("n_keep".into(), Position { x: 1.0, y: 1.0 }),
            ("n_other".into(), Position { x: 1.0, y: 1.0 }),
        ],
        "2026-10-30",
    )
    .unwrap();

    let outcome = app.delete_graph_node("n_dead").await.unwrap();
    match &outcome {
        NodeDeleteOutcome::Deleted { stats, .. } => assert_eq!(stats.chains_removed, 2),
        other => panic!("expected Deleted, got {other:?}"),
    }
    let nodes: Vec<String> = g.read_nodes().unwrap().into_iter().map(|n| n.id).collect();
    assert_eq!(nodes, vec!["n_keep".to_string(), "n_other".to_string()]);
    let chains: Vec<String> = g.read_chains().unwrap().into_iter().map(|c| c.id).collect();
    assert_eq!(chains, vec!["arg_3".to_string()]);
    assert_eq!(
        position_ids(&data_dir),
        vec![
            "arg_3".to_string(),
            "n_keep".to_string(),
            "n_other".to_string()
        ]
    );
    // The dead node's blast radius is node-scoped: foreign provenance
    // on surviving nodes is untouched.
    let keep = g
        .read_nodes()
        .unwrap()
        .into_iter()
        .find(|n| n.id == "n_keep")
        .unwrap();
    assert_eq!(keep.provenance, vec![point("chat_b", "m")]);
}

// parity: graph-deletion.ts:323-329 — a node no chain references
// rewrites only the nodes ledger; the chains file is byte-identical.
#[tokio::test]
async fn node_solo_death_leaves_chains_file_untouched() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    seed_node(&data_dir, "n_solo", &["chat_a"], &[]);
    seed_node(&data_dir, "n_keep", &["chat_b"], &[]);
    seed_node(&data_dir, "n_other", &["chat_b"], &[]);
    graph(&data_dir)
        .append_chain(&chain(
            "arg_keep",
            &["n_keep"],
            "n_other",
            vec![point("chat_b", "")],
        ))
        .unwrap();
    let chains_before = std::fs::read(data_dir.join("graph/chains.jsonl")).unwrap();

    let outcome = app.delete_graph_node("n_solo").await.unwrap();
    match &outcome {
        NodeDeleteOutcome::Deleted { stats, .. } => assert_eq!(stats.chains_removed, 0),
        other => panic!("expected Deleted, got {other:?}"),
    }
    assert_eq!(
        std::fs::read(data_dir.join("graph/chains.jsonl")).unwrap(),
        chains_before,
        "no chain referenced the solo node: its ledger keeps its mtime/bytes"
    );
    let nodes: Vec<String> = graph(&data_dir)
        .read_nodes()
        .unwrap()
        .into_iter()
        .map(|n| n.id)
        .collect();
    assert_eq!(nodes, vec!["n_keep".to_string(), "n_other".to_string()]);
}

/// A prepare seam that never resolves (admission holds a queued row
/// until its cancel fires) — the extraction-tests blocking pattern.
fn blocking_prepare() -> PrepareStages {
    Arc::new(|| {
        Box::pin(async move {
            std::future::pending::<Result<(), lh_server::extraction::Aborted>>().await
        })
            as Pin<Box<dyn Future<Output = Result<(), lh_server::extraction::Aborted>> + Send>>
    })
}

async fn start_blocked_extraction(
    app: &App,
    chat_id: &str,
) -> tokio::task::JoinHandle<Result<StartOutcome, AdmissionError>> {
    let app2 = app.clone();
    let owned = chat_id.to_string();
    let handle = tokio::spawn(async move { app2.start_extraction(&owned).await });
    wait_until("queued extraction row", || {
        app.extraction_statuses()
            .iter()
            .any(|r| r.chat_id == chat_id)
    })
    .await;
    handle
}

async fn stop_blocked_extraction(
    app: &App,
    chat_id: &str,
    handle: tokio::task::JoinHandle<Result<StartOutcome, AdmissionError>>,
) {
    app.abort_extraction(chat_id);
    let _ = handle.await;
}

// parity: graph.ts:107-114 — ANY registered extraction refuses the
// node deletion (409, exact wording) WITHOUT aborting the run; the
// ledgers are untouched.
#[tokio::test]
async fn node_extraction_gate_refuses_without_abort() {
    let (app, _dir, data_dir) = app_with(vec![], Some(blocking_prepare())).await;
    seed_chat(
        &data_dir,
        "chat_gate",
        vec![
            user("u1", "teach"),
            teacher("t1", "Alpha is the foundation."),
        ],
    );
    seed_node(&data_dir, "n_gate", &["chat_gate"], &[]);
    let nodes_before = std::fs::read(data_dir.join("graph/nodes.jsonl")).unwrap();

    let handle = start_blocked_extraction(&app, "chat_gate").await;
    let outcome = app.delete_graph_node("n_gate").await.unwrap();
    assert_eq!(outcome, NodeDeleteOutcome::ExtractionRunning);
    assert_eq!(outcome.code(), Some("extraction_running"));
    assert_eq!(
        outcome.message(),
        Some("An extraction is running — try again when it finishes")
    );
    assert_eq!(outcome.status(), 409);
    assert_eq!(
        std::fs::read(data_dir.join("graph/nodes.jsonl")).unwrap(),
        nodes_before,
        "the gate refuses before any write"
    );
    assert!(
        app.extraction_statuses()
            .iter()
            .any(|r| r.chat_id == "chat_gate"),
        "the run is NOT aborted by a node deletion"
    );
    stop_blocked_extraction(&app, "chat_gate", handle).await;
    assert!(app.extraction_statuses().is_empty());
}

// ─── DEL3: batch source deletion ────────────────────────────────────────────

fn book(data_dir: &Path, id: &str) {
    graph(data_dir)
        .upsert_source(&NotesSource {
            id: id.into(),
            file_path: format!("{id}.md"),
            imported_at: "2026-10-30".into(),
            ..Default::default()
        })
        .unwrap();
}

fn folder_json(id: &str, parent: Option<&str>) -> Value {
    json!({"id": id, "name": id, "parentId": parent, "createdAt": "now"})
}

fn write_org(data_dir: &Path, folders: Vec<Value>, placements: Value) {
    let value = json!({"version": 1, "folders": folders, "placements": placements});
    let org = lh_store::source_organization::parse_source_organization(&value).unwrap();
    lh_store::SourceOrganizationStore::new(data_dir)
        .write(&org)
        .unwrap();
}

/// The TS tests' outer/inner/empty tree.
fn seed_folders(data_dir: &Path, placements: Value) {
    write_org(
        data_dir,
        vec![
            folder_json("outer", None),
            folder_json("inner", Some("outer")),
            folder_json("empty", Some("outer")),
        ],
        placements,
    );
}

fn org_folder_ids(app: &App) -> Vec<String> {
    app.source_directory()
        .unwrap()
        .organization
        .folders()
        .iter()
        .map(|f| f.id.clone())
        .collect()
}

fn placement_folder(app: &App, id: &str) -> Option<Option<String>> {
    app.source_directory()
        .unwrap()
        .organization
        .placement_of(id)
        .map(|p| p.folder_id)
}

fn seed_practice(data_dir: &Path, id: &str) {
    seed_chat(data_dir, id, vec![]);
    let store = lh_store::ChatStore::new(data_dir);
    let mut record = store.load(id).unwrap().unwrap();
    record.0.insert("kind".into(), json!("practice"));
    store.save(&record).unwrap();
}

// parity: source-deletion.ts:14-25 — the parse table, exact messages
// and the default 400/invalid_source_deletion shape; the boolean check
// precedes the id arrays; ids dedupe order-preserved.
#[test]
fn source_parse_errors_table() {
    let ids_msg = "Source and folder IDs must be arrays of non-empty strings.";
    let bool_msg = "Session deletion must be explicitly selected or declined.";
    let cases: Vec<(Value, &str)> = vec![
        (json!(null), "Invalid source deletion request."),
        (json!([]), "Invalid source deletion request."),
        (json!("x"), "Invalid source deletion request."),
        (json!({"sourceIds": ["a"], "folderIds": []}), bool_msg),
        (
            json!({"sourceIds": ["a"], "folderIds": [], "deleteSessions": "yes"}),
            bool_msg,
        ),
        // Precedence: bad ids AND missing boolean -> the boolean error.
        (json!({"sourceIds": [3], "folderIds": []}), bool_msg),
        (
            json!({"sourceIds": [3], "folderIds": [], "deleteSessions": false}),
            ids_msg,
        ),
        (
            json!({"sourceIds": [""], "folderIds": [], "deleteSessions": false}),
            ids_msg,
        ),
        (json!({"folderIds": [], "deleteSessions": false}), ids_msg),
        (
            json!({"sourceIds": [], "folderIds": [], "deleteSessions": false}),
            "Select at least one source or folder.",
        ),
    ];
    for (raw, expected) in cases {
        let err = parse_source_deletion(&raw).unwrap_err();
        assert_eq!(err.status, 400, "{raw}");
        assert_eq!(err.code, "invalid_source_deletion", "{raw}");
        assert_eq!(err.message, expected, "{raw}");
    }

    let ok = parse_source_deletion(
        &json!({"sourceIds": ["b", "a", "b"], "folderIds": ["f", "f"], "deleteSessions": true}),
    )
    .unwrap();
    assert_eq!(ok.source_ids, vec!["b".to_string(), "a".to_string()]);
    assert_eq!(ok.folder_ids, vec!["f".to_string()]);
    assert!(ok.delete_sessions);
}

// parity: source-deletion-route.test.ts:31-39 — a zero-proposition
// import and its nested empty containers go; the original file is
// untouched; a retry is idempotent.
#[tokio::test]
async fn source_zero_prop_import_prunes_nested_empty_folders() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    book(&data_dir, "zero");
    seed_folders(&data_dir, json!({"zero": {"folderId": "inner"}}));
    let original = data_dir.join("zero.md");
    std::fs::write(&original, "original bytes").unwrap();

    let raw = json!({"sourceIds": ["zero"], "folderIds": ["outer", "inner", "empty"], "deleteSessions": false});
    let result = app.delete_sources(&raw).await.unwrap();
    assert!(result.directory.sources.is_empty());
    assert!(result.directory.organization.folders().is_empty());
    assert!(result.directory.organization.placements().is_empty());
    assert_eq!(
        std::fs::read_to_string(&original).unwrap(),
        "original bytes"
    );

    let retry = app.delete_sources(&raw).await.unwrap();
    assert!(retry.directory.sources.is_empty(), "retry is idempotent");
}

// parity: source-deletion-route.test.ts:40-63 — only the selected
// source's contributions purge; shared identity survives with the
// deleted session's phrasings stripped, foreign aliases stay, and
// unrelated provenance-free legacy nodes are outside the blast radius.
#[tokio::test]
async fn source_shared_purge_keeps_foreign_contributions() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    book(&data_dir, "a");
    book(&data_dir, "b");
    seed_node(&data_dir, "shared", &["a"], &["a phrasing"]);
    seed_node(&data_dir, "shared", &["b"], &["b phrasing"]);
    seed_node(&data_dir, "unique", &["a"], &[]);
    seed_node(&data_dir, "legacy", &[], &[]);
    seed_node(&data_dir, "b_only", &["b"], &[]);
    let g = graph(&data_dir);
    g.append_chain(&chain(
        "arg_shared",
        &["shared"],
        "b_only",
        vec![point("b", "m")],
    ))
    .unwrap();
    g.append_chain(&chain(
        "arg_unique",
        &["shared"],
        "unique",
        vec![point("a", "m")],
    ))
    .unwrap();
    g.append_coverage(&CoverageEntry {
        chat_id: "a".into(),
        fp: "a".into(),
        tokens: 10,
        folded_at: "now".into(),
    })
    .unwrap();
    g.append_checkpoint(&SessionCheckpoint {
        chat_id: "a".into(),
        folded_at: "now".into(),
        extra: Default::default(),
    })
    .unwrap();
    g.append_coverage(&CoverageEntry {
        chat_id: "b".into(),
        fp: "b".into(),
        tokens: 10,
        folded_at: "now".into(),
    })
    .unwrap();
    g.write_positions_typed(
        &[
            ("unique".into(), Position { x: 1.0, y: 1.0 }),
            ("shared".into(), Position { x: 2.0, y: 2.0 }),
            ("legacy".into(), Position { x: 3.0, y: 3.0 }),
        ],
        "now",
    )
    .unwrap();

    app.delete_sources(&json!({"sourceIds": ["a"], "folderIds": [], "deleteSessions": false}))
        .await
        .unwrap();

    let nodes = g.read_nodes().unwrap();
    assert!(nodes.iter().all(|n| n.id != "unique"), "a-only node died");
    assert!(nodes.iter().any(|n| n.id == "legacy"), "legacy untouched");
    let shared_lines: Vec<&GraphNode> = nodes.iter().filter(|n| n.id == "shared").collect();
    assert_eq!(shared_lines.len(), 2);
    assert!(shared_lines[0].aliases.is_empty(), "a's phrasings die");
    assert!(shared_lines[0].provenance.is_empty());
    assert_eq!(shared_lines[1].aliases, vec!["b phrasing".to_string()]);
    assert!(nodes
        .iter()
        .all(|n| n.provenance.iter().all(|p| p.chat_id != "a")));
    let chain_ids: Vec<String> = g.read_chains().unwrap().into_iter().map(|c| c.id).collect();
    assert_eq!(chain_ids, vec!["arg_shared".to_string()]);
    let coverage: Vec<String> = g
        .read_coverage()
        .unwrap()
        .into_iter()
        .map(|r| r.chat_id)
        .collect();
    assert_eq!(coverage, vec!["b".to_string()]);
    assert!(g.read_checkpoints().unwrap().is_empty());
    let positions = position_ids(&data_dir);
    assert!(!positions.contains(&"unique".to_string()));
    assert!(positions.contains(&"legacy".to_string()));
    let sources: Vec<String> = g
        .read_sources()
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(sources, vec!["b".to_string()]);

    // Deleting the last contributor leaves only the legacy node.
    app.delete_sources(&json!({"sourceIds": ["b"], "folderIds": [], "deleteSessions": false}))
        .await
        .unwrap();
    let remaining: Vec<String> = g.read_nodes().unwrap().into_iter().map(|n| n.id).collect();
    assert_eq!(remaining, vec!["legacy".to_string()]);
}

// parity: source-deletion-route.test.ts:64-80 — a KEPT conversation
// (deleteSessions declined) retains its record and folder placement
// but loses contributions and extraction marks (delete-nodes always);
// the kept placement blocks the folder prune.
#[tokio::test]
async fn source_kept_chat_loses_coverage_not_record() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    seed_chat(
        &data_dir,
        "chat_kept",
        vec![user("m1", "hi"), teacher("m2", "Synthetic teaching prose.")],
    );
    let g = graph(&data_dir);
    g.append_coverage(&CoverageEntry {
        chat_id: "chat_kept".into(),
        fp: "fp_kept".into(),
        tokens: 10,
        folded_at: "now".into(),
    })
    .unwrap();
    g.append_checkpoint(&SessionCheckpoint {
        chat_id: "chat_kept".into(),
        folded_at: "now".into(),
        extra: Default::default(),
    })
    .unwrap();
    seed_node(&data_dir, "chat_unique", &["chat_kept"], &[]);
    book(&data_dir, "zero");
    seed_folders(
        &data_dir,
        json!({"chat_kept": {"folderId": "inner"}, "zero": {"folderId": "inner"}}),
    );
    let record_before = std::fs::read(data_dir.join("chats/chat_kept.json")).unwrap();

    app.delete_sources(&json!({"sourceIds": ["chat_kept", "zero"], "folderIds": ["outer", "inner", "empty"], "deleteSessions": false}))
        .await
        .unwrap();

    assert_eq!(
        std::fs::read(data_dir.join("chats/chat_kept.json")).unwrap(),
        record_before,
        "kept conversations retain their messages"
    );
    assert!(g.read_coverage().unwrap().is_empty(), "coverage dies too");
    assert!(g.read_checkpoints().unwrap().is_empty());
    assert!(g.read_nodes().unwrap().is_empty());
    assert_eq!(org_folder_ids(&app), vec!["outer", "inner"]);
    assert_eq!(
        placement_folder(&app, "chat_kept"),
        Some(Some("inner".to_string()))
    );
    assert!(app
        .source_directory()
        .unwrap()
        .sources
        .iter()
        .any(|s| s.id == "chat_kept"));
}

// parity: source-deletion-route.test.ts:81-95 + the server-side law
// that an EXPLICITLY named practice session purges like any other
// (no server filter — hiding is a view projection only).
#[tokio::test]
async fn source_practice_retained_for_others_explicit_purges() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    seed_practice(&data_dir, "practice");
    book(&data_dir, "visible");
    seed_node(&data_dir, "historical", &["practice"], &[]);
    let g = graph(&data_dir);
    g.append_coverage(&CoverageEntry {
        chat_id: "practice".into(),
        fp: "practice".into(),
        tokens: 10,
        folded_at: "now".into(),
    })
    .unwrap();
    g.append_checkpoint(&SessionCheckpoint {
        chat_id: "practice".into(),
        folded_at: "now".into(),
        extra: Default::default(),
    })
    .unwrap();
    seed_folders(
        &data_dir,
        json!({"practice": {"folderId": "inner"}, "visible": {"folderId": "inner"}}),
    );
    let nodes_before = g.read_nodes().unwrap();
    let coverage_before = g.read_coverage().unwrap();
    let checkpoints_before = g.read_checkpoints().unwrap();

    app.delete_sources(&json!({"sourceIds": ["visible"], "folderIds": ["outer", "inner", "empty"], "deleteSessions": true}))
        .await
        .unwrap();
    assert!(
        app.load_chat("practice").is_ok(),
        "the hidden session stays"
    );
    assert_eq!(g.read_nodes().unwrap(), nodes_before);
    assert_eq!(g.read_coverage().unwrap(), coverage_before);
    assert_eq!(g.read_checkpoints().unwrap(), checkpoints_before);
    assert_eq!(
        placement_folder(&app, "practice"),
        Some(Some("inner".to_string()))
    );
    assert_eq!(org_folder_ids(&app), vec!["outer", "inner"]);

    // Explicitly naming the practice session purges it like any chat.
    app.delete_sources(
        &json!({"sourceIds": ["practice"], "folderIds": [], "deleteSessions": true}),
    )
    .await
    .unwrap();
    assert!(app.load_chat("practice").is_err());
    assert!(g.read_nodes().unwrap().is_empty());
    assert!(g.read_coverage().unwrap().is_empty());
}

// parity: source-deletion-route.test.ts:97-105 — opted-in session
// deletion removes the chat and its jobs through the idle-record
// path, while shared nodes keep the foreign contributor.
#[tokio::test]
async fn source_opt_in_session_delete_removes_chat_and_jobs() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    seed_chat(&data_dir, "chat_del", vec![]);
    book(&data_dir, "b");
    seed_node(&data_dir, "shared", &["chat_del", "b"], &[]);
    let job = seed_job(&data_dir, "chat_del", "call_done");
    update_job(&data_dir, job.id(), patch(vec![("status", json!("done"))]));
    seed_folders(&data_dir, json!({"chat_del": {"folderId": "inner"}}));

    app.delete_sources(&json!({"sourceIds": ["chat_del"], "folderIds": ["outer", "inner", "empty"], "deleteSessions": true}))
        .await
        .unwrap();

    assert!(app.load_chat("chat_del").is_err());
    assert!(lh_store::JobStore::new(&data_dir)
        .get_job(job.id())
        .is_none());
    let shared = graph(&data_dir)
        .read_nodes()
        .unwrap()
        .into_iter()
        .find(|n| n.id == "shared")
        .unwrap();
    assert_eq!(shared.provenance, vec![point("b", "m")]);
    assert_eq!(
        org_folder_ids(&app),
        Vec::<String>::new(),
        "emptied ancestors prune bottom-up"
    );
}

// parity: source-deletion-route.test.ts:128-137 — the running-work
// preflight refuses BEFORE any selected import is deleted; the
// blocker (incl. job ids) rides the service error.
#[tokio::test]
async fn source_preflight_blocker_deletes_nothing() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    seed_chat(&data_dir, "chat_busy", vec![]);
    book(&data_dir, "a");
    let job = seed_job(&data_dir, "chat_busy", "call_busy");

    let err = app
        .delete_sources(
            &json!({"sourceIds": ["a", "chat_busy"], "folderIds": [], "deleteSessions": true}),
        )
        .await
        .unwrap_err();
    assert_eq!(err.status, 409);
    assert_eq!(err.code, "jobs_running");
    assert_eq!(
        err.message,
        "Background jobs are still running in this session — try again when they finish"
    );
    assert_eq!(err.job_ids, vec![job.id().to_string()]);
    assert_eq!(graph(&data_dir).read_sources().unwrap().len(), 1);
    assert!(app.load_chat("chat_busy").is_ok());
}

// parity: source-deletion-route.test.ts:138-148 — contribution
// deletion refuses during extraction (409, dock wording, NO abort),
// while metadata-only folder pruning proceeds.
#[tokio::test]
async fn source_extraction_gate_and_folder_only_bypass() {
    let (app, _dir, data_dir) = app_with(vec![], Some(blocking_prepare())).await;
    seed_chat(
        &data_dir,
        "chat_owner",
        vec![
            user("u1", "teach"),
            teacher("t1", "Alpha is the foundation."),
        ],
    );
    book(&data_dir, "a");
    seed_folders(&data_dir, json!({}));

    let handle = start_blocked_extraction(&app, "chat_owner").await;
    let err = app
        .delete_sources(&json!({"sourceIds": ["a"], "folderIds": [], "deleteSessions": false}))
        .await
        .unwrap_err();
    assert_eq!(err.status, 409);
    assert_eq!(err.code, "extraction_running");
    assert_eq!(
        err.message,
        "An extraction is running — try again when the activity dock drains."
    );
    assert_eq!(graph(&data_dir).read_sources().unwrap().len(), 1);
    assert!(
        app.extraction_statuses()
            .iter()
            .any(|r| r.chat_id == "chat_owner"),
        "the gate never aborts the run"
    );

    // No targets resolve: metadata-only pruning is safe mid-extraction.
    app.delete_sources(&json!({"sourceIds": [], "folderIds": ["empty"], "deleteSessions": false}))
        .await
        .unwrap();
    assert_eq!(org_folder_ids(&app), vec!["outer", "inner"]);

    stop_blocked_extraction(&app, "chat_owner", handle).await;
}

// parity: source-deletion-route.test.ts:149-157 — a corrupt
// organization refuses at the directory read, before any write.
#[tokio::test]
async fn source_corrupt_org_refuses_before_writes() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    book(&data_dir, "a");
    seed_folders(&data_dir, json!({"a": {"folderId": "inner"}}));
    let org_file = data_dir.join("graph/source-organization.json");
    std::fs::write(&org_file, "{").unwrap();

    let err = app
        .delete_sources(&json!({"sourceIds": ["a"], "folderIds": [], "deleteSessions": false}))
        .await
        .unwrap_err();
    assert_eq!(err.status, 500);
    assert_eq!(err.code, "error");
    assert_eq!(std::fs::read_to_string(&org_file).unwrap(), "{");
    assert_eq!(graph(&data_dir).read_sources().unwrap().len(), 1);
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

// parity: source-deletion-route.test.ts:177-188 — an organization
// write failure is honest partial progress (500 at the route), and a
// retry after the failure clears cleans the stale placement/folders
// without touching other entries. Simulated with a read-only graph
// directory on a request whose graph writes are all no-ops (an
// unresolved source id + one empty folder), so only the org write
// can fail.
#[cfg(unix)]
#[tokio::test]
async fn source_org_write_failure_is_honest_and_retryable() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    book(&data_dir, "a");
    seed_folders(&data_dir, json!({"a": {"folderId": "inner"}}));
    let graph_dir = data_dir.join("graph");
    let org_file = graph_dir.join("source-organization.json");
    let org_before = std::fs::read(&org_file).unwrap();
    let raw = json!({"sourceIds": ["ghost"], "folderIds": ["empty"], "deleteSessions": false});

    set_mode(&graph_dir, 0o555);
    let err = app.delete_sources(&raw).await.unwrap_err();
    set_mode(&graph_dir, 0o755);
    assert_eq!(err.status, 500);
    assert_eq!(
        std::fs::read(&org_file).unwrap(),
        org_before,
        "org untouched"
    );
    assert!(org_folder_ids(&app).contains(&"empty".to_string()));

    app.delete_sources(&raw).await.unwrap();
    assert_eq!(org_folder_ids(&app), vec!["outer", "inner"]);
    assert_eq!(
        placement_folder(&app, "a"),
        Some(Some("inner".to_string())),
        "unrelated entries untouched by the retry"
    );
    assert_eq!(graph(&data_dir).read_sources().unwrap().len(), 1);
}

// parity: source-deletion-route.test.ts:106-127 — a swallowed
// session-unlink failure retains the chat record, placement and
// folders, reports the partial failure, and permits an explicit
// retry; the earlier graph writes are honest partial progress.
// Simulated with a read-only chats directory (the unlink fails, the
// reload finds the record, the service throws).
#[cfg(unix)]
#[tokio::test]
async fn source_unlink_failure_partial_then_retry() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    seed_chat(&data_dir, "chat_stuck", vec![user("m1", "keep me")]);
    seed_node(&data_dir, "chat_unique", &["chat_stuck"], &[]);
    book(&data_dir, "zero");
    seed_folders(
        &data_dir,
        json!({"chat_stuck": {"folderId": "inner"}, "zero": {"folderId": "inner"}}),
    );
    let org_file = data_dir.join("graph/source-organization.json");
    let org_before = std::fs::read(&org_file).unwrap();
    let chats_dir = data_dir.join("chats");
    let raw = json!({"sourceIds": ["chat_stuck", "zero"], "folderIds": ["outer", "inner", "empty"], "deleteSessions": true});

    set_mode(&chats_dir, 0o555);
    let err = app.delete_sources(&raw).await.unwrap_err();
    set_mode(&chats_dir, 0o755);
    assert_eq!(err.status, 500);
    assert_eq!(err.message, "Could not remove the selected session record.");
    assert!(app.load_chat("chat_stuck").is_ok(), "the record survives");
    assert_eq!(
        std::fs::read(&org_file).unwrap(),
        org_before,
        "no placement/folder discarded on the failed record removal"
    );
    assert!(
        graph(&data_dir).read_nodes().unwrap().is_empty(),
        "the trace purge is honest partial progress"
    );
    assert!(graph(&data_dir).read_sources().unwrap().is_empty());

    app.delete_sources(&raw).await.unwrap();
    assert!(app.load_chat("chat_stuck").is_err());
    let directory = app.source_directory().unwrap();
    assert!(directory.organization.folders().is_empty());
    assert!(directory.organization.placements().is_empty());
}

// parity: source-deletion-route.test.ts:158-176 — the whole batch is
// evaluated together: a node supported only by selected sources dies,
// one also held by a keeper survives stripped to the keeper, in one
// request (the DEL1 plan is applied once for the batch).
#[tokio::test]
async fn source_batch_evaluates_full_selection_together() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    let ids: Vec<String> = (0..40).map(|i| format!("book_{i}")).collect();
    for id in &ids {
        book(&data_dir, id);
    }
    book(&data_dir, "keeper");
    seed_chat(&data_dir, "chat_0", vec![]);
    seed_chat(&data_dir, "chat_1", vec![]);
    seed_node(&data_dir, "selected_only", &["book_0", "chat_0"], &[]);
    seed_node(&data_dir, "shared", &["book_1", "chat_1", "keeper"], &[]);
    seed_node(&data_dir, "legacy", &[], &[]);

    let mut source_ids = ids.clone();
    source_ids.push("chat_0".into());
    source_ids.push("chat_1".into());
    app.delete_sources(&json!({"sourceIds": source_ids, "folderIds": [], "deleteSessions": true}))
        .await
        .unwrap();

    let g = graph(&data_dir);
    let sources: Vec<String> = g
        .read_sources()
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(sources, vec!["keeper".to_string()]);
    assert!(app.load_chat("chat_0").is_err() && app.load_chat("chat_1").is_err());
    let nodes = g.read_nodes().unwrap();
    let mut node_ids: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
    node_ids.sort();
    assert_eq!(node_ids, vec!["legacy".to_string(), "shared".to_string()]);
    let shared = nodes.iter().find(|n| n.id == "shared").unwrap();
    assert_eq!(shared.provenance, vec![point("keeper", "m")]);
}

// ─── DEL3: folder deletion ──────────────────────────────────────────────────

fn scope_value(app: &App, folder_id: &str) -> Value {
    let directory = app.source_directory().unwrap();
    let scope = folder_deletion_scope(&directory, folder_id).expect("folder exists");
    json!({
        "parentId": scope.parent_id.clone(),
        "folderIds": scope.folder_ids,
        "chatIds": scope.chat_ids,
        "noteIds": scope.note_ids,
    })
}

/// The folder-deletion-route.test.ts setup (ids as literals):
/// top > outer > inner, side under top; teach in inner, practice in
/// outer, kept in side, the notes book in inner.
fn seed_folder_tree(data_dir: &Path) {
    seed_chat(data_dir, "teach", vec![]);
    seed_practice(data_dir, "practice");
    seed_chat(data_dir, "kept", vec![]);
    book(data_dir, "book");
    seed_node(data_dir, "teach_only", &["teach"], &[]);
    seed_node(data_dir, "shared", &["teach", "kept"], &[]);
    seed_node(data_dir, "book_only", &["book"], &[]);
    write_org(
        data_dir,
        vec![
            folder_json("top", None),
            folder_json("outer", Some("top")),
            folder_json("inner", Some("outer")),
            folder_json("side", Some("top")),
        ],
        json!({
            "teach": {"folderId": "inner"},
            "practice": {"folderId": "outer"},
            "kept": {"folderId": "side"},
            "book": {"folderId": "inner", "name": "My book"},
        }),
    );
}

// parity: folder-deletion-route.test.ts:54-68 — the folder, its
// subfolders and every session inside (practice included) go; notes
// move to the deleted folder's parent keeping name; preserve-graph
// keeps every node.
#[tokio::test]
async fn folder_cascade_preserve_graph_notes_reparent() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    seed_folder_tree(&data_dir);

    let result = app
        .delete_folder_with_sessions("outer", "preserve-graph", &scope_value(&app, "outer"))
        .await
        .unwrap();
    assert_eq!(
        result.deleted_chat_ids,
        vec!["practice".to_string(), "teach".to_string()],
        "scope (sorted) order"
    );
    assert!(app.load_chat("teach").is_err());
    assert!(
        app.load_chat("practice").is_err(),
        "practice sessions go too"
    );
    assert!(app.load_chat("kept").is_ok());

    let organization = app.source_directory().unwrap().organization;
    let folder_ids: Vec<String> = organization
        .folders()
        .iter()
        .map(|f| f.id.clone())
        .collect();
    assert_eq!(folder_ids, vec!["top".to_string(), "side".to_string()]);
    let mut placements: Vec<(String, Option<String>, Option<String>)> = organization
        .placements()
        .into_iter()
        .map(|(id, p)| (id, p.folder_id, p.name))
        .collect();
    placements.sort();
    assert_eq!(
        placements,
        vec![
            (
                "book".to_string(),
                Some("top".to_string()),
                Some("My book".to_string())
            ),
            ("kept".to_string(), Some("side".to_string()), None),
        ],
        "notes reparent to the top folder's parent, name kept"
    );
    let mut node_ids: Vec<String> = graph(&data_dir)
        .read_nodes()
        .unwrap()
        .into_iter()
        .map(|n| n.id)
        .collect();
    node_ids.sort();
    assert_eq!(
        node_ids,
        vec![
            "book_only".to_string(),
            "shared".to_string(),
            "teach_only".to_string()
        ],
        "preserve-graph: contributions stay"
    );
}

// parity: folder-deletion-route.test.ts:70-84 — with traces checked
// the sessions' traces go (shared topics and notes survive); a
// top-level folder's notes move to the top level (folderId null,
// placement kept).
#[tokio::test]
async fn folder_delete_nodes_mode_and_top_level_notes_root() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    seed_folder_tree(&data_dir);
    app.delete_folder_with_sessions("outer", "delete-nodes", &scope_value(&app, "outer"))
        .await
        .unwrap();
    let nodes = graph(&data_dir).read_nodes().unwrap();
    let mut node_ids: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
    node_ids.sort();
    assert_eq!(
        node_ids,
        vec!["book_only".to_string(), "shared".to_string()]
    );
    assert!(nodes
        .iter()
        .all(|n| n.provenance.iter().all(|p| p.chat_id != "teach")));

    let (app2, _dir2, data_dir2) = app_with(vec![], None).await;
    seed_folder_tree(&data_dir2);
    app2.delete_folder_with_sessions("top", "preserve-graph", &scope_value(&app2, "top"))
        .await
        .unwrap();
    let organization = app2.source_directory().unwrap().organization;
    assert!(organization.folders().is_empty());
    let book = organization
        .placement_of("book")
        .expect("book placement kept");
    assert_eq!(book.folder_id, None, "top-level folder's notes go to root");
    assert_eq!(book.name.as_deref(), Some("My book"));
}

// parity: folder-deletion-route.test.ts:86-133 — mode required (400
// bad_mode), unknown folder 404, a stale confirmation refuses 409
// folder_scope_changed even when the count is unchanged, a missing
// scope refuses 400 bad_folder_scope, and a folder that gained a
// session refuses until re-reviewed (then deletes immediately).
#[tokio::test]
async fn folder_scope_guards() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    seed_folder_tree(&data_dir);
    let scope = scope_value(&app, "outer");

    let err = app
        .delete_folder_with_sessions("outer", "bogus", &scope)
        .await
        .unwrap_err();
    assert_eq!(err.status, 400);
    assert_eq!(err.code, "bad_mode");
    assert_eq!(
        err.message,
        "mode must be \"preserve-graph\" or \"delete-nodes\""
    );

    let err = app
        .delete_folder_with_sessions("nope", "preserve-graph", &scope)
        .await
        .unwrap_err();
    assert_eq!(err.status, 404);
    assert_eq!(err.code, "not_found");
    assert_eq!(err.message, "This folder no longer exists.");

    for raw in [
        json!(null),
        json!({"folderIds": [], "chatIds": [], "noteIds": []}),
    ] {
        let err = app
            .delete_folder_with_sessions("outer", "preserve-graph", &raw)
            .await
            .unwrap_err();
        assert_eq!(err.status, 400, "{raw}");
        assert_eq!(err.code, "bad_folder_scope", "{raw}");
        assert_eq!(
            err.message, "A folder deletion must include the reviewed scope.",
            "{raw}"
        );
    }

    // Stale swap: teach moved out, kept moved in — same chat count,
    // different contents. The reviewed scope must refuse.
    write_org(
        &data_dir,
        vec![
            folder_json("top", None),
            folder_json("outer", Some("top")),
            folder_json("inner", Some("outer")),
            folder_json("side", Some("top")),
        ],
        json!({
            "teach": {"folderId": "side"},
            "practice": {"folderId": "outer"},
            "kept": {"folderId": "inner"},
            "book": {"folderId": "inner", "name": "My book"},
        }),
    );
    let err = app
        .delete_folder_with_sessions("outer", "delete-nodes", &scope)
        .await
        .unwrap_err();
    assert_eq!(err.status, 409);
    assert_eq!(err.code, "folder_scope_changed");
    assert_eq!(
        err.message,
        "The folder changed. Nothing was deleted. Open Delete again to review its current contents."
    );
    assert!(app.load_chat("teach").is_ok());
    assert!(app.load_chat("practice").is_ok());
    assert!(app.load_chat("kept").is_ok());
    assert_eq!(org_folder_ids(&app).len(), 4);
    assert_eq!(graph(&data_dir).read_nodes().unwrap().len(), 3);

    // A freshly reviewed scope deletes; the moved-out chat survives.
    app.delete_folder_with_sessions("outer", "preserve-graph", &scope_value(&app, "outer"))
        .await
        .unwrap();
    assert!(
        app.load_chat("teach").is_ok(),
        "the moved-out chat survives"
    );
    assert!(app.load_chat("kept").is_err());
}

// parity: folder-deletion-route.test.ts:120-133 — the no-confirmation
// path: an empty folder needs its (empty) reviewed scope; gaining a
// session after review refuses; back to unchanged it deletes.
#[tokio::test]
async fn folder_gained_session_refuses_until_rereviewed() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    seed_folder_tree(&data_dir);
    write_org(
        &data_dir,
        vec![
            folder_json("top", None),
            folder_json("outer", Some("top")),
            folder_json("inner", Some("outer")),
            folder_json("side", Some("top")),
            folder_json("empty", None),
        ],
        json!({
            "teach": {"folderId": "inner"},
            "practice": {"folderId": "outer"},
            "kept": {"folderId": "side"},
            "book": {"folderId": "inner", "name": "My book"},
        }),
    );
    let empty_scope = scope_value(&app, "empty");

    // kept gains the empty folder after review.
    write_org(
        &data_dir,
        vec![
            folder_json("top", None),
            folder_json("outer", Some("top")),
            folder_json("inner", Some("outer")),
            folder_json("side", Some("top")),
            folder_json("empty", None),
        ],
        json!({
            "teach": {"folderId": "inner"},
            "practice": {"folderId": "outer"},
            "kept": {"folderId": "empty"},
            "book": {"folderId": "inner", "name": "My book"},
        }),
    );
    let err = app
        .delete_folder_with_sessions("empty", "preserve-graph", &empty_scope)
        .await
        .unwrap_err();
    assert_eq!(err.status, 409);
    assert_eq!(err.code, "folder_scope_changed");
    assert!(app.load_chat("kept").is_ok());

    // Unchanged again: the reviewed (empty) scope deletes immediately.
    write_org(
        &data_dir,
        vec![
            folder_json("top", None),
            folder_json("outer", Some("top")),
            folder_json("inner", Some("outer")),
            folder_json("side", Some("top")),
            folder_json("empty", None),
        ],
        json!({
            "teach": {"folderId": "inner"},
            "practice": {"folderId": "outer"},
            "kept": {"folderId": "side"},
            "book": {"folderId": "inner", "name": "My book"},
        }),
    );
    app.delete_folder_with_sessions("empty", "preserve-graph", &empty_scope)
        .await
        .unwrap();
    assert!(!org_folder_ids(&app).contains(&"empty".to_string()));
}

// parity: folder-deletion-route.test.ts:86-102 — a running turn
// inside refuses with nothing deleted; the blockedIn message names
// the session in curly quotes.
#[tokio::test]
async fn folder_turn_running_blocked_in_message() {
    let script = step(vec![json!({"type": "text", "text": "Teaching."})]);
    let (app, _dir, data_dir) = app_with(vec![script], None).await;
    let chat = app
        .create_chat(false, "Teach me sums".into())
        .await
        .unwrap();
    // The claim lands synchronously inside create_chat (same pattern
    // as turn_in_flight_gate); poll briefly only if needed.
    if !app.is_running(&chat) {
        for _ in 0..2000 {
            if app.is_running(&chat) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
    assert!(app.is_running(&chat), "the faux turn should be in flight");

    let mut placements = Map::new();
    placements.insert(chat.clone(), json!({"folderId": "fld"}));
    write_org(
        &data_dir,
        vec![folder_json("fld", None)],
        Value::Object(placements),
    );
    let title = app
        .source_directory()
        .unwrap()
        .sources
        .iter()
        .find(|s| s.id == chat)
        .and_then(|s| s.label.clone())
        .unwrap_or_default();
    let scope = scope_value(&app, "fld");

    let err = app
        .delete_folder_with_sessions("fld", "delete-nodes", &scope)
        .await
        .unwrap_err();
    assert_eq!(err.status, 409);
    assert_eq!(err.code, "turn_in_flight");
    assert_eq!(
        err.message,
        format!("A turn is running in “{title}” — try again when it finishes")
    );
    assert!(app.load_chat(&chat).is_ok(), "nothing is deleted");
    assert_eq!(org_folder_ids(&app), vec!["fld".to_string()]);

    let _ = app.abort(&chat).await;
    wait_until("turn settles after abort", || !app.is_running(&chat)).await;
}

// parity: session-folders.ts:121-192 + source-deletion.ts:71-92 —
// descendants BFS discovery order (root first, unsorted), scope
// folder ids sorted, parse sorts WITHOUT deduping, and the guard
// re-run against a mutated directory refuses (the recheck the sync
// block performs after the wind-down yield).
#[tokio::test]
async fn folder_scope_pure_helpers_and_require_recheck() {
    let (app, _dir, data_dir) = app_with(vec![], None).await;
    seed_folder_tree(&data_dir);
    let directory = app.source_directory().unwrap();

    assert_eq!(
        folder_and_descendants(&directory.organization, "outer"),
        vec!["outer".to_string(), "inner".to_string()]
    );
    assert_eq!(
        folder_and_descendants(&directory.organization, "top"),
        vec![
            "top".to_string(),
            "outer".to_string(),
            "side".to_string(),
            "inner".to_string(),
        ],
        "BFS discovery order, not sorted"
    );
    let scope = folder_deletion_scope(&directory, "outer").unwrap();
    assert_eq!(
        scope.folder_ids,
        vec!["inner".to_string(), "outer".to_string()],
        "the scope's folder ids are sorted"
    );
    assert_eq!(scope.parent_id.as_deref(), Some("top"));
    assert_eq!(
        scope.chat_ids,
        vec!["practice".to_string(), "teach".to_string()]
    );
    assert_eq!(scope.note_ids, vec!["book".to_string()]);

    // Parse sorts but does not dedupe (a duplicated id can never
    // match the recomputed scope — it refuses as scope-changed).
    let parsed = parse_folder_deletion_scope(
        &json!({"parentId": null, "folderIds": ["b", "a", "b"], "chatIds": [], "noteIds": []}),
    )
    .unwrap();
    assert_eq!(
        parsed.folder_ids,
        vec!["a".to_string(), "b".to_string(), "b".to_string()]
    );

    // Require twice: once against the reviewed directory (passes),
    // once after a mutation (refuses) — the folder-deletion-route
    // "rechecks after yielding" law at the helper seam.
    require_folder_deletion_scope(&directory, "outer", &scope).unwrap();
    write_org(
        &data_dir,
        vec![
            folder_json("top", None),
            folder_json("outer", Some("top")),
            folder_json("inner", Some("outer")),
            folder_json("side", Some("top")),
        ],
        json!({
            "teach": {"folderId": "inner"},
            "practice": {"folderId": "outer"},
            "kept": {"folderId": "inner"},
            "book": {"folderId": "inner", "name": "My book"},
        }),
    );
    let mutated = app.source_directory().unwrap();
    let err = require_folder_deletion_scope(&mutated, "outer", &scope).unwrap_err();
    assert_eq!(err.status, 409);
    assert_eq!(err.code, "folder_scope_changed");
    let err = require_folder_deletion_scope(&mutated, "nope", &scope).unwrap_err();
    assert_eq!(err.status, 404);
    assert_eq!(err.code, "not_found");
    assert_eq!(err.message, "This folder no longer exists.");
}
