//! Graph store parity tests.
//! parity: learnharness/tests/graph.test.ts (ledger store section),
//! learnharness/src/store/graph.ts, graph-format.ts — spec 04 §2.13-§2.14.

use std::fs;
use std::path::Path;

use lh_core::chat::{
    CallUsage, ChatRecord, ExtractionRunUsage, ExtractionStageUsage, ExtractionStages,
};
use lh_core::coverage::CoverageEntry;
use lh_core::graph::{
    ExtractedChain, ExtractedProposition, GraphChain, GraphNode, IdentityLink, LedgerOp,
    NotesSource, Position, ProvenancePoint, SessionFindings,
};
use lh_store::{to_ts_json, to_ts_json_compact, ChatStore, GraphStore, LedgerKind};
use serde_json::{json, Map, Value};

const GOLDEN: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../learnharness/tests/fixtures/golden-data/graph"
);

fn point(chat_id: &str, message_id: &str) -> ProvenancePoint {
    ProvenancePoint {
        chat_id: chat_id.into(),
        message_id: message_id.into(),
        extra: Map::new(),
    }
}

fn usage(started_at: i64, model: &str) -> ExtractionRunUsage {
    ExtractionRunUsage {
        started_at,
        at: "2026-01-01T00:00:00.000Z".into(),
        duration_ms: 42,
        stats: None,
        stages: ExtractionStages {
            extractor: ExtractionStageUsage {
                model: model.into(),
                steps: vec![CallUsage {
                    input_tokens: Some(10.0),
                    output_tokens: Some(5.0),
                    ..Default::default()
                }],
                extra: Map::new(),
            },
            auditor: ExtractionStageUsage {
                model: "unknown".into(),
                steps: vec![],
                extra: Map::new(),
            },
            extra: Map::new(),
        },
        extra: Map::new(),
    }
}

fn source(id: &str, file_path: &str, imported_at: &str) -> NotesSource {
    NotesSource {
        id: id.into(),
        file_path: file_path.into(),
        imported_at: imported_at.into(),
        content_fp: None,
        extractions: None,
        extra: Map::new(),
    }
}

fn compact_lines<I: IntoIterator<Item = Value>>(items: I) -> String {
    let mut out = String::new();
    for value in items {
        out.push_str(&to_ts_json_compact(&value));
        out.push('\n');
    }
    out
}

fn graph_file(dir: &Path, name: &str) -> String {
    fs::read_to_string(dir.join("graph").join(name)).unwrap()
}

// parity: golden ledgers typed round-trip — spec 04 §2.13.
#[test]
fn golden_graph_files_round_trip_through_the_typed_store() {
    let tmp = tempfile::tempdir().unwrap();
    let graph_dir = tmp.path().join("graph");
    fs::create_dir_all(&graph_dir).unwrap();
    for name in [
        "nodes.jsonl",
        "chains.jsonl",
        "coverage.jsonl",
        "sessions.jsonl",
        "sources.json",
        "positions.json",
    ] {
        fs::copy(Path::new(GOLDEN).join(name), graph_dir.join(name)).unwrap();
    }
    let original = |name: &str| fs::read_to_string(Path::new(GOLDEN).join(name)).unwrap();

    let store = GraphStore::new(tmp.path());

    // Ledger lines: typed read -> compact serialize == original bytes.
    let nodes = store.read_nodes().unwrap();
    assert_eq!(nodes.len(), 298);
    assert_eq!(
        compact_lines(nodes.iter().map(|r| serde_json::to_value(r).unwrap())),
        original("nodes.jsonl")
    );

    let chains = store.read_chains().unwrap();
    assert_eq!(chains.len(), 173);
    assert_eq!(
        compact_lines(chains.iter().map(|r| serde_json::to_value(r).unwrap())),
        original("chains.jsonl")
    );

    let coverage = store.read_coverage().unwrap();
    assert_eq!(coverage.len(), 105);
    assert_eq!(
        compact_lines(coverage.iter().map(|r| serde_json::to_value(r).unwrap())),
        original("coverage.jsonl")
    );

    let checkpoints = store.read_checkpoints().unwrap();
    assert_eq!(checkpoints.len(), 8);
    assert_eq!(
        compact_lines(checkpoints.iter().map(|r| serde_json::to_value(r).unwrap())),
        original("sessions.jsonl")
    );

    // Reads never write the stamp.
    assert!(!graph_dir.join("format.json").exists());

    // sources.json: the raw guarded map rewrites byte-identically
    // (legacy contentFp + old usage steps without cacheWrite1hTokens),
    // and so does the typed view.
    let raw_map = store.read_source_map().unwrap();
    assert_eq!(raw_map.len(), 4);
    let typed = store.read_sources().unwrap();
    assert_eq!(typed.len(), 4);
    assert_eq!(typed[0].content_fp.as_deref(), Some("830632dfac338256"));
    let first_run = &typed[0].extractions.as_ref().unwrap()[0];
    assert_eq!(
        first_run.stages.extractor.steps[0].cache_write_1h_tokens,
        None
    );
    let mut rebuilt = Map::new();
    for s in &typed {
        rebuilt.insert(s.id.clone(), serde_json::to_value(s).unwrap());
    }
    assert_eq!(
        to_ts_json(&Value::Object(rebuilt)),
        original("sources.json")
    );
    store.write_source_map(&raw_map).unwrap();
    assert_eq!(
        graph_file(tmp.path(), "sources.json"),
        original("sources.json")
    );

    // positions.json: typed read + write with the original stamp.
    let positions = store.read_positions();
    assert_eq!(positions.len(), 371);
    assert_eq!(
        positions["n_465398b5356a"],
        json!({"x": -452.69105982104526, "y": -589.3541178844017})
    );
    store
        .write_positions(&positions, "2026-10-10T10:29:52.367Z")
        .unwrap();
    assert_eq!(
        graph_file(tmp.path(), "positions.json"),
        original("positions.json")
    );
}

// parity: graph-format.ts:27-61 — stampedVersion / assert / ensure matrix.
#[test]
fn format_stamp_matrix_matches_ts() {
    const STAMP: &str = "{\n\t\"version\": 1\n}\n";
    const REFUSAL: &str = "Graph data is stamped with format version 2, but this build understands only 1. The app is older than its data — upgrade the app before touching the knowledge map.";

    // (file content, stamped_version, assert message or None, ensured?)
    let cases: Vec<(Option<&str>, Option<i64>, Option<&str>)> = vec![
        (None, None, None),
        (Some("{\"version\":1}"), Some(1), None),
        (Some("{\"version\":1.0}"), Some(1), None),
        (Some("{\"version\":0}"), Some(0), None),
        (Some("{\"version\":-1}"), Some(-1), None),
        (Some("{\"version\":2}"), Some(2), Some(REFUSAL)),
        (Some("{\"version\":2.0}"), Some(2), Some(REFUSAL)),
        (Some("{\"version\":1.5}"), None, None),
        (Some("{corrupt"), None, None),
        (Some("{\"version\":\"2\"}"), None, None),
        (Some("5"), None, None),
    ];
    for (content, stamped, refusal) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let graph_dir = tmp.path().join("graph");
        fs::create_dir_all(&graph_dir).unwrap();
        if let Some(content) = content {
            fs::write(graph_dir.join("format.json"), content).unwrap();
        }
        let store = GraphStore::new(tmp.path());
        assert_eq!(store.stamped_version(), stamped, "content {content:?}");
        match (store.assert_format(), refusal) {
            (Ok(()), None) => {}
            (Err(e), Some(message)) => assert_eq!(e.to_string(), message),
            (result, _) => panic!("content {content:?}: assert = {result:?}"),
        }
        let after = match (stamped, content) {
            (Some(_), Some(content)) => {
                // Stamped files are never rewritten.
                store.ensure_format().unwrap();
                assert_eq!(
                    fs::read_to_string(graph_dir.join("format.json")).unwrap(),
                    content
                );
                continue;
            }
            (None, None) => {
                // Genuinely absent: the lazy v1 stamp lands.
                store.ensure_format().unwrap();
                STAMP.to_string()
            }
            (None, Some(content)) => {
                // Deliberate deviation from the TS lazy stamp: a present
                // but unparseable/unstamped stamp (corrupt JSON, a
                // non-integer or non-numeric version, a non-object) is
                // refused, never silently overwritten with v1.
                let err = store.ensure_format().unwrap_err();
                assert!(
                    matches!(err, lh_store::StoreError::Corrupt(_)),
                    "content {content:?}: ensure = {err:?}"
                );
                fs::read_to_string(graph_dir.join("format.json")).unwrap()
            }
            (Some(_), None) => unreachable!("a stamp implies file content"),
        };
        assert_eq!(after, content.unwrap_or(STAMP));
    }

    // A newer stamp refuses ledger reads and leaves every byte untouched.
    let tmp = tempfile::tempdir().unwrap();
    let graph_dir = tmp.path().join("graph");
    fs::create_dir_all(&graph_dir).unwrap();
    let nodes_line = "{\"id\":\"n_1\",\"name\":\"N\",\"statement\":\"S\",\"aliases\":[],\"createdAt\":\"t\",\"provenance\":[]}\n";
    fs::write(graph_dir.join("nodes.jsonl"), nodes_line).unwrap();
    fs::write(graph_dir.join("format.json"), "{\"version\":2}").unwrap();
    let store = GraphStore::new(tmp.path());
    assert_eq!(store.read_nodes().unwrap_err().to_string(), REFUSAL);
    assert_eq!(
        fs::read_to_string(graph_dir.join("nodes.jsonl")).unwrap(),
        nodes_line
    );
    assert_eq!(
        fs::read_to_string(graph_dir.join("format.json")).unwrap(),
        "{\"version\":2}"
    );
}

