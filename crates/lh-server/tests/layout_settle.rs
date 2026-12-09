//! Layout settle wiring (S4): the production `GraphLayoutSettler`
//! replacing the no-op, and the `commit_positions` service.
//! parity: learnharness/src/core/layout-settle.ts (settle composition),
//! learnharness/src/server/commit-positions.ts:34-72 (sanitize + settle
//! on growth + pre-settle return), learnharness/tests/commit-positions.test.ts
//! (the four translated cases below), spec 04 §2.19.
//! Temp data dirs + faux queues only; golden fixtures are read-only
//! copies into a temp graph dir.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lh_core::chat::ChatRecord;
use lh_core::graph::{derive_view, get_graph, GraphChain, GraphNode, Position};
use lh_core::ids::now_iso;
use lh_pi_client::SidecarConfig;
use lh_pi_protocol::{FauxScript, FauxStep};
use lh_server::extraction::{GraphLayoutSettler, LayoutSettler};
use lh_server::{App, AppConfig, AppError};
use serde_json::{json, Map, Value};

const GOLDEN: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../learnharness/tests/fixtures/golden-data/graph"
);

fn positions_file(data_dir: &Path) -> PathBuf {
    data_dir.join("graph").join("positions.json")
}

fn read_positions(data_dir: &Path) -> HashMap<String, Position> {
    lh_store::GraphStore::new(data_dir)
        .read_positions_typed()
        .into_iter()
        .collect()
}

/// Max coordinate-wise delta over shared ids (the lh-core golden
/// replay metric, `layout.rs` golden tests).
fn max_coord_delta(a: &HashMap<String, Position>, b: &HashMap<String, Position>) -> f64 {
    let mut max = 0.0f64;
    for (id, pa) in a {
        if let Some(pb) = b.get(id) {
            max = max.max((pa.x - pb.x).abs()).max((pa.y - pb.y).abs());
        }
    }
    max
}

fn seed_golden(data_dir: &Path) {
    let graph_dir = data_dir.join("graph");
    fs::create_dir_all(&graph_dir).unwrap();
    for name in ["nodes.jsonl", "chains.jsonl", "positions.json"] {
        fs::copy(Path::new(GOLDEN).join(name), graph_dir.join(name)).unwrap();
    }
}

// parity: layout-settle.ts:26-54 over the golden ledgers — warm replay
// moves every view node by at most the S2-measured residual
// (Δ = 1.588244 wu, fixture drag history), and a second settle
// contracts against the first.
#[tokio::test]
async fn settler_warm_replay_on_golden_graph_contracts() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().to_path_buf();
    seed_golden(&data_dir);
    let store = lh_store::GraphStore::new(&data_dir);

    let golden = read_positions(&data_dir);
    let view = derive_view(&get_graph(
        &store.read_nodes().unwrap(),
        &store.read_chains().unwrap(),
    ));
    let view_ids: Vec<String> = view.nodes.iter().map(|n| n.id.clone()).collect();
    assert_eq!(view_ids.len(), 371, "golden derived view size");
    assert_eq!(golden.len(), 371, "golden positions ledger size");

    let settler = GraphLayoutSettler {
        graph: store.clone(),
    };
    settler.settle().await.expect("golden settle runs");
    assert!(
        positions_file(&data_dir).exists(),
        "settle wrote the ledger"
    );

    let s1 = read_positions(&data_dir);
    assert_eq!(s1.len(), 371);
    let s1_ids: HashSet<&String> = s1.keys().collect();
    let view_id_set: HashSet<&String> = view_ids.iter().collect();
    assert_eq!(s1_ids, view_id_set, "settled ids == derived view ids");
    for (id, p) in &s1 {
        assert!(p.x.is_finite() && p.y.is_finite(), "finite coords for {id}");
    }
    let d1 = max_coord_delta(&s1, &golden);
    eprintln!("golden settle: |settle(golden)-golden|max = {d1:.6} wu");
    assert!(
        d1 <= 1.59,
        "warm settle stays within the S2-measured residual (got {d1})"
    );

    settler.settle().await.expect("second settle runs");
    let s2 = read_positions(&data_dir);
    let d2 = max_coord_delta(&s2, &s1);
    eprintln!("golden settle: |settle(s1)-s1|max = {d2:.6} wu");
    assert!(
        d2 <= d1 + 1e-6,
        "second settle contracts: |s2-s1|max {d2} <= |s1-golden|max {d1} + eps"
    );
}

