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
use lh_core::graph::{GraphChain, GraphNode, Position, ProvenancePoint, SessionCheckpoint};
use lh_core::ids::now_iso;
use lh_core::jobs::{CreateJobInit, JobRecord};
use lh_pi_client::SidecarConfig;
use lh_pi_protocol::{FauxScript, FauxStep};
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
