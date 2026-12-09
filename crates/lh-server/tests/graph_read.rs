//! Graph read model: snapshot shape/counts (golden fixture + small
//! deterministic graph), cost-pill assembly, status feed, revision stamp.
//! Parity: learnharness/tests/graph.test.ts:578-660 (snapshot/clusters),
//! tests/session-clusters.test.ts:150-195,326-360 (labels, ≥3 hull rule,
//! imp attachment), tests/cost-summary.test.ts (fold expectations via the
//! pricing seam), app/api/graph/status/route.ts:14-35 — spec 04
//! §2.12-§2.14. Temp data dirs only; the oracle fixture is read-only.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use lh_core::chat::{
    CallUsage, ChatRecord, ExtractionRunUsage, ExtractionStageUsage, ExtractionStages,
};
use lh_core::graph::{EmissionStats, GraphChain, GraphNode, NotesSource, ProvenancePoint};
use lh_core::ids::now_iso;
use lh_pi_client::SidecarConfig;
use lh_pi_protocol::FauxScript;
use lh_server::pricing::PriceCatalog;
use lh_server::{App, AppConfig, ModelCost};
use serde_json::{Map, Value, json};

async fn app_with() -> (App, tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let config = AppConfig {
        data_dir: data_dir.clone(),
        auth_file: dir.path().join("auth.json"),
        sidecar: SidecarConfig::discover(),
        faux_scripts: Some(Arc::new(Mutex::new(VecDeque::<FauxScript>::new()))),
        job_faux_scripts: Some(Arc::new(Mutex::new(HashMap::new()))),
        enable_compaction: true,
        enable_extraction: true,
        prepare_stages: None,
    };
    (App::start(config).await.expect("start"), dir, data_dir)
}

fn seed_chat(data_dir: &Path, id: &str, title: &str) {
    let record = ChatRecord::new(id.to_string(), title.to_string(), now_iso());
    lh_store::ChatStore::new(data_dir).save(&record).unwrap();
}

fn graph(data_dir: &Path) -> lh_store::GraphStore {
    lh_store::GraphStore::new(data_dir)
}

fn point(chat_id: &str, message_id: &str) -> ProvenancePoint {
    ProvenancePoint {
        chat_id: chat_id.into(),
        message_id: message_id.into(),
        extra: Default::default(),
    }
}

fn node(id: &str, provenance: &[&str]) -> GraphNode {
    GraphNode {
        id: id.into(),
        name: format!("Name {id}"),
        statement: format!("Statement {id}."),
        aliases: vec![],
        created_at: "2026-09-30T00:00:00.000Z".into(),
        provenance: provenance.iter().map(|c| point(c, "m1")).collect(),
        extra: Default::default(),
    }
}

fn chain(id: &str, premises: &[&str], conclusion: &str, chat_id: &str) -> GraphChain {
    GraphChain {
        id: id.into(),
        premises: premises.iter().map(|p| p.to_string()).collect(),
        conclusion: conclusion.into(),
        created_at: "2026-09-30T00:00:00.000Z".into(),
        provenance: vec![point(chat_id, "")],
        extra: Default::default(),
    }
}

fn keys(value: &Value) -> Vec<String> {
    value.as_object().unwrap().keys().cloned().collect()
}