// parity: layout-settle.ts:33 — an empty graph returns without writing.
#[tokio::test]
async fn settler_on_empty_graph_writes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().to_path_buf();
    let settler = GraphLayoutSettler {
        graph: lh_store::GraphStore::new(&data_dir),
    };
    settler.settle().await.expect("empty settle is a no-op");
    assert!(
        !positions_file(&data_dir).exists(),
        "no positions file created for an empty graph"
    );
}

// ─── commit_positions (translated commit-positions.test.ts) ─────────────────

/// Two propositions + one two-premise chain → the derived view is
/// 2 props + 1 arg_ node (plus n_c). Mirrors the TS test seed.
fn seed_commit_graph(data_dir: &Path) {
    let store = lh_store::GraphStore::new(data_dir);
    let node = |id: &str| GraphNode {
        id: id.into(),
        name: id.into(),
        statement: format!("{id} statement"),
        aliases: Vec::new(),
        created_at: "2026-10-06T00:00:00.000Z".into(),
        provenance: Vec::new(),
        extra: Default::default(),
    };
    for id in ["n_a", "n_b", "n_c"] {
        store.append_node(&node(id)).unwrap();
    }
    store
        .append_chain(&GraphChain {
            id: "arg_chain1".into(),
            premises: vec!["n_a".into(), "n_b".into()],
            conclusion: "n_c".into(),
            created_at: "2026-10-06T00:00:00.000Z".into(),
            provenance: Vec::new(),
            extra: Default::default(),
        })
        .unwrap();
}

async fn app_with_commit_graph() -> (App, tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let config = AppConfig {
        data_dir: data_dir.clone(),
        auth_file: dir.path().join("auth.json"),
        sidecar: SidecarConfig::discover(),
        faux_scripts: None,
        job_faux_scripts: None,
        enable_compaction: false,
        enable_extraction: false,
        prepare_stages: None,
    };
    let app = App::start(config).await.expect("start");
    seed_commit_graph(&data_dir);
    (app, dir, data_dir)
}

fn point(map: &Map<String, Value>, id: &str) -> (f64, f64) {
    let entry = map.get(id).unwrap_or_else(|| panic!("position for {id}"));
    (
        entry.get("x").and_then(Value::as_f64).unwrap(),
        entry.get("y").and_then(Value::as_f64).unwrap(),
    )
}

fn key_set(map: &Map<String, Value>) -> HashSet<String> {
    map.keys().cloned().collect()
}