// parity: graph.test.ts:710-732 — strict reads skip corrupt/foreign lines.
#[test]
fn ledger_reads_skip_corrupt_and_foreign_shaped_lines() {
    let tmp = tempfile::tempdir().unwrap();
    let graph_dir = tmp.path().join("graph");
    fs::create_dir_all(&graph_dir).unwrap();
    let node = |id: &str| {
        format!("{{\"id\":\"{id}\",\"name\":\"N\",\"statement\":\"S\",\"aliases\":[],\"createdAt\":\"t\",\"provenance\":[{{\"chatId\":\"c\",\"messageId\":\"\"}}]}}\n")
    };
    fs::write(
        graph_dir.join("nodes.jsonl"),
        concat!(
            "",
            "\n   \n",
            "{not json}\n",
            "{\"id\":\"legacy\",\"statement\":\"L\",\"description\":\"old\",\"aliases\":[],\"createdAt\":\"t\",\"provenance\":[]}\n",
            "{\"id\":\"badpt\",\"name\":\"N\",\"statement\":\"S\",\"aliases\":[],\"createdAt\":\"t\",\"provenance\":[{\"chatId\":\"c\"}]}\n",
            "{\"id\":\"badalias\",\"name\":\"N\",\"statement\":\"S\",\"aliases\":[1],\"createdAt\":\"t\",\"provenance\":[]}\n",
        ),
    )
    .unwrap();
    // Append the two valid lines after the junk (order preserved).
    use std::io::Write as _;
    let mut f = fs::OpenOptions::new()
        .append(true)
        .open(graph_dir.join("nodes.jsonl"))
        .unwrap();
    write!(f, "{}{}", node("n_good1"), node("n_good2")).unwrap();
    drop(f);

    fs::write(
        graph_dir.join("chains.jsonl"),
        concat!(
            "{\"id\":\"arg_empty\",\"premises\":[],\"conclusion\":\"n_b\",\"createdAt\":\"t\",\"provenance\":[]}\n",
            "{\"id\":\"arg_mixed\",\"premises\":[\"n_a\",1],\"conclusion\":\"n_b\",\"createdAt\":\"t\",\"provenance\":[]}\n",
            "{\"id\":\"arg_good\",\"premises\":[\"n_a\"],\"conclusion\":\"n_b\",\"createdAt\":\"t\",\"provenance\":[]}\n",
        ),
    )
    .unwrap();

    fs::write(
        graph_dir.join("coverage.jsonl"),
        concat!(
            "{\"chatId\":\"c\",\"fp\":\"aa\",\"tokens\":63,\"foldedAt\":\"t\"}\n",
            "{\"chatId\":\"c\",\"fp\":\"bb\",\"tokens\":1.5,\"foldedAt\":\"t\"}\n",
            "{\"chatId\":\"c\",\"fp\":\"cc\",\"tokens\":-1,\"foldedAt\":\"t\"}\n",
            "{\"chatId\":\"c\",\"fp\":\"dd\",\"tokens\":\"63\",\"foldedAt\":\"t\"}\n",
            "{\"chatId\":\"c\",\"fp\":\"ee\",\"tokens\":63.0,\"foldedAt\":\"t\"}\n",
            "{\"chatId\":\"c\",\"tokens\":63,\"foldedAt\":\"t\"}\n",
        ),
    )
    .unwrap();

    fs::write(
        graph_dir.join("sessions.jsonl"),
        concat!(
            "{\"chatId\":\"c\"}\n",
            "{\"chatId\":\"c\",\"foldedAt\":\"t\"}\n",
        ),
    )
    .unwrap();

    let store = GraphStore::new(tmp.path());
    assert_eq!(
        store
            .read_nodes()
            .unwrap()
            .iter()
            .map(|n| n.id.as_str())
            .collect::<Vec<_>>(),
        ["n_good1", "n_good2"]
    );
    assert_eq!(
        store
            .read_chains()
            .unwrap()
            .iter()
            .map(|c| c.id.as_str())
            .collect::<Vec<_>>(),
        ["arg_good"]
    );
    assert_eq!(
        store
            .read_coverage()
            .unwrap()
            .iter()
            .map(|e| e.fp.as_str())
            .collect::<Vec<_>>(),
        ["aa", "ee"],
        "fractional/negative/string tokens skip (delegated); integral 63.0 converts"
    );
    assert_eq!(store.read_checkpoints().unwrap().len(), 1);

    // Missing ledgers read as empty.
    let fresh = tempfile::tempdir().unwrap();
    let store = GraphStore::new(fresh.path());
    assert!(store.read_nodes().unwrap().is_empty());
    assert!(store.read_chains().unwrap().is_empty());
    assert!(store.read_coverage().unwrap().is_empty());
    assert!(store.read_checkpoints().unwrap().is_empty());
}

// parity: graph.ts:54-58 appendLine; torn-tail repair is delegated.
#[test]
fn append_line_stamps_compacts_and_repairs_torn_tails() {
    let tmp = tempfile::tempdir().unwrap();
    let store = GraphStore::new(tmp.path());
    let node = GraphNode {
        id: "n_1".into(),
        name: "Café \"x\"".into(),
        statement: "S".into(),
        aliases: vec![],
        created_at: "t".into(),
        provenance: vec![point("c", "")],
        extra: Map::new(),
    };
    store.append_node(&node).unwrap();
    assert_eq!(
        graph_file(tmp.path(), "format.json"),
        "{\n\t\"version\": 1\n}\n",
        "the first append lays the lazy stamp"
    );
    assert_eq!(
        graph_file(tmp.path(), "nodes.jsonl"),
        "{\"id\":\"n_1\",\"name\":\"Café \\\"x\\\"\",\"statement\":\"S\",\"aliases\":[],\"createdAt\":\"t\",\"provenance\":[{\"chatId\":\"c\",\"messageId\":\"\"}]}\n"
    );

    // Torn tail: a valid line with no trailing newline gets one inserted
    // before the next append (delegated deviation).
    let line1 = "{\"id\":\"n_a\",\"name\":\"A\",\"statement\":\"S\",\"aliases\":[],\"createdAt\":\"t\",\"provenance\":[]}";
    let graph_dir = tmp.path().join("graph");
    fs::write(graph_dir.join("chains.jsonl"), line1).unwrap();
    store
        .append_line(LedgerKind::Chains, &json!({"id": "arg_1", "premises": ["n_a"], "conclusion": "n_b", "createdAt": "t", "provenance": []}))
        .unwrap();
    assert_eq!(
        graph_file(tmp.path(), "chains.jsonl"),
        format!("{line1}\n{{\"id\":\"arg_1\",\"premises\":[\"n_a\"],\"conclusion\":\"n_b\",\"createdAt\":\"t\",\"provenance\":[]}}\n")
    );

    // Empty file: no leading newline.
    fs::write(graph_dir.join("coverage.jsonl"), "").unwrap();
    store
        .append_coverage(&CoverageEntry {
            chat_id: "c".into(),
            fp: "aa".into(),
            tokens: 1,
            folded_at: "t".into(),
        })
        .unwrap();
    assert_eq!(
        graph_file(tmp.path(), "coverage.jsonl"),
        "{\"chatId\":\"c\",\"fp\":\"aa\",\"tokens\":1,\"foldedAt\":\"t\"}\n"
    );

    // Deliberate deviation from the TS parity quirk (appendLine ensured
    // but never asserted, so appending into a newer-stamped dir
    // succeeded): appends now assert first, so a v2 dir refuses the
    // write and stays byte-identical.
    let tmp2 = tempfile::tempdir().unwrap();
    let dir2 = tmp2.path().join("graph");
    fs::create_dir_all(&dir2).unwrap();
    fs::write(dir2.join("format.json"), "{\"version\":2}").unwrap();
    let store2 = GraphStore::new(tmp2.path());
    assert_eq!(
        store2
            .append_coverage(&CoverageEntry {
                chat_id: "c".into(),
                fp: "aa".into(),
                tokens: 1,
                folded_at: "t".into(),
            })
            .unwrap_err()
            .to_string(),
        "Graph data is stamped with format version 2, but this build understands only 1. The app is older than its data — upgrade the app before touching the knowledge map."
    );
    assert_eq!(
        fs::read_to_string(dir2.join("format.json")).unwrap(),
        "{\"version\":2}"
    );
    assert!(
        !dir2.join("coverage.jsonl").exists(),
        "the refused append wrote nothing"
    );
    // rewriteLedgers asserts too (but still never ensures the stamp).
    assert!(store2
        .rewrite_ledgers(&[(LedgerKind::Nodes, &[json!({"id": "n_x"})])])
        .is_err());
    assert!(!dir2.join("nodes.jsonl").exists());
}