// parity: tests/graph.test.ts "keeps empty snapshots valid" — spec 04 §2.14
#[tokio::test]
async fn empty_graph_view_costs_and_status() {
    let (app, _dir, _data_dir) = app_with().await;

    let view = app.graph_view().unwrap();
    assert_eq!(
        keys(&view),
        [
            "nodes",
            "propositions",
            "edges",
            "logicalEdges",
            "impLinks",
            "chains",
            "sessions",
            "fileSources",
            "nodeSessions",
            "clusters"
        ],
        "TS snapshot key order (core/graph.ts:594-606); no positions on a fresh graph"
    );
    for field in [
        "nodes",
        "propositions",
        "edges",
        "logicalEdges",
        "impLinks",
        "chains",
        "clusters",
    ] {
        assert_eq!(view[field], json!([]), "{field}");
    }
    for field in ["sessions", "fileSources", "nodeSessions"] {
        assert_eq!(view[field], json!({}), "{field}");
    }

    // TS empty fold: zero dollars, zeroed stages, tokens objects empty
    // (every ZERO_TOKENS field undefined → omitted, cost-summary.ts:86-94).
    let costs = app.graph_costs();
    assert_eq!(costs["totalDollars"].as_f64(), Some(0.0));
    assert_eq!(costs["unpricedRuns"], 0);
    assert_eq!(costs["runs"], json!([]));
    assert!(!costs.as_object().unwrap().contains_key("subscriptionRuns"));
    for stage in ["extraction", "audit"] {
        let s = &costs["stages"][stage];
        assert_eq!(s["dollars"].as_f64(), Some(0.0), "{stage}");
        assert_eq!(s["runs"], 0, "{stage}");
        assert_eq!(s["unpricedRuns"], 0, "{stage}");
        assert_eq!(s["tokens"], json!({}), "{stage} tokens");
    }

    assert_eq!(app.graph_status(), json!({"runs": []}));
    assert_eq!(app.graph_revision(), 0.0, "no graph files yet");
}