// parity: commit-positions.test.ts:60-71 — arg_ ids persist alongside
// propositions; unknown ids discard.
#[tokio::test]
async fn commit_keeps_arg_ids_and_discards_unknown() {
    let (app, _dir, data_dir) = app_with_commit_graph().await;
    let persisted = app
        .commit_positions(&json!({
            "n_a": {"x": 10, "y": 20},
            "n_b": {"x": 30, "y": 40},
            "n_c": {"x": 50, "y": 60},
            "arg_chain1": {"x": 34.5, "y": 44.5},
            "garbage_id": {"x": 1, "y": 1},
        }))
        .await
        .expect("commit runs");
    assert_eq!(
        key_set(&persisted),
        ["arg_chain1", "n_a", "n_b", "n_c"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    );
    let file = read_positions(&data_dir);
    assert_eq!(file.get("arg_chain1"), Some(&Position { x: 34.5, y: 44.5 }));
    assert!(
        !file.contains_key("garbage_id"),
        "unknown ids still discarded"
    );
}

// parity: commit-positions.test.ts:73-86 — a payload covering the whole
// view runs NO settle: the file equals the payload subset exactly, with
// only `updatedAt` changed from the seeded ledger.
#[tokio::test]
async fn commit_full_payload_skips_settle() {
    let (app, _dir, data_dir) = app_with_commit_graph().await;
    // Seed a stale ledger so the commit's write is observable via
    // `updatedAt` changing (and nowhere else).
    lh_store::GraphStore::new(&data_dir)
        .write_positions_typed(
            &[("n_a".to_string(), Position { x: 999.0, y: 999.0 })],
            "2000-01-01T00:00:00.000Z",
        )
        .unwrap();

    let returned = app
        .commit_positions(&json!({
            "n_a": {"x": 100, "y": 200},
            "n_b": {"x": 300, "y": 400},
            "n_c": {"x": 500, "y": 600},
            "arg_chain1": {"x": 350, "y": 450},
        }))
        .await
        .expect("commit runs");
    assert_eq!(point(&returned, "n_a"), (100.0, 200.0));

    let raw: Value =
        serde_json::from_str(&fs::read_to_string(positions_file(&data_dir)).unwrap()).unwrap();
    let positions = raw.get("positions").and_then(Value::as_object).unwrap();
    assert_eq!(
        positions.keys().collect::<Vec<_>>(),
        vec!["n_a", "n_b", "n_c", "arg_chain1"],
        "whole-map replace in payload order (no settle recomputation)"
    );
    assert_eq!(point(positions, "n_a"), (100.0, 200.0));
    assert_eq!(point(positions, "n_b"), (300.0, 400.0));
    assert_eq!(point(positions, "n_c"), (500.0, 600.0));
    assert_eq!(point(positions, "arg_chain1"), (350.0, 450.0));
    let updated_at = raw.get("updatedAt").and_then(Value::as_str).unwrap();
    assert_ne!(
        updated_at, "2000-01-01T00:00:00.000Z",
        "updatedAt changed by the commit write"
    );
}

// parity: commit-positions.test.ts:88-99 — a payload missing a view
// node triggers the absorbing settle; the RETURN is the pre-settle
// sanitized subset (TS returns `positions` as written, before the
// settle replaces the file — commit-positions.ts:58-71).
#[tokio::test]
async fn commit_missing_id_settles_and_returns_pre_settle_map() {
    let (app, _dir, data_dir) = app_with_commit_graph().await;
    let returned = app
        .commit_positions(&json!({
            "n_a": {"x": 1, "y": 2},
            "n_b": {"x": 3, "y": 4},
            "n_c": {"x": 5, "y": 6},
        }))
        .await
        .expect("commit runs");
    // Pre-settle pin: exactly the client's subset, no arg_chain1.
    assert_eq!(
        key_set(&returned),
        ["n_a", "n_b", "n_c"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    );
    assert_eq!(point(&returned, "n_a"), (1.0, 2.0));
    assert_eq!(point(&returned, "n_c"), (5.0, 6.0));

    let file = read_positions(&data_dir);
    assert!(
        file.contains_key("arg_chain1"),
        "the settle laid out the node the client missed"
    );
    assert_eq!(file.len(), 4);
    let anchor = file.get("n_a").unwrap();
    assert!(
        (anchor.x - 1.0).abs() < 50.0,
        "anchor n_a near its committed rest (got {})",
        anchor.x
    );
}

// parity: commit-positions.test.ts:101-110 — non-finite drops, absurd
// clamps to MAX_COORD (1e6). serde_json cannot represent a NaN or
// Infinity number (json!(f64::NAN) lands as null; a parsed 1e999 is a
// serde parse error, "number out of range" — the lh-http route's 400
// territory), so the drops here exercise the same numeric gate TS's
// `Number.isFinite` provides, and the clamp is pinned on both signs.
#[tokio::test]
async fn commit_drops_non_finite_and_clamps() {
    let (app, _dir, _data_dir) = app_with_commit_graph().await;
    let persisted = app
        .commit_positions(&json!({
            "n_a": {"x": f64::NAN, "y": 1.0},
            "n_b": {"x": 5.0, "y": f64::INFINITY},
            "n_c": {"x": 2_000_000.0, "y": -2_000_000.0},
        }))
        .await
        .expect("commit runs");
    assert!(!persisted.contains_key("n_a"), "NaN drops");
    assert!(!persisted.contains_key("n_b"), "Infinity drops");
    assert_eq!(
        point(&persisted, "n_c"),
        (1e6, -1e6),
        "absurd coords clamp to ±MAX_COORD"
    );
}

// Service-seam pins around the sanitize floor: a garbage-only payload
// sanitizes to empty (nothing written, empty return — TS
// commit-positions.ts:56); a non-object payload also returns {} per
// TS (commit-positions.ts:35), writing nothing.
#[tokio::test]
async fn commit_garbage_only_writes_nothing_and_non_object_returns_empty() {
    let (app, _dir, data_dir) = app_with_commit_graph().await;
    let returned = app
        .commit_positions(&json!({"garbage_id": {"x": 1, "y": 1}}))
        .await
        .expect("garbage-only commit sanitizes to empty");
    assert!(returned.is_empty());
    assert!(
        !positions_file(&data_dir).exists(),
        "empty sanitized result writes nothing"
    );

    let returned = app
        .commit_positions(&json!("nope"))
        .await
        .expect("non-object payload returns {} per TS");
    assert!(returned.is_empty());
    let returned = app.commit_positions(&json!([1, 2, 3])).await.expect("array payload returns {}");
    assert!(returned.is_empty());
    assert!(!positions_file(&data_dir).exists(), "still nothing written");
}

// ─── extraction integration: App::start wires the real settler ──────────────

fn step(content: Vec<Value>) -> FauxStep {
    FauxStep {
        content,
        ..Default::default()
    }
}

fn tool_call(id: &str, name: &str, args: Value) -> Value {
    json!({"type": "toolCall", "id": id, "name": name, "arguments": args})
}

/// A merge through the full App (App::start wiring) leaves a
/// positions ledger for the merged view — the wiring evidence that
/// the production settler is installed (the no-op wrote nothing).
#[tokio::test]
async fn merge_via_app_start_writes_positions_ledger() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    fs::create_dir_all(&data_dir).unwrap();
    fs::write(
        data_dir.join("settings.json"),
        json!({
            "version": 1,
            "models": {"cheap": {"model": {"provider": "faux", "id": "faux"}}}
        })
        .to_string(),
    )
    .unwrap();

    let extractor = FauxScript {
        steps: vec![step(vec![tool_call(
            "call_1",
            "submit_findings",
            json!({
                "propositions": [
                    {"id": "p1", "name": "Alpha", "statement": "Alpha is the foundation.", "messageId": "t1"},
                    {"id": "p2", "name": "Beta", "statement": "Beta follows from Alpha.", "messageId": "t2"},
                ],
                "chains": [{"premises": ["p1"], "conclusion": "p2"}],
            }),
        )])],
    };
    let auditor = FauxScript {
        steps: vec![step(vec![tool_call(
            "rev_1",
            "submit_review",
            json!({"links": []}),
        )])],
    };
    let mut queues: HashMap<String, VecDeque<FauxScript>> = HashMap::new();
    queues.insert("extractor".into(), VecDeque::from(vec![extractor]));
    queues.insert("auditor".into(), VecDeque::from(vec![auditor]));
    let config = AppConfig {
        data_dir: data_dir.clone(),
        auth_file: dir.path().join("auth.json"),
        sidecar: SidecarConfig::discover(),
        faux_scripts: Some(Arc::new(Mutex::new(VecDeque::new()))),
        job_faux_scripts: Some(Arc::new(Mutex::new(queues))),
        enable_compaction: false,
        enable_extraction: false,
        prepare_stages: None,
    };
    let app = App::start(config).await.expect("start");

    let mut record = ChatRecord::new("chat_settle".to_string(), "Test session".into(), now_iso());
    *record.messages_mut() = vec![
        json!({"id": "u1", "role": "user", "content": "teach me", "timestamp": 1}),
        json!({"id": "t1", "role": "assistant", "content": [{"type": "text", "text": "Alpha is the foundation of everything here."}], "timestamp": 2}),
        json!({"id": "t2", "role": "assistant", "content": [{"type": "text", "text": "Beta follows from Alpha."}], "timestamp": 3}),
    ];
    lh_store::ChatStore::new(&data_dir).save(&record).unwrap();

    let stats = match app.start_extraction("chat_settle").await.expect("admitted") {
        lh_server::StartOutcome::Started(rx) => tokio::time::timeout(Duration::from_secs(20), rx)
            .await
            .expect("extraction timed out")
            .expect("extraction runner dropped"),
        _ => panic!("expected Started"),
    };
    assert_eq!(stats.nodes, 2, "merge landed both propositions");

    assert!(
        positions_file(&data_dir).exists(),
        "the production settler wrote positions.json after the merge"
    );
    let positions = read_positions(&data_dir);
    // The merger mints real ids for the local p1/p2 findings; the
    // settled ledger covers exactly the stored propositions (the
    // single-premise chain collapses to a direct arrow, no arg_ node).
    let stored: HashSet<String> = lh_store::GraphStore::new(&data_dir)
        .read_nodes()
        .unwrap()
        .into_iter()
        .map(|n| n.id)
        .collect();
    assert_eq!(stored.len(), 2);
    let ids: HashSet<&str> = positions.keys().map(String::as_str).collect();
    assert_eq!(
        ids,
        stored.iter().map(String::as_str).collect::<HashSet<_>>(),
        "settled ids are the two merged propositions"
    );
}