// parity: graph.ts:212-233 rewriteLedgers — caller order, atomic per
// file, leftover temps removed, no stamp involvement.
#[test]
fn rewrite_ledgers_replaces_in_caller_order_and_cleans_temps() {
    let tmp = tempfile::tempdir().unwrap();
    let graph_dir = tmp.path().join("graph");
    fs::create_dir_all(&graph_dir).unwrap();
    fs::write(graph_dir.join("nodes.jsonl"), "old-node\n").unwrap();
    fs::write(graph_dir.join("chains.jsonl.tmp-dead"), "stale").unwrap();
    fs::write(graph_dir.join("nodes.jsonl.tmp-dead"), "stale").unwrap();

    let store = GraphStore::new(tmp.path());
    let chain1 = json!({"id": "arg_1", "premises": ["n_a"], "conclusion": "n_b", "createdAt": "t", "provenance": []});
    let chain2 = json!({"id": "arg_2", "premises": ["n_b"], "conclusion": "n_c", "createdAt": "t", "provenance": []});
    store
        .rewrite_ledgers(&[
            (LedgerKind::Chains, &[chain1, chain2]),
            (LedgerKind::Nodes, &[]),
        ])
        .unwrap();
    assert_eq!(
        graph_file(tmp.path(), "chains.jsonl"),
        "{\"id\":\"arg_1\",\"premises\":[\"n_a\"],\"conclusion\":\"n_b\",\"createdAt\":\"t\",\"provenance\":[]}\n{\"id\":\"arg_2\",\"premises\":[\"n_b\"],\"conclusion\":\"n_c\",\"createdAt\":\"t\",\"provenance\":[]}\n"
    );
    assert_eq!(
        graph_file(tmp.path(), "nodes.jsonl"),
        "",
        "empty array writes an empty file"
    );
    assert!(!graph_dir.join("chains.jsonl.tmp-dead").exists());
    assert!(!graph_dir.join("nodes.jsonl.tmp-dead").exists());
    assert!(
        !graph_dir.join("format.json").exists(),
        "rewriteLedgers asserts but never ensures the stamp"
    );

    // The typed chains rewrite lands the same bytes.
    let typed = vec![GraphChain {
        id: "arg_9".into(),
        premises: vec!["n_a".into()],
        conclusion: "n_b".into(),
        created_at: "t".into(),
        provenance: vec![],
        extra: Map::new(),
    }];
    store.rewrite_chains(&typed).unwrap();
    assert_eq!(
        graph_file(tmp.path(), "chains.jsonl"),
        "{\"id\":\"arg_9\",\"premises\":[\"n_a\"],\"conclusion\":\"n_b\",\"createdAt\":\"t\",\"provenance\":[]}\n"
    );
}

// parity: graph.ts:271-297 sources map laws.
#[test]
fn sources_map_guards_upsert_usage_and_delete() {
    // Corrupt reads as {}; the next write persists only what was read.
    let tmp = tempfile::tempdir().unwrap();
    let graph_dir = tmp.path().join("graph");
    fs::create_dir_all(&graph_dir).unwrap();
    fs::write(graph_dir.join("sources.json"), "{oops").unwrap();
    let store = GraphStore::new(tmp.path());
    assert!(store.read_source_map().unwrap().is_empty());
    store.upsert_source(&source("src_a", "a.md", "t1")).unwrap();
    assert!(
        graph_dir.join("format.json").exists(),
        "writeSourceMap ensures the stamp"
    );
    let after_corrupt = store.read_sources().unwrap();
    assert_eq!(after_corrupt.len(), 1);
    assert_eq!(after_corrupt[0].file_path, "a.md");

    // Invalid entries drop on read.
    fs::write(
        graph_dir.join("sources.json"),
        concat!(
            "{\n",
            "\t\"src_good\": {\"id\": \"src_good\", \"filePath\": \"g.md\", \"importedAt\": \"t0\"},\n",
            "\t\"src_badtype\": {\"id\": 7, \"filePath\": \"b.md\", \"importedAt\": \"t0\"},\n",
            "\t\"src_missing\": {\"id\": \"src_missing\", \"importedAt\": \"t0\"},\n",
            "\t\"src_string\": \"nope\"\n",
            "}"
        ),
    )
    .unwrap();
    let map = store.read_source_map().unwrap();
    assert_eq!(map.keys().collect::<Vec<_>>(), ["src_good"]);

    // upsertSource keeps the existing extractions log verbatim (raw),
    // replaces every other field (old contentFp dies with no new one).
    let mut seeded = Map::new();
    let mut entry = Map::new();
    entry.insert("id".into(), json!("src_good"));
    entry.insert("filePath".into(), json!("old.md"));
    entry.insert("importedAt".into(), json!("t0"));
    entry.insert("contentFp".into(), json!("legacfp"));
    entry.insert(
        "extractions".into(),
        json!([{"startedAt": 5, "at": "t", "durationMs": 1, "futureKey": true, "stages": {"extractor": {"model": "m", "steps": []}, "auditor": {"model": "m", "steps": []}}}]),
    );
    seeded.insert("src_good".into(), Value::Object(entry));
    store.write_source_map(&seeded).unwrap();
    store
        .upsert_source(&source("src_good", "new.md", "t9"))
        .unwrap();
    let raw = store.read_source_map().unwrap();
    let good = &raw["src_good"];
    assert_eq!(good["filePath"], json!("new.md"));
    assert_eq!(good["importedAt"], json!("t9"));
    assert!(
        good.get("contentFp").is_none(),
        "spread replaces the whole record but extractions"
    );
    assert_eq!(
        good["extractions"][0]["futureKey"],
        json!(true),
        "the log rides verbatim"
    );
    assert_eq!(good["extractions"][0]["startedAt"], json!(5));

    // appendSourceUsage: idempotent per startedAt; unknown id no-ops
    // without writing.
    store
        .append_source_usage("src_good", &usage(100, "p:m"))
        .unwrap();
    store
        .append_source_usage("src_good", &usage(100, "p:other"))
        .unwrap();
    let raw = store.read_source_map().unwrap();
    let runs = raw["src_good"]["extractions"].as_array().unwrap();
    assert_eq!(
        runs.len(),
        2,
        "seeded entry + one appended; the duplicate did not land"
    );
    assert_eq!(runs[1]["startedAt"], json!(100));
    assert_eq!(runs[1]["stages"]["extractor"]["model"], json!("p:m"));
    let bytes_before = graph_file(tmp.path(), "sources.json");
    store
        .append_source_usage("src_absent", &usage(1, "p:m"))
        .unwrap();
    assert_eq!(graph_file(tmp.path(), "sources.json"), bytes_before);

    // deleteSources: empty/unknown write nothing; a hit removes and
    // cleans leftover temps; remaining order preserved.
    store.upsert_source(&source("src_b", "b.md", "t")).unwrap();
    store.upsert_source(&source("src_c", "c.md", "t")).unwrap();
    fs::write(graph_dir.join("sources.json.tmp-dead"), "stale").unwrap();
    let bytes_before = graph_file(tmp.path(), "sources.json");
    assert_eq!(store.delete_sources::<String>(&[]).unwrap(), 0);
    assert_eq!(
        store.delete_sources(&["src_absent".to_string()]).unwrap(),
        0
    );
    assert_eq!(
        graph_file(tmp.path(), "sources.json"),
        bytes_before,
        "no-op deletes never write"
    );
    assert_eq!(
        store
            .delete_sources(&[
                "src_b".to_string(),
                "src_absent".to_string(),
                "src_b".to_string()
            ])
            .unwrap(),
        1
    );
    let raw = store.read_source_map().unwrap();
    assert_eq!(
        raw.keys().collect::<Vec<_>>(),
        ["src_good", "src_c"],
        "remaining entries keep their order"
    );
    assert!(!graph_dir.join("sources.json.tmp-dead").exists());
}