// parity: tests/session-clusters.test.ts:150-195,326-360 — labels, the ≥3
// hull rule counting propositions, imp attachment after the filter.
#[tokio::test]
async fn small_graph_clusters_labels_and_imp_attachment() {
    let (app, _dir, data_dir) = app_with().await;
    seed_chat(&data_dir, "chat_cl", "Learning session");
    seed_chat(&data_dir, "chat_tiny", "tiny");
    let g = graph(&data_dir);
    g.upsert_source(&NotesSource {
        id: "src_notes".into(),
        file_path: "/vault/notes.md".into(),
        imported_at: "2026-09-30T00:00:00.000Z".into(),
        content_fp: None,
        extractions: None,
        extra: Map::new(),
    })
    .unwrap();
    for (id, prov) in [
        ("a", &["chat_cl"][..]),
        ("b", &["chat_cl"][..]),
        ("c", &["chat_cl"][..]),
        ("d", &["src_notes"][..]),
        ("e", &["src_notes"][..]),
        ("f", &["src_notes"][..]),
        ("x", &["chat_tiny"][..]),
        ("y", &["chat_tiny"][..]),
        ("p", &["chat_gone"][..]),
        ("q", &["chat_gone"][..]),
        ("r", &["chat_gone"][..]),
    ] {
        g.append_node(&node(id, prov)).unwrap();
    }
    g.append_chain(&chain("arg_t", &["a", "b"], "c", "chat_cl"))
        .unwrap();
    g.append_chain(&chain("arg_s", &["d"], "e", "src_notes"))
        .unwrap();

    let view = app.graph_view().unwrap();
    assert_eq!(view["propositions"].as_array().unwrap().len(), 11);
    assert_eq!(
        view["nodes"].as_array().unwrap().len(),
        12,
        "11 props + 1 imp node"
    );
    let imp = view["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == "arg_t")
        .expect("imp node");
    assert_eq!(imp["name"], "⟹");
    assert_eq!(imp["aliases"], json!([]));
    assert_eq!(
        keys(imp),
        [
            "id",
            "name",
            "statement",
            "aliases",
            "createdAt",
            "provenance"
        ],
        "GraphNode key order"
    );
    assert_eq!(keys(&imp["provenance"][0]), ["chatId", "messageId"]);
    assert!(imp["statement"].as_str().unwrap().ends_with(" → Name c"));

    let edges: Vec<(String, String)> = view["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["from"].as_str().unwrap().into(),
                e["to"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert!(
        edges.contains(&("d".into(), "e".into())),
        "single-premise collapses to a direct arrow"
    );
    assert!(edges.contains(&("a".into(), "arg_t".into())));
    assert!(edges.contains(&("arg_t".into(), "c".into())));
    let logical: Vec<(String, String)> = view["logicalEdges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["from"].as_str().unwrap().into(),
                e["to"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert!(
        logical.contains(&("a".into(), "c".into())),
        "logical edges contract through the imp"
    );
    assert!(!logical.contains(&("a".into(), "arg_t".into())));

    assert_eq!(view["sessions"]["chat_cl"], "Learning session");
    assert_eq!(
        view["sessions"]["chat_tiny"], "tiny",
        "sessions resolve even when the cluster filters out"
    );
    assert_eq!(view["fileSources"]["src_notes"], "/vault/notes.md");
    assert_eq!(view["nodeSessions"]["a"], json!(["chat_cl"]));
    assert!(
        !view["nodeSessions"].as_object().unwrap().contains_key("p"),
        "gone chats resolve to nothing"
    );

    let clusters = view["clusters"].as_array().unwrap();
    let ids: Vec<&str> = clusters.iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(
        ids,
        ["chat_cl", "chat_gone", "src_notes"],
        "size ties break by id asc; tiny (2 props) filtered"
    );
    let by_id: HashMap<&str, &Value> = clusters
        .iter()
        .map(|c| (c["id"].as_str().unwrap(), c))
        .collect();
    assert_eq!(by_id["chat_cl"]["label"], "Learning session");
    assert_eq!(
        by_id["chat_cl"]["members"],
        json!(["a", "arg_t", "b", "c"]),
        "imp joins after the filter; members sorted"
    );
    assert_eq!(
        by_id["src_notes"]["label"], "notes",
        "file label: basename minus extension"
    );
    assert_eq!(
        by_id["src_notes"]["members"],
        json!(["d", "e", "f"]),
        "single-premise arg_s mints no imp member"
    );
    assert_eq!(
        by_id["chat_gone"]["label"],
        Value::Null,
        "deleted chats keep members, lose the label"
    );
    assert_eq!(keys(by_id["chat_cl"]), ["id", "label", "members"]);
    assert!(!view.as_object().unwrap().contains_key("positions"));
}

fn copy_golden_graph(data_dir: &Path) {
    let src_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../learnharness/tests/fixtures/golden-data/graph");
    let dst = data_dir.join("graph");
    std::fs::create_dir_all(&dst).unwrap();
    for entry in std::fs::read_dir(&src_dir).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), dst.join(entry.file_name())).unwrap();
    }
}

// parity: golden ledger replay — 278 merged propositions + 93 derived imp
// nodes, 379 canvas edges, 286 logical edges (deriveView rules over the
// oracle fixture ledgers).
#[tokio::test]
async fn golden_fixture_view_counts_sessions_and_positions() {
    let (app, _dir, data_dir) = app_with().await;
    copy_golden_graph(&data_dir);
    seed_chat(&data_dir, "chat_musxkzk4_b84ec3f5", "Golden A");
    seed_chat(&data_dir, "chat_munfo08r_8172fd8a", "Golden B");

    let view = app.graph_view().unwrap();
    assert_eq!(view["propositions"].as_array().unwrap().len(), 278);
    assert_eq!(
        view["nodes"].as_array().unwrap().len(),
        371,
        "278 props + 93 imp nodes"
    );
    assert_eq!(
        view["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| n["id"].as_str().unwrap().starts_with("arg_"))
            .count(),
        93
    );
    assert_eq!(view["chains"].as_array().unwrap().len(), 173);
    assert_eq!(view["edges"].as_array().unwrap().len(), 379);
    assert_eq!(view["logicalEdges"].as_array().unwrap().len(), 286);
    assert_eq!(view["impLinks"].as_array().unwrap().len(), 93);

    assert_eq!(
        view["sessions"].as_object().unwrap().len(),
        2,
        "only the seeded chats still exist"
    );
    assert_eq!(view["sessions"]["chat_musxkzk4_b84ec3f5"], "Golden A");
    assert_eq!(view["sessions"]["chat_munfo08r_8172fd8a"], "Golden B");
    assert_eq!(view["fileSources"].as_object().unwrap().len(), 4);
    assert_eq!(view["fileSources"]["src_d29e7ef2599a"], "learn database.md");

    let clusters = view["clusters"].as_array().unwrap();
    assert_eq!(clusters.len(), 9, "9 birth sessions, all ≥3 propositions");
    let total_members: usize = clusters
        .iter()
        .map(|c| c["members"].as_array().unwrap().len())
        .sum();
    assert_eq!(
        total_members, 371,
        "278 propositions + all 93 imp nodes attach to a live community"
    );
    let seeded = clusters
        .iter()
        .find(|c| c["id"] == "chat_musxkzk4_b84ec3f5")
        .unwrap();
    assert_eq!(seeded["label"], "Golden A");
    let file_cluster = clusters
        .iter()
        .find(|c| c["id"] == "src_d29e7ef2599a")
        .unwrap();
    assert_eq!(
        file_cluster["label"], "learn database",
        "sourceFileLabel: basename minus extension"
    );
    for c in clusters {
        let members: Vec<&str> = c["members"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m.as_str().unwrap())
            .collect();
        let mut sorted = members.clone();
        sorted.sort_unstable();
        assert_eq!(members, sorted, "cluster {} members sorted", c["id"]);
    }

    let positions = view["positions"]
        .as_object()
        .expect("positions ledger is non-empty");
    assert_eq!(positions.len(), 371);
    let sample = positions.get("n_465398b5356a").expect("golden position");
    assert!(sample["x"].is_number() && sample["y"].is_number());
}

fn step(input: f64, output: f64) -> CallUsage {
    CallUsage {
        input_tokens: Some(input),
        output_tokens: Some(output),
        cache_read_tokens: Some(0.0),
        reasoning_tokens: Some(0.0),
        ..Default::default()
    }
}

fn run(started_at: i64, model: &str, stats: Option<EmissionStats>) -> ExtractionRunUsage {
    ExtractionRunUsage {
        started_at,
        at: format!("2026-09-30T00:{started_at:02}:00.000Z"),
        duration_ms: 10_000,
        stats,
        stages: ExtractionStages {
            extractor: ExtractionStageUsage {
                model: model.into(),
                steps: vec![step(1_000.0, 200.0)],
                extra: Default::default(),
            },
            auditor: ExtractionStageUsage {
                model: model.into(),
                steps: vec![step(2_000.0, 100.0)],
                extra: Default::default(),
            },
            extra: Default::default(),
        },
        extra: Default::default(),
    }
}

// parity: tests/cost-summary.test.ts fold laws through the assembly seam —
// unpriced counted (never fake zero dollars), subscription separate,
// merged stats on the run row, newest-first recent runs.
#[tokio::test]
async fn costs_assembly_unpriced_subscription_and_priced() {
    let (app, _dir, data_dir) = app_with().await;
    seed_chat(&data_dir, "chat_costs", "Cost chat");
    let chats = lh_store::ChatStore::new(&data_dir);
    let stats = EmissionStats {
        nodes: 3,
        chains: Some(2),
        dropped_chains: None,
        extra: Map::new(),
    };
    assert!(
        chats
            .append_extraction_usage("chat_costs", &run(100, "fixture:unpriced", Some(stats)))
            .unwrap()
    );
    assert!(
        chats
            .append_extraction_usage("chat_costs", &run(200, "chatgpt:gpt-5", None))
            .unwrap()
    );

    // Unpriced + subscription fold, asserted through the App surface
    // (startup-catalog independent: the fixture model is in no catalog
    // and subscription models never price).
    let costs = app.graph_costs();
    assert_eq!(costs["totalDollars"].as_f64(), Some(0.0));
    assert_eq!(
        costs["unpricedRuns"], 1,
        "only the fully-unpriced run counts"
    );
    assert_eq!(costs["subscriptionRuns"], 2);
    assert_eq!(costs["subscriptionProviders"], json!(["ChatGPT"]));
    assert_eq!(costs["stages"]["extraction"]["runs"], 2);
    assert_eq!(costs["stages"]["extraction"]["unpricedRuns"], 1);
    assert_eq!(costs["stages"]["extraction"]["subscriptionRuns"], 1);
    assert_eq!(
        costs["stages"]["extraction"]["tokens"]["inputTokens"].as_f64(),
        Some(2000.0),
        "extractor steps only: 2 runs × 1000"
    );
    assert_eq!(
        costs["stages"]["extraction"]["tokens"]["cacheWriteTokens"].as_f64(),
        Some(0.0),
        "merged stage tokens materialize zeros"
    );

    // Add a priced notes-source run; price through an injected catalog.
    let g = graph(&data_dir);
    g.upsert_source(&NotesSource {
        id: "src_costs".into(),
        file_path: "/vault/cost notes.md".into(),
        imported_at: "2026-09-30T00:00:00.000Z".into(),
        content_fp: None,
        extractions: None,
        extra: Map::new(),
    })
    .unwrap();
    assert!(
        g.append_source_usage(
            "src_costs",
            &run(
                300,
                "openrouter:z-ai/glm-5.3-flash",
                Some(EmissionStats {
                    nodes: 1,
                    chains: Some(0),
                    dropped_chains: None,
                    extra: Map::new(),
                })
            ),
        )
        .is_ok()
    );

    let catalog = PriceCatalog::from_costs([(
        "openrouter:z-ai/glm-5.3-flash".to_string(),
        ModelCost {
            input: 0.15,
            output: 0.5,
            cache_read: 0.03,
            cache_write: 0.0,
            image_output: None,
            tiers: None,
        },
    )]);
    let costs = app.graph_costs_with_catalog(&catalog);
    assert_eq!(
        keys(&costs),
        [
            "subscriptionRuns",
            "subscriptionProviders",
            "totalDollars",
            "unpricedRuns",
            "stages",
            "runs"
        ]
    );
    // glm rates: extractor step 1000×0.15/1e6 + 200×0.5/1e6 = 0.00025;
    // auditor step 2000×0.15/1e6 + 100×0.5/1e6 = 0.00035. Only the source
    // run prices; fixture is unpriced, chatgpt is subscription.
    let total = costs["totalDollars"].as_f64().unwrap();
    assert!((total - 0.0006).abs() < 1e-12, "totalDollars {total}");
    let ext = costs["stages"]["extraction"]["dollars"].as_f64().unwrap();
    assert!((ext - 0.00025).abs() < 1e-12, "extraction dollars {ext}");
    assert_eq!(
        keys(&costs["stages"]["extraction"]),
        [
            "dollars",
            "unpricedRuns",
            "runs",
            "tokens",
            "subscriptionRuns",
            "subscriptionProviders"
        ]
    );

    let runs = costs["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 3);
    let titles: Vec<&str> = runs.iter().map(|r| r["title"].as_str().unwrap()).collect();
    assert_eq!(
        titles,
        ["/vault/cost notes.md", "Cost chat", "Cost chat"],
        "newest first"
    );
    // Subscription run (middle): both stages subscription → dollars null
    // but NOT an unpriced run (cost-summary.ts:183).
    let sub = &runs[1];
    assert_eq!(sub["subscriptionRuns"], 2);
    assert_eq!(sub["subscriptionProviders"], json!(["ChatGPT"]));
    assert_eq!(sub["dollars"], Value::Null);
    assert!(
        !sub.as_object().unwrap().contains_key("merged"),
        "failed run carries no merged stats"
    );
    // Unpriced run (last): dollars null, merged stats ride along.
    let unpriced = &runs[2];
    assert_eq!(unpriced["dollars"], Value::Null);
    assert_eq!(unpriced["merged"], json!({"nodes": 3, "chains": 2}));
    assert_eq!(unpriced["tokens"]["inputTokens"].as_f64(), Some(3000.0));
    assert_eq!(
        keys(&unpriced["tokens"]),
        [
            "inputTokens",
            "outputTokens",
            "cacheReadTokens",
            "reasoningTokens"
        ],
        "sumSteps order: 1h split omitted when absent"
    );
    assert_eq!(costs["unpricedRuns"], 1);
}

// parity: graphRevision (server/graph.ts:57-73) — max mtime across the
// ledgers + positions; status route carries runs only (no revision key).
#[tokio::test]
async fn status_and_revision_after_writes() {
    let (app, _dir, data_dir) = app_with().await;
    let g = graph(&data_dir);
    g.append_node(&node("n_rev", &["chat_rev"])).unwrap();

    let mut expected = 0.0f64;
    for name in [
        "nodes.jsonl",
        "chains.jsonl",
        "sessions.jsonl",
        "coverage.jsonl",
        "positions.json",
    ] {
        let path = data_dir.join("graph").join(name);
        if let Ok(meta) = std::fs::metadata(&path) {
            if let Ok(modified) = meta.modified() {
                let ms = modified
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_millis() as f64;
                expected = expected.max(ms);
            }
        }
    }
    assert!(expected > 0.0);
    assert_eq!(
        app.graph_revision(),
        expected,
        "revision = max ledger/positions mtime in ms"
    );
    assert_eq!(app.graph_status(), json!({"runs": []}));
}