// parity: graph.ts:241-267 positions — stamp-exempt, extras dropped.
#[test]
fn positions_read_write_and_stamp_exemption() {
    let tmp = tempfile::tempdir().unwrap();
    let graph_dir = tmp.path().join("graph");
    fs::create_dir_all(&graph_dir).unwrap();
    let store = GraphStore::new(tmp.path());
    assert!(
        store.read_positions().is_empty(),
        "missing file reads as {{}}"
    );
    fs::write(graph_dir.join("positions.json"), "{oops").unwrap();
    assert!(store.read_positions().is_empty(), "corrupt reads as {{}}");

    fs::write(
        graph_dir.join("positions.json"),
        "{\"positions\":{\"n_good\":{\"x\":1,\"y\":2,\"z\":9},\"n_bad\":{\"x\":\"1\",\"y\":2}},\"updatedAt\":\"t\"}",
    )
    .unwrap();
    let positions = store.read_positions();
    assert_eq!(positions.len(), 1);
    assert_eq!(
        positions["n_good"],
        json!({"x": 1, "y": 2}),
        "rebuilt as exactly {{x, y}}"
    );

    // Even a newer format stamp never refuses positions (rebuildable).
    fs::write(graph_dir.join("format.json"), "{\"version\":99}").unwrap();
    assert_eq!(store.read_positions().len(), 1);
    fs::remove_file(graph_dir.join("format.json")).unwrap();

    let mut map = Map::new();
    map.insert("n_1".to_string(), json!({"x": -1.5, "y": 2}));
    store
        .write_positions(&map, "2026-01-01T00:00:00.000Z")
        .unwrap();
    assert_eq!(
        graph_file(tmp.path(), "positions.json"),
        concat!(
            "{\n\t\"positions\": {\n\t\t\"n_1\": {\n\t\t\t\"x\": -1.5,\n\t\t\t\"y\": 2\n\t\t}\n\t},\n",
            "\t\"updatedAt\": \"2026-01-01T00:00:00.000Z\"\n}"
        ),
        "tab-indented pretty, no trailing newline"
    );
    assert!(
        !graph_dir.join("format.json").exists(),
        "positions never touch the stamp"
    );

    store
        .write_positions_typed(
            &[("n_2".into(), Position { x: 3.0, y: -4.25 })],
            "2026-01-02T00:00:00.000Z",
        )
        .unwrap();
    assert_eq!(
        store.read_positions_typed(),
        vec![("n_2".to_string(), Position { x: 3.0, y: -4.25 })]
    );
}

// parity: graph.ts:301-315 — the adapter-load legacy purge.
#[test]
fn legacy_ledgers_are_purged_at_construction() {
    let tmp = tempfile::tempdir().unwrap();
    let graph_dir = tmp.path().join("graph");
    fs::create_dir_all(&graph_dir).unwrap();
    fs::write(graph_dir.join("edges.jsonl"), "old\n").unwrap();
    fs::write(graph_dir.join("events.jsonl"), "old\n").unwrap();
    fs::write(graph_dir.join("nodes.jsonl"), "keep\n").unwrap();
    let _store = GraphStore::new(tmp.path());
    assert!(!graph_dir.join("edges.jsonl").exists());
    assert!(!graph_dir.join("events.jsonl").exists());
    assert!(graph_dir.join("nodes.jsonl").exists());
}

// parity: store/chats.ts:172-179 appendExtractionUsage.
#[test]
fn append_extraction_usage_is_idempotent_per_started_at() {
    let tmp = tempfile::tempdir().unwrap();
    let chats = ChatStore::new(tmp.path());
    let record = ChatRecord::new(
        "chat_1".into(),
        "T".into(),
        "2026-01-01T00:00:00.000Z".into(),
    );
    chats.save(&record).unwrap();
    let file = tmp.path().join("chats").join("chat_1.json");

    assert!(chats
        .append_extraction_usage("chat_1", &usage(100, "p:m"))
        .unwrap());
    let loaded = chats.load("chat_1").unwrap().unwrap();
    let runs = loaded.0["extractions"].as_array().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["startedAt"], json!(100));
    assert_eq!(runs[0]["stages"]["extractor"]["model"], json!("p:m"));
    assert!(
        runs[0].get("stats").is_none(),
        "a failed run carries no stats key"
    );

    let bytes_before = fs::read(&file).unwrap();
    assert!(!chats
        .append_extraction_usage("chat_1", &usage(100, "p:other"))
        .unwrap());
    assert_eq!(
        fs::read(&file).unwrap(),
        bytes_before,
        "a duplicate writes nothing"
    );

    assert!(chats
        .append_extraction_usage("chat_1", &usage(101, "p:m"))
        .unwrap());
    let loaded = chats.load("chat_1").unwrap().unwrap();
    assert_eq!(loaded.0["extractions"].as_array().unwrap().len(), 2);
    assert_eq!(
        loaded.updated_at(),
        "2026-01-01T00:00:00.000Z",
        "updatedAt never bumps"
    );

    // An integral float spelling of startedAt (100.0) still dedupes,
    // as JS `===` on numbers would.
    let text = fs::read_to_string(&file).unwrap();
    let floated = text.replacen("\"startedAt\": 100", "\"startedAt\": 100.0", 1);
    assert_ne!(floated, text, "the float respelling landed");
    fs::write(&file, &floated).unwrap();
    assert!(!chats
        .append_extraction_usage("chat_1", &usage(100, "p:float"))
        .unwrap());
    assert_eq!(fs::read(&file).unwrap(), floated.as_bytes());

    let missing = chats.append_extraction_usage("chat_missing", &usage(1, "p:m"));
    assert_eq!(
        missing.unwrap_err().to_string(),
        "Chat not found: chat_missing"
    );
    assert!(chats
        .append_extraction_usage("bad/id", &usage(1, "p:m"))
        .is_err());
}

// Integration: lh-core's merge plan applied through the store in op
// order reproduces the TS writer (graph.ts:149-290).
#[test]
fn merge_plan_applies_through_the_store_in_ts_write_order() {
    let tmp = tempfile::tempdir().unwrap();
    let store = GraphStore::new(tmp.path());
    for id in ["n_a", "n_b", "n_c", "n_x", "n_y"] {
        store
            .append_node(&GraphNode {
                id: id.into(),
                name: id.to_uppercase(),
                statement: format!("statement of {id}"),
                aliases: vec![],
                created_at: "2026-09-30T00:00:00.000Z".into(),
                provenance: vec![point("chat_1", "m0")],
                extra: Map::new(),
            })
            .unwrap();
    }
    let seed = |id: &str, premises: &[&str], conclusion: &str, created: &str| GraphChain {
        id: id.into(),
        premises: premises.iter().map(|p| p.to_string()).collect(),
        conclusion: conclusion.into(),
        created_at: created.into(),
        provenance: vec![point("chat_1", "")],
        extra: Map::new(),
    };
    store
        .append_chain(&seed(
            "arg_1",
            &["n_a", "n_b"],
            "n_x",
            "2026-09-30T01:00:00.000Z",
        ))
        .unwrap();
    store
        .append_chain(&seed(
            "arg_2",
            &["n_x", "n_c"],
            "n_y",
            "2026-09-30T02:00:00.000Z",
        ))
        .unwrap();

    let existing_nodes = store.read_nodes().unwrap();
    let existing_chains = store.read_chains().unwrap();
    let findings = SessionFindings {
        propositions: vec![ExtractedProposition {
            id: "p_new".into(),
            name: "New".into(),
            statement: "A fresh proposition.".into(),
            aliases: vec![],
            message_id: Some("m1".into()),
        }],
        chains: vec![ExtractedChain {
            premises: vec!["n_a".into(), "n_b".into(), "n_c".into()],
            conclusion: "n_y".into(),
        }],
    };
    let verdicts: Vec<IdentityLink> = vec![];
    let coverage = vec![CoverageEntry {
        chat_id: "chat_1".into(),
        fp: "aa".into(),
        tokens: 7,
        folded_at: "2026-09-30T03:00:00.000Z".into(),
    }];
    let mut counter = 0u32;
    let mut ids = |prefix: &str| {
        counter += 1;
        format!("{prefix}{counter:012x}")
    };
    let plan = lh_core::graph::merge_findings_plan(
        &existing_nodes,
        &existing_chains,
        &findings,
        &verdicts,
        "chat_1",
        "unused-on-chat-door",
        Some(&coverage),
        "2026-09-30T03:00:00.000Z",
        &mut ids,
    );
    assert_eq!(plan.stats.nodes, 1);
    assert_eq!(plan.stats.chains, Some(1));
    assert_eq!(plan.stats.dropped_chains, Some(1));

    for op in &plan.ops {
        match op {
            LedgerOp::AppendNode(node) => store.append_node(node).unwrap(),
            LedgerOp::AppendChain(chain) => store.append_chain(chain).unwrap(),
            LedgerOp::RewriteChains(chains) => store.rewrite_chains(chains).unwrap(),
            LedgerOp::AppendCoverage(entry) => store.append_coverage(entry).unwrap(),
            LedgerOp::AppendCheckpoint(cp) => store.append_checkpoint(cp).unwrap(),
        }
    }

    let nodes = store.read_nodes().unwrap();
    assert_eq!(nodes.len(), 6);
    let created = nodes.iter().find(|n| n.id.starts_with("n_000")).unwrap();
    assert_eq!(created.provenance, vec![point("chat_1", "m1")]);
    let chains = store.read_chains().unwrap();
    assert_eq!(
        chains.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["arg_1", "arg_2"],
        "the redundant arrival was appended then simplified away"
    );
    assert_eq!(store.read_coverage().unwrap(), coverage);
    assert!(
        store.read_checkpoints().unwrap().is_empty(),
        "chat door writes no checkpoint"
    );
}

// ─── graph deletion (DEL1): pure plans applied through the store ─────────────
// parity: learnharness/tests/graph.test.ts:774-1151 (deletion sections),
// learnharness/src/core/graph-deletion.ts — spec 04 §2.15.

use std::collections::HashSet;
use std::time::UNIX_EPOCH;

use lh_core::graph::SessionCheckpoint;
use lh_core::graph_deletion::{
    plan_delete_node_traces, plan_delete_sources_traces, ChatDeleteMode, ChatDeletionStats,
    LedgerRewritePlan,
};

const SEED_NODES: &str = concat!(
    "{\"id\":\"n_x\",\"name\":\"Shared core\",\"statement\":\"Shared core statement\",\"aliases\":[\"shared feel\"],\"createdAt\":\"2026-09-23T00:00:00.000Z\",\"provenance\":[{\"chatId\":\"chat_a\",\"messageId\":\"\"}]}\n",
    "{\"id\":\"n_y\",\"name\":\"Solo fact\",\"statement\":\"Solo fact statement\",\"aliases\":[\"solo feel\"],\"createdAt\":\"2026-09-23T00:00:00.000Z\",\"provenance\":[{\"chatId\":\"chat_a\",\"messageId\":\"\"}]}\n",
    "{\"id\":\"n_x\",\"name\":\"Shared again\",\"statement\":\"Shared core, rephrased\",\"aliases\":[\"B phrasing\"],\"createdAt\":\"2026-09-23T00:01:00.000Z\",\"provenance\":[{\"chatId\":\"chat_b\",\"messageId\":\"\"}]}\n",
    "{\"id\":\"n_z\",\"name\":\"B extra\",\"statement\":\"B extra statement\",\"aliases\":[\"b extra feel\"],\"createdAt\":\"2026-09-23T00:01:00.000Z\",\"provenance\":[{\"chatId\":\"chat_b\",\"messageId\":\"\"}]}\n",
    "{\"id\":\"n_w\",\"name\":\"Surviving third\",\"statement\":\"Surviving third statement\",\"aliases\":[],\"createdAt\":\"2026-09-23T00:01:30.000Z\",\"provenance\":[{\"chatId\":\"chat_b\",\"messageId\":\"\"}]}\n",
    "{\"id\":\"n_legacy\",\"name\":\"Legacy\",\"statement\":\"Legacy statement\",\"aliases\":[\"legacy feel\"],\"createdAt\":\"2026-09-23T00:00:00.000Z\",\"provenance\":[]}\n",
    "{\"id\":\"n_foreign\",\"name\":\"Foreign\",\"statement\":\"Foreign statement\",\"aliases\":[\"foreign feel\"],\"createdAt\":\"2026-09-23T00:00:00.000Z\",\"provenance\":[{\"chatId\":\"chat_foreign\",\"messageId\":\"\"}]}\n",
    "{\"id\":\"n_mixed\",\"name\":\"Mixed\",\"statement\":\"Mixed statement\",\"aliases\":[\"mixed feel\"],\"createdAt\":\"2026-09-23T00:00:30.000Z\",\"provenance\":[{\"chatId\":\"chat_a\",\"messageId\":\"m1\"},{\"chatId\":\"chat_b\",\"messageId\":\"m2\"}]}\n",
);

/// After deleting chat_a in delete-nodes mode: the shared node's create
/// line keeps identity with aliases+provenance stripped, the orphan
/// dies, session B's link and all foreign/legacy lines ride verbatim,
/// the mixed line keeps only chat_b's point.
const EXPECTED_NODES_AFTER_DELETE_NODES: &str = concat!(
    "{\"id\":\"n_x\",\"name\":\"Shared core\",\"statement\":\"Shared core statement\",\"aliases\":[],\"createdAt\":\"2026-09-23T00:00:00.000Z\",\"provenance\":[]}\n",
    "{\"id\":\"n_x\",\"name\":\"Shared again\",\"statement\":\"Shared core, rephrased\",\"aliases\":[\"B phrasing\"],\"createdAt\":\"2026-09-23T00:01:00.000Z\",\"provenance\":[{\"chatId\":\"chat_b\",\"messageId\":\"\"}]}\n",
    "{\"id\":\"n_z\",\"name\":\"B extra\",\"statement\":\"B extra statement\",\"aliases\":[\"b extra feel\"],\"createdAt\":\"2026-09-23T00:01:00.000Z\",\"provenance\":[{\"chatId\":\"chat_b\",\"messageId\":\"\"}]}\n",
    "{\"id\":\"n_w\",\"name\":\"Surviving third\",\"statement\":\"Surviving third statement\",\"aliases\":[],\"createdAt\":\"2026-09-23T00:01:30.000Z\",\"provenance\":[{\"chatId\":\"chat_b\",\"messageId\":\"\"}]}\n",
    "{\"id\":\"n_legacy\",\"name\":\"Legacy\",\"statement\":\"Legacy statement\",\"aliases\":[\"legacy feel\"],\"createdAt\":\"2026-09-23T00:00:00.000Z\",\"provenance\":[]}\n",
    "{\"id\":\"n_foreign\",\"name\":\"Foreign\",\"statement\":\"Foreign statement\",\"aliases\":[\"foreign feel\"],\"createdAt\":\"2026-09-23T00:00:00.000Z\",\"provenance\":[{\"chatId\":\"chat_foreign\",\"messageId\":\"\"}]}\n",
    "{\"id\":\"n_mixed\",\"name\":\"Mixed\",\"statement\":\"Mixed statement\",\"aliases\":[\"mixed feel\"],\"createdAt\":\"2026-09-23T00:00:30.000Z\",\"provenance\":[{\"chatId\":\"chat_b\",\"messageId\":\"m2\"}]}\n",
);

const SEED_CHAINS: &str = concat!(
    "{\"id\":\"arg_xy\",\"premises\":[\"n_x\"],\"conclusion\":\"n_y\",\"createdAt\":\"2026-09-23T00:00:00.000Z\",\"provenance\":[{\"chatId\":\"chat_a\",\"messageId\":\"\"}]}\n",
    "{\"id\":\"arg_xz\",\"premises\":[\"n_x\"],\"conclusion\":\"n_z\",\"createdAt\":\"2026-09-23T00:01:00.000Z\",\"provenance\":[{\"chatId\":\"chat_b\",\"messageId\":\"\"}]}\n",
    "{\"id\":\"arg_shared\",\"premises\":[\"n_x\",\"n_z\"],\"conclusion\":\"n_w\",\"createdAt\":\"2026-09-23T00:02:00.000Z\",\"provenance\":[{\"chatId\":\"chat_a\",\"messageId\":\"\"}]}\n",
    "{\"id\":\"arg_shared\",\"premises\":[\"n_x\",\"n_z\"],\"conclusion\":\"n_w\",\"createdAt\":\"2026-09-23T00:02:05.000Z\",\"provenance\":[{\"chatId\":\"chat_b\",\"messageId\":\"\"}]}\n",
    "{\"id\":\"arg_mixed\",\"premises\":[\"n_x\",\"n_w\"],\"conclusion\":\"n_z\",\"createdAt\":\"2026-09-23T00:02:10.000Z\",\"provenance\":[{\"chatId\":\"chat_a\",\"messageId\":\"\"},{\"chatId\":\"chat_b\",\"messageId\":\"\"}]}\n",
    "{\"id\":\"arg_dead\",\"premises\":[\"n_z\",\"n_w\"],\"conclusion\":\"n_x\",\"createdAt\":\"2026-09-23T00:02:15.000Z\",\"provenance\":[{\"chatId\":\"chat_a\",\"messageId\":\"\"}]}\n",
    "{\"id\":\"arg_foreign_empty\",\"premises\":[\"n_w\"],\"conclusion\":\"n_legacy\",\"createdAt\":\"2026-09-23T00:02:20.000Z\",\"provenance\":[]}\n",
    "{\"id\":\"arg_unknown_mixed\",\"premises\":[\"n_ghost\"],\"conclusion\":\"n_z\",\"createdAt\":\"2026-09-23T00:02:25.000Z\",\"provenance\":[{\"chatId\":\"chat_a\",\"messageId\":\"\"},{\"chatId\":\"chat_b\",\"messageId\":\"\"}]}\n",
    "{\"id\":\"arg_unknown_foreign\",\"premises\":[\"n_ghost2\"],\"conclusion\":\"n_z\",\"createdAt\":\"2026-09-23T00:02:30.000Z\",\"provenance\":[{\"chatId\":\"chat_b\",\"messageId\":\"\"}]}\n",
);

const EXPECTED_CHAINS_AFTER_DELETE_NODES: &str = concat!(
    "{\"id\":\"arg_xz\",\"premises\":[\"n_x\"],\"conclusion\":\"n_z\",\"createdAt\":\"2026-09-23T00:01:00.000Z\",\"provenance\":[{\"chatId\":\"chat_b\",\"messageId\":\"\"}]}\n",
    "{\"id\":\"arg_shared\",\"premises\":[\"n_x\",\"n_z\"],\"conclusion\":\"n_w\",\"createdAt\":\"2026-09-23T00:02:05.000Z\",\"provenance\":[{\"chatId\":\"chat_b\",\"messageId\":\"\"}]}\n",
    "{\"id\":\"arg_mixed\",\"premises\":[\"n_x\",\"n_w\"],\"conclusion\":\"n_z\",\"createdAt\":\"2026-09-23T00:02:10.000Z\",\"provenance\":[{\"chatId\":\"chat_b\",\"messageId\":\"\"}]}\n",
    "{\"id\":\"arg_foreign_empty\",\"premises\":[\"n_w\"],\"conclusion\":\"n_legacy\",\"createdAt\":\"2026-09-23T00:02:20.000Z\",\"provenance\":[]}\n",
    "{\"id\":\"arg_unknown_mixed\",\"premises\":[\"n_ghost\"],\"conclusion\":\"n_z\",\"createdAt\":\"2026-09-23T00:02:25.000Z\",\"provenance\":[{\"chatId\":\"chat_b\",\"messageId\":\"\"}]}\n",
    "{\"id\":\"arg_unknown_foreign\",\"premises\":[\"n_ghost2\"],\"conclusion\":\"n_z\",\"createdAt\":\"2026-09-23T00:02:30.000Z\",\"provenance\":[{\"chatId\":\"chat_b\",\"messageId\":\"\"}]}\n",
);

const SEED_COVERAGE: &str = concat!(
    "{\"chatId\":\"chat_a\",\"fp\":\"chat_a-0\",\"tokens\":10,\"foldedAt\":\"2026-09-23T00:02:00.000Z\"}\n",
    "{\"chatId\":\"chat_a\",\"fp\":\"chat_a-1\",\"tokens\":10,\"foldedAt\":\"2026-09-23T00:02:00.000Z\"}\n",
    "{\"chatId\":\"chat_b\",\"fp\":\"chat_b-0\",\"tokens\":10,\"foldedAt\":\"2026-09-23T00:02:00.000Z\"}\n",
    "{\"chatId\":\"chat_b\",\"fp\":\"chat_b-1\",\"tokens\":10,\"foldedAt\":\"2026-09-23T00:02:00.000Z\"}\n",
);

const EXPECTED_COVERAGE_AFTER: &str = concat!(
    "{\"chatId\":\"chat_b\",\"fp\":\"chat_b-0\",\"tokens\":10,\"foldedAt\":\"2026-09-23T00:02:00.000Z\"}\n",
    "{\"chatId\":\"chat_b\",\"fp\":\"chat_b-1\",\"tokens\":10,\"foldedAt\":\"2026-09-23T00:02:00.000Z\"}\n",
);

const SEED_SESSIONS: &str = concat!(
    "{\"chatId\":\"chat_a\",\"foldedAt\":\"2026-09-23T00:02:00.000Z\"}\n",
    "{\"chatId\":\"chat_b\",\"foldedAt\":\"2026-09-23T00:02:00.000Z\"}\n",
);

const EXPECTED_SESSIONS_AFTER: &str =
    "{\"chatId\":\"chat_b\",\"foldedAt\":\"2026-09-23T00:02:00.000Z\"}\n";

fn seed_positions() -> Vec<(String, Position)> {
    [
        ("n_x", 1.0, 1.0),
        ("n_y", 2.0, 2.0),
        ("n_z", 3.0, 3.0),
        ("n_w", 4.0, 4.0),
        ("n_legacy", 5.0, 5.0),
        ("arg_foreign_empty", 7.0, 7.0),
        ("n_ghost_pos", 9.0, 9.0),
        ("arg_shared", 10.0, 20.0),
        ("arg_mixed", 30.0, 40.0),
        ("arg_dead", 50.0, 60.0),
    ]
    .into_iter()
    .map(|(id, x, y)| (id.to_string(), Position { x, y }))
    .collect()
}

fn seed_two_session_graph(tmp: &Path) -> GraphStore {
    let graph_dir = tmp.join("graph");
    fs::create_dir_all(&graph_dir).unwrap();
    fs::write(graph_dir.join("nodes.jsonl"), SEED_NODES).unwrap();
    fs::write(graph_dir.join("chains.jsonl"), SEED_CHAINS).unwrap();
    fs::write(graph_dir.join("coverage.jsonl"), SEED_COVERAGE).unwrap();
    fs::write(graph_dir.join("sessions.jsonl"), SEED_SESSIONS).unwrap();
    let store = GraphStore::new(tmp);
    store
        .write_positions_typed(&seed_positions(), "2026-09-23T00:03:00.000Z")
        .unwrap();
    store
}

fn mtimes(tmp: &Path) -> Vec<Option<std::time::SystemTime>> {
    [
        "nodes.jsonl",
        "chains.jsonl",
        "coverage.jsonl",
        "sessions.jsonl",
        "positions.json",
    ]
    .into_iter()
    .map(|name| {
        fs::metadata(tmp.join("graph").join(name))
            .and_then(|m| m.modified())
            .ok()
    })
    .collect()
}

fn graph_bytes(tmp: &Path) -> Vec<String> {
    [
        "nodes.jsonl",
        "chains.jsonl",
        "coverage.jsonl",
        "sessions.jsonl",
        "positions.json",
    ]
    .into_iter()
    .map(|name| graph_file(tmp, name))
    .collect()
}

/// parity: graph.test.ts:831-943 — delete-nodes over two sessions,
/// applied through the store executor; byte-exact ledgers, id-set
/// positions law, idempotent second plan.
#[test]
fn delete_nodes_plan_applies_byte_exact_and_idempotently() {
    let tmp = tempfile::tempdir().unwrap();
    let store = seed_two_session_graph(tmp.path());
    let deleted: HashSet<String> = HashSet::from(["chat_a".to_string()]);

    let plan = plan_delete_sources_traces(
        &store.read_nodes().unwrap(),
        &store.read_chains().unwrap(),
        &store.read_coverage().unwrap(),
        &store.read_checkpoints().unwrap(),
        &store.read_positions_typed(),
        &deleted,
        ChatDeleteMode::DeleteNodes,
    );
    assert_eq!(
        plan.stats,
        ChatDeletionStats {
            nodes_removed: 1,
            chains_removed: 3,
            coverage_removed: 2,
            checkpoints_removed: 1,
        }
    );

    // TS order: the one rewriteLedgers call, then the positions write.
    store.apply_rewrite_plan(&plan.rewrite).unwrap();
    if let Some(positions) = &plan.positions {
        store
            .write_positions_typed(positions, "2026-09-23T00:04:00.000Z")
            .unwrap();
    }

    assert_eq!(
        graph_file(tmp.path(), "nodes.jsonl"),
        EXPECTED_NODES_AFTER_DELETE_NODES
    );
    assert_eq!(
        graph_file(tmp.path(), "chains.jsonl"),
        EXPECTED_CHAINS_AFTER_DELETE_NODES
    );
    assert_eq!(
        graph_file(tmp.path(), "coverage.jsonl"),
        EXPECTED_COVERAGE_AFTER
    );
    assert_eq!(
        graph_file(tmp.path(), "sessions.jsonl"),
        EXPECTED_SESSIONS_AFTER
    );
    // Id-set law: n_y and arg_dead pruned; the surviving shared-id and
    // stripped-mixed chains keep their positions (graph.test.ts:882-943).
    assert_eq!(
        store.read_positions_typed(),
        vec![
            ("n_x".to_string(), Position { x: 1.0, y: 1.0 }),
            ("n_z".to_string(), Position { x: 3.0, y: 3.0 }),
            ("n_w".to_string(), Position { x: 4.0, y: 4.0 }),
            ("n_legacy".to_string(), Position { x: 5.0, y: 5.0 }),
            ("arg_foreign_empty".to_string(), Position { x: 7.0, y: 7.0 }),
            ("n_ghost_pos".to_string(), Position { x: 9.0, y: 9.0 }),
            ("arg_shared".to_string(), Position { x: 10.0, y: 20.0 }),
            ("arg_mixed".to_string(), Position { x: 30.0, y: 40.0 }),
        ]
    );
    // No temp leftovers after the atomic rewrites.
    let leftovers: Vec<_> = fs::read_dir(tmp.path().join("graph"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
        .collect();
    assert!(leftovers.is_empty(), "temp leftovers: {leftovers:?}");
    assert!(store.revision() > 0.0);

    // Idempotent: the second plan is empty and applying it changes
    // neither bytes nor mtimes.
    let bytes_before = graph_bytes(tmp.path());
    let mtimes_before = mtimes(tmp.path());
    let again = plan_delete_sources_traces(
        &store.read_nodes().unwrap(),
        &store.read_chains().unwrap(),
        &store.read_coverage().unwrap(),
        &store.read_checkpoints().unwrap(),
        &store.read_positions_typed(),
        &deleted,
        ChatDeleteMode::DeleteNodes,
    );
    assert_eq!(again.stats, ChatDeletionStats::default());
    assert_eq!(again.rewrite, LedgerRewritePlan::default());
    assert_eq!(again.positions, None);
    store.apply_rewrite_plan(&again.rewrite).unwrap();
    assert_eq!(graph_bytes(tmp.path()), bytes_before);
    assert_eq!(mtimes(tmp.path()), mtimes_before);
}

/// parity: graph.test.ts:945-965 — preserve-graph: nodes/chains (and
/// positions) files are NOT rewritten; only the bookkeeping ledgers move.
#[test]
fn preserve_graph_plan_leaves_graph_ledgers_untouched() {
    let tmp = tempfile::tempdir().unwrap();
    let store = seed_two_session_graph(tmp.path());
    let deleted: HashSet<String> = HashSet::from(["chat_a".to_string()]);
    let mtimes_before = mtimes(tmp.path());

    let plan = plan_delete_sources_traces(
        &store.read_nodes().unwrap(),
        &store.read_chains().unwrap(),
        &store.read_coverage().unwrap(),
        &store.read_checkpoints().unwrap(),
        &store.read_positions_typed(),
        &deleted,
        ChatDeleteMode::PreserveGraph,
    );
    assert_eq!(
        plan.stats,
        ChatDeletionStats {
            nodes_removed: 0,
            chains_removed: 0,
            coverage_removed: 2,
            checkpoints_removed: 1,
        }
    );
    assert_eq!(plan.rewrite.nodes, None);
    assert_eq!(plan.rewrite.chains, None);
    assert_eq!(plan.positions, None);

    store.apply_rewrite_plan(&plan.rewrite).unwrap();

    // Byte-identical graph ledgers and positions; mtimes unmoved.
    assert_eq!(graph_file(tmp.path(), "nodes.jsonl"), SEED_NODES);
    assert_eq!(graph_file(tmp.path(), "chains.jsonl"), SEED_CHAINS);
    assert_eq!(
        graph_file(tmp.path(), "coverage.jsonl"),
        EXPECTED_COVERAGE_AFTER
    );
    assert_eq!(
        graph_file(tmp.path(), "sessions.jsonl"),
        EXPECTED_SESSIONS_AFTER
    );
    let after = mtimes(tmp.path());
    assert_eq!(after[0], mtimes_before[0], "nodes.jsonl mtime unmoved");
    assert_eq!(after[1], mtimes_before[1], "chains.jsonl mtime unmoved");
    assert_eq!(after[4], mtimes_before[4], "positions.json mtime unmoved");
    assert_eq!(store.read_positions_typed(), seed_positions());
}

/// parity: graph.test.ts:1053-1097 — node full death and the arg_
/// branch, applied through the executor.
#[test]
fn node_plan_applies_full_death_solo_and_arg_branches() {
    let tmp = tempfile::tempdir().unwrap();
    let graph_dir = tmp.path().join("graph");
    fs::create_dir_all(&graph_dir).unwrap();
    const NODES: &str = concat!(
        "{\"id\":\"n_dead\",\"name\":\"Doomed\",\"statement\":\"Doomed statement\",\"aliases\":[],\"createdAt\":\"2026-09-23T00:00:00.000Z\",\"provenance\":[]}\n",
        "{\"id\":\"n_dead\",\"name\":\"Doomed\",\"statement\":\"Doomed statement\",\"aliases\":[\"doomed, rephrased\"],\"createdAt\":\"2026-09-23T00:00:00.000Z\",\"provenance\":[{\"chatId\":\"chat_node_a\",\"messageId\":\"m1\"}]}\n",
        "{\"id\":\"n_keep\",\"name\":\"Keeper\",\"statement\":\"Keeper statement\",\"aliases\":[],\"createdAt\":\"2026-09-23T00:00:00.000Z\",\"provenance\":[{\"chatId\":\"chat_node_a\",\"messageId\":\"m2\"}]}\n",
        "{\"id\":\"n_solo\",\"name\":\"Solo\",\"statement\":\"Solo statement\",\"aliases\":[],\"createdAt\":\"2026-09-23T00:00:00.000Z\",\"provenance\":[{\"chatId\":\"chat_node_solo\",\"messageId\":\"m1\"}]}\n",
    );
    const CHAINS: &str = concat!(
        "{\"id\":\"arg_dead_keep\",\"premises\":[\"n_dead\"],\"conclusion\":\"n_keep\",\"createdAt\":\"2026-09-23T00:00:00.000Z\",\"provenance\":[{\"chatId\":\"chat_node_a\",\"messageId\":\"m1\"}]}\n",
        "{\"id\":\"arg_keep_dead\",\"premises\":[\"n_keep\"],\"conclusion\":\"n_dead\",\"createdAt\":\"2026-09-23T00:00:00.000Z\",\"provenance\":[{\"chatId\":\"chat_node_b\",\"messageId\":\"m3\"}]}\n",
        "{\"id\":\"arg_keep_other\",\"premises\":[\"n_keep\"],\"conclusion\":\"n_other\",\"createdAt\":\"2026-09-23T00:00:00.000Z\",\"provenance\":[{\"chatId\":\"chat_node_b\",\"messageId\":\"m3\"}]}\n",
    );
    fs::write(graph_dir.join("nodes.jsonl"), NODES).unwrap();
    fs::write(graph_dir.join("chains.jsonl"), CHAINS).unwrap();
    let store = GraphStore::new(tmp.path());
    let pos = |id: &str, x: f64, y: f64| (id.to_string(), Position { x, y });
    store
        .write_positions_typed(
            &[
                pos("n_dead", 1.0, 1.0),
                pos("n_keep", 2.0, 2.0),
                pos("arg_dead_keep", 1.5, 1.5),
                pos("arg_keep_dead", 2.5, 2.5),
                pos("arg_keep_other", 3.5, 3.5),
                pos("n_solo", 6.0, 6.0),
            ],
            "2026-09-23T00:03:00.000Z",
        )
        .unwrap();

    let apply = |store: &GraphStore, plan: &lh_core::graph_deletion::NodePlan| {
        store.apply_rewrite_plan(&plan.rewrite).unwrap();
        if let Some(positions) = &plan.positions {
            store
                .write_positions_typed(positions, "2026-09-23T00:04:00.000Z")
                .unwrap();
        }
    };

    // FULL DEATH: the node and both chains naming it die; the foreign
    // chain and the neighbor ride verbatim.
    let plan = plan_delete_node_traces(
        &store.read_nodes().unwrap(),
        &store.read_chains().unwrap(),
        &store.read_positions_typed(),
        "n_dead",
    )
    .unwrap();
    assert_eq!(plan.stats.chains_removed, 2);
    apply(&store, &plan);
    assert_eq!(
        graph_file(tmp.path(), "nodes.jsonl"),
        concat!(
            "{\"id\":\"n_keep\",\"name\":\"Keeper\",\"statement\":\"Keeper statement\",\"aliases\":[],\"createdAt\":\"2026-09-23T00:00:00.000Z\",\"provenance\":[{\"chatId\":\"chat_node_a\",\"messageId\":\"m2\"}]}\n",
            "{\"id\":\"n_solo\",\"name\":\"Solo\",\"statement\":\"Solo statement\",\"aliases\":[],\"createdAt\":\"2026-09-23T00:00:00.000Z\",\"provenance\":[{\"chatId\":\"chat_node_solo\",\"messageId\":\"m1\"}]}\n",
        )
    );
    assert_eq!(
        graph_file(tmp.path(), "chains.jsonl"),
        "{\"id\":\"arg_keep_other\",\"premises\":[\"n_keep\"],\"conclusion\":\"n_other\",\"createdAt\":\"2026-09-23T00:00:00.000Z\",\"provenance\":[{\"chatId\":\"chat_node_b\",\"messageId\":\"m3\"}]}\n"
    );
    assert_eq!(
        store.read_positions_typed(),
        vec![
            pos("n_keep", 2.0, 2.0),
            pos("arg_keep_other", 3.5, 3.5),
            pos("n_solo", 6.0, 6.0),
        ]
    );

    // Solo node: dies alone; the chains ledger is absent from the plan
    // and its file does not move.
    let chains_before = graph_file(tmp.path(), "chains.jsonl");
    let chains_mtime = fs::metadata(graph_dir.join("chains.jsonl"))
        .unwrap()
        .modified()
        .unwrap();
    let plan = plan_delete_node_traces(
        &store.read_nodes().unwrap(),
        &store.read_chains().unwrap(),
        &store.read_positions_typed(),
        "n_solo",
    )
    .unwrap();
    assert_eq!(plan.stats.chains_removed, 0);
    assert_eq!(plan.rewrite.chains, None);
    apply(&store, &plan);
    assert_eq!(graph_file(tmp.path(), "chains.jsonl"), chains_before);
    assert_eq!(
        fs::metadata(graph_dir.join("chains.jsonl"))
            .unwrap()
            .modified()
            .unwrap(),
        chains_mtime
    );
    assert_eq!(
        store.read_positions_typed(),
        vec![pos("n_keep", 2.0, 2.0), pos("arg_keep_other", 3.5, 3.5)]
    );

    // arg_ death: members survive — the nodes ledger is absent from the
    // plan and does not move; the chains file empties.
    let nodes_before = graph_file(tmp.path(), "nodes.jsonl");
    let plan = plan_delete_node_traces(
        &store.read_nodes().unwrap(),
        &store.read_chains().unwrap(),
        &store.read_positions_typed(),
        "arg_keep_other",
    )
    .unwrap();
    assert_eq!(plan.stats.chains_removed, 1);
    assert_eq!(plan.rewrite.nodes, None);
    apply(&store, &plan);
    assert_eq!(graph_file(tmp.path(), "nodes.jsonl"), nodes_before);
    assert_eq!(graph_file(tmp.path(), "chains.jsonl"), "");
    assert_eq!(store.read_positions_typed(), vec![pos("n_keep", 2.0, 2.0)]);

    // Unknown ids (either branch, and a repeat death) plan nothing.
    assert_eq!(
        plan_delete_node_traces(
            &store.read_nodes().unwrap(),
            &store.read_chains().unwrap(),
            &store.read_positions_typed(),
            "n_dead",
        ),
        None
    );
    assert_eq!(
        plan_delete_node_traces(
            &store.read_nodes().unwrap(),
            &store.read_chains().unwrap(),
            &store.read_positions_typed(),
            "arg_missing",
        ),
        None
    );
}

/// parity: server/graph.ts:57-73 graphRevision — max mtime-ms over
/// nodes/chains/sessions/coverage/positions; absent files skipped.
#[test]
fn revision_is_max_mtime_over_present_graph_files() {
    let tmp = tempfile::tempdir().unwrap();
    let store = GraphStore::new(tmp.path());
    assert_eq!(store.revision(), 0.0, "an all-absent graph stamps 0");

    let graph_dir = tmp.path().join("graph");
    fs::create_dir_all(&graph_dir).unwrap();
    fs::write(graph_dir.join("nodes.jsonl"), "{}\n").unwrap();
    let millis = |path: &Path| {
        fs::metadata(path)
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as f64
    };
    assert_eq!(store.revision(), millis(&graph_dir.join("nodes.jsonl")));

    store
        .write_positions_typed(
            &[("n_1".to_string(), Position { x: 1.0, y: 2.0 })],
            "2026-09-23T00:03:00.000Z",
        )
        .unwrap();
    let expected =
        millis(&graph_dir.join("nodes.jsonl")).max(millis(&graph_dir.join("positions.json")));
    assert_eq!(store.revision(), expected);
    assert!(store.revision() > 0.0);

    // Positions alone still stamp the graph.
    let tmp2 = tempfile::tempdir().unwrap();
    let store2 = GraphStore::new(tmp2.path());
    store2
        .write_positions_typed(&[], "2026-09-23T00:03:00.000Z")
        .unwrap();
    assert_eq!(
        store2.revision(),
        millis(&tmp2.path().join("graph").join("positions.json"))
    );
}

/// parity: store/graph.ts:212-233 — the executor rewrites exactly the
/// `Some` ledgers in one call (per-file temp cleanup proves which
/// files rode the call); an empty plan and an empty id set move nothing.
#[test]
fn apply_rewrite_plan_touches_only_some_ledgers() {
    let tmp = tempfile::tempdir().unwrap();
    let graph_dir = tmp.path().join("graph");
    fs::create_dir_all(&graph_dir).unwrap();
    fs::write(graph_dir.join("nodes.jsonl"), "stale-node\n").unwrap();
    fs::write(graph_dir.join("chains.jsonl"), "stale-chain\n").unwrap();
    for stale in ["nodes.jsonl.tmp-dead", "chains.jsonl.tmp-dead"] {
        fs::write(graph_dir.join(stale), "stale").unwrap();
    }
    let store = GraphStore::new(tmp.path());

    let chain = GraphChain {
        id: "arg_1".into(),
        premises: vec!["n_a".into()],
        conclusion: "n_b".into(),
        created_at: "t".into(),
        provenance: vec![point("c", "")],
        extra: Map::new(),
    };
    let plan = LedgerRewritePlan {
        chains: Some(vec![chain]),
        ..LedgerRewritePlan::default()
    };
    store.apply_rewrite_plan(&plan).unwrap();
    assert_eq!(
        graph_file(tmp.path(), "chains.jsonl"),
        "{\"id\":\"arg_1\",\"premises\":[\"n_a\"],\"conclusion\":\"n_b\",\"createdAt\":\"t\",\"provenance\":[{\"chatId\":\"c\",\"messageId\":\"\"}]}\n"
    );
    assert!(
        !graph_dir.join("chains.jsonl.tmp-dead").exists(),
        "rewritten file cleans its temps"
    );
    assert_eq!(
        graph_file(tmp.path(), "nodes.jsonl"),
        "stale-node\n",
        "absent ledger untouched"
    );
    assert!(
        graph_dir.join("nodes.jsonl.tmp-dead").exists(),
        "absent ledger keeps its temps"
    );
    assert!(!graph_dir.join("coverage.jsonl").exists());

    // An all-None plan writes nothing at all.
    store
        .apply_rewrite_plan(&LedgerRewritePlan::default())
        .unwrap();
    assert_eq!(graph_file(tmp.path(), "nodes.jsonl"), "stale-node\n");
    assert!(graph_dir.join("nodes.jsonl.tmp-dead").exists());

    // Empty id set (graph-deletion.ts:109): zero stats, no rewrite.
    let plan = plan_delete_sources_traces(
        &store.read_nodes().unwrap(),
        &store.read_chains().unwrap(),
        &store.read_coverage().unwrap(),
        &store.read_checkpoints().unwrap(),
        &store.read_positions_typed(),
        &HashSet::new(),
        ChatDeleteMode::DeleteNodes,
    );
    assert_eq!(plan.stats, ChatDeletionStats::default());
    assert_eq!(plan.rewrite, LedgerRewritePlan::default());
    assert_eq!(plan.positions, None);
    store.apply_rewrite_plan(&plan.rewrite).unwrap();
    assert_eq!(graph_file(tmp.path(), "nodes.jsonl"), "stale-node\n");

    // A typed checkpoint round-trips through the executor (Sessions).
    let plan = LedgerRewritePlan {
        checkpoints: Some(vec![SessionCheckpoint {
            chat_id: "chat_a".into(),
            folded_at: "t".into(),
            extra: Map::new(),
        }]),
        ..LedgerRewritePlan::default()
    };
    store.apply_rewrite_plan(&plan).unwrap();
    assert_eq!(
        graph_file(tmp.path(), "sessions.jsonl"),
        "{\"chatId\":\"chat_a\",\"foldedAt\":\"t\"}\n"
    );
    assert_eq!(
        store.read_checkpoints().unwrap(),
        vec![SessionCheckpoint {
            chat_id: "chat_a".into(),
            folded_at: "t".into(),
            extra: Map::new(),
        }]
    );
}
