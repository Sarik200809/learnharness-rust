//! Byte-exact round trips of real data.
//! parity: learnharness/tests/golden-fixtures.test.ts — spec 01

use std::fs;
use std::path::{Path, PathBuf};

use lh_store::{
    parse_ts_json, to_ts_json, to_ts_json_compact, ChatStore, GraphStore, JobStore, SettingsStore,
};

const GOLDEN: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../learnharness/tests/fixtures/golden-data"
);

fn json_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    files
}

fn assert_same_bytes(actual: &str, expected: &str, what: &Path) {
    if actual != expected {
        let at = actual
            .bytes()
            .zip(expected.bytes())
            .position(|(a, b)| a != b)
            .unwrap_or(actual.len().min(expected.len()));
        let show = |s: &str| {
            String::from_utf8_lossy(&s.as_bytes()[at.saturating_sub(40)..s.len().min(at + 40)])
                .into_owned()
        };
        panic!(
            "{} differs at byte {at}\n  got:      {:?}\n  expected: {:?}",
            what.display(),
            show(actual),
            show(expected)
        );
    }
}

#[test]
fn every_golden_json_file_round_trips_byte_for_byte() {
    let root = Path::new(GOLDEN);
    let mut files = vec![root.join("settings.json")];
    for dir in ["chats", "jobs", "graph"] {
        files.extend(json_files(&root.join(dir)));
    }
    assert!(files.len() >= 11, "found {}", files.len());
    for file in files {
        let text = fs::read_to_string(&file).unwrap();
        assert_same_bytes(&to_ts_json(&parse_ts_json(&text).unwrap()), &text, &file);
    }
}

#[test]
fn chat_save_reproduces_the_bytes_and_appends_a_missing_version() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ChatStore::new(tmp.path());
    let chats = tmp.path().join("chats");
    fs::create_dir_all(&chats).unwrap();
    let mut seen = (false, false);
    for source in json_files(&Path::new(GOLDEN).join("chats")) {
        let original = fs::read_to_string(&source).unwrap();
        let copy = chats.join(source.file_name().unwrap());
        fs::write(&copy, &original).unwrap();
        let id = source.file_stem().unwrap().to_str().unwrap();
        let record = store.load(id).unwrap().expect("golden chat loads");
        store.save(&record).unwrap();
        let saved = fs::read_to_string(&copy).unwrap();
        let expected = if record.0.contains_key("version") {
            assert_eq!(record.version(), 2);
            seen.0 = true;
            original.clone()
        } else {
            seen.1 = true;
            format!(
                "{},\n\t\"version\": 2\n}}",
                original.strip_suffix("\n}").unwrap()
            )
        };
        assert_same_bytes(&saved, &expected, &source);
        // Saving what was saved changes nothing.
        store.save(&store.load(id).unwrap().unwrap()).unwrap();
        assert_same_bytes(&fs::read_to_string(&copy).unwrap(), &saved, &source);
    }
    assert!(seen.1, "a fixture without a version stamp was exercised");
    assert_eq!(
        fs::read_dir(&chats).unwrap().count(),
        2,
        "no temp files left"
    );
    assert_eq!(store.list().unwrap().len(), 2);
}

#[test]
fn golden_settings_load_and_save_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    let source = Path::new(GOLDEN).join("settings.json");
    let original = fs::read_to_string(&source).unwrap();
    fs::write(tmp.path().join("settings.json"), &original).unwrap();
    let store = SettingsStore::new(tmp.path());
    let settings = store.load().unwrap();
    assert_eq!(
        settings.model_slot("strong").unwrap().provider,
        "openrouter"
    );
    assert_eq!(
        settings.model_slot("vision").unwrap().id,
        "qwen/qwen3.8-max-0902"
    );
    assert!(!settings.explain_mode());
    assert_eq!(settings.compaction_threshold(), 50_000);
    store.save(&settings).unwrap();
    assert_same_bytes(
        &fs::read_to_string(tmp.path().join("settings.json")).unwrap(),
        &original,
        &source,
    );
}

// parity: learnharness/tests/fixtures/golden-data/jobs/*.json — spec 01 §2.5
#[test]
fn golden_jobs_load_and_reserialize_byte_for_byte() {
    let tmp = tempfile::tempdir().unwrap();
    let jobs_dir = tmp.path().join("jobs");
    fs::create_dir_all(&jobs_dir).unwrap();
    let fixtures = json_files(&Path::new(GOLDEN).join("jobs"));
    assert_eq!(fixtures.len(), 5, "all five golden jobs are exercised");
    let store = JobStore::new(tmp.path());
    for source in &fixtures {
        let original = fs::read_to_string(source).unwrap();
        let copy = jobs_dir.join(source.file_name().unwrap());
        fs::write(&copy, &original).unwrap();
        let id = source.file_stem().unwrap().to_str().unwrap();
        let record = store
            .get_job(id)
            .unwrap_or_else(|| panic!("golden job {id} loads"));
        assert_eq!(record.id(), id);
        // The bytes write_job would land for this record are the
        // fixture bytes (tab indent, key order, no trailing newline).
        let saved = to_ts_json(&serde_json::Value::Object(record.0.clone()));
        assert_same_bytes(&saved, &original, source);
    }
    // The three jobs of the golden chat list newest-updatedAt first.
    let listed = store.list_jobs("chat_mv27rrra_feff23b6");
    let ids: Vec<&str> = listed.iter().map(|j| j.id()).collect();
    assert_eq!(
        ids,
        [
            "job_mv28tfii_2a54290a",
            "job_mv28p0fs_0a16b76e",
            "job_mv282vv0_e7b89c9b"
        ]
    );
}

// parity: learnharness/tests/fixtures/golden-data/graph/*.jsonl — spec 04
// §2.13. Typed ledger lines reserialize (compact) to the fixture bytes;
// reads are over the read-only oracle (no stamp exists there, and the
// legacy purge finds nothing to delete).
#[test]
fn golden_graph_ledgers_round_trip_typed() {
    let cases: Vec<(&str, usize)> = [
        ("nodes.jsonl", 298),
        ("chains.jsonl", 173),
        ("coverage.jsonl", 105),
        ("sessions.jsonl", 8),
    ]
    .into_iter()
    .collect();
    let store = GraphStore::new(Path::new(GOLDEN));
    for (name, expected_len) in &cases {
        let serialized = match *name {
            "nodes.jsonl" => {
                let rows = store.read_nodes().unwrap();
                assert_eq!(rows.len(), *expected_len, "{name}");
                rows.iter()
                    .map(|r| to_ts_json_compact(&serde_json::to_value(r).unwrap()))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            "chains.jsonl" => {
                let rows = store.read_chains().unwrap();
                assert_eq!(rows.len(), *expected_len, "{name}");
                rows.iter()
                    .map(|r| to_ts_json_compact(&serde_json::to_value(r).unwrap()))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            "coverage.jsonl" => {
                let rows = store.read_coverage().unwrap();
                assert_eq!(rows.len(), *expected_len, "{name}");
                rows.iter()
                    .map(|r| to_ts_json_compact(&serde_json::to_value(r).unwrap()))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            _ => {
                let rows = store.read_checkpoints().unwrap();
                assert_eq!(rows.len(), *expected_len, "{name}");
                rows.iter()
                    .map(|r| to_ts_json_compact(&serde_json::to_value(r).unwrap()))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        };
        let original = fs::read_to_string(Path::new(GOLDEN).join("graph").join(name)).unwrap();
        assert_same_bytes(&format!("{serialized}\n"), &original, Path::new(name));
    }
    assert_eq!(store.read_sources().unwrap().len(), 4);
    assert_eq!(store.read_positions().len(), 371);
}

// parity: runner.ts:315-320 finish patch {result, status, activity,
// delivery} merged into a golden record — key order law (existing keys
// keep position, new keys append in patch order).
#[test]
fn golden_job_patch_merge_keeps_key_positions_and_appends_in_patch_order() {
    let tmp = tempfile::tempdir().unwrap();
    let jobs_dir = tmp.path().join("jobs");
    fs::create_dir_all(&jobs_dir).unwrap();
    // job_mv282vv0 carries usage + error but no result/delivery yet.
    let source = Path::new(GOLDEN).join("jobs/job_mv282vv0_e7b89c9b.json");
    let original = fs::read_to_string(&source).unwrap();
    fs::write(jobs_dir.join("job_mv282vv0_e7b89c9b.json"), &original).unwrap();
    let store = JobStore::new(tmp.path());

    let mut patch = serde_json::Map::new();
    patch.insert(
        "result".into(),
        serde_json::json!({"brief": "B", "sources": []}),
    );
    patch.insert("status".into(), serde_json::json!("done"));
    patch.insert("activity".into(), serde_json::json!("finished"));
    patch.insert(
        "delivery".into(),
        serde_json::json!({"kind": "result", "status": "pending"}),
    );
    patch.insert(
        "updatedAt".into(),
        serde_json::json!("2026-10-10T10:00:00.000Z"),
    );
    let updated = store
        .update_job("job_mv282vv0_e7b89c9b", &patch)
        .unwrap()
        .expect("golden job patches");

    let keys: Vec<&str> = updated.0.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        [
            "id",
            "kind",
            "chatId",
            "toolCallId",
            "status",
            "activity",
            "createdAt",
            "updatedAt",
            "usage",
            "error",
            "result",
            "delivery"
        ],
        "status/activity/updatedAt keep their slots; result then delivery append in patch order"
    );
    assert_eq!(updated.updated_at(), "2026-10-10T10:00:00.000Z");
    assert_eq!(updated.status(), "done");
    // The landed file is the TS serialization of exactly that record.
    let landed = fs::read_to_string(jobs_dir.join("job_mv282vv0_e7b89c9b.json")).unwrap();
    assert_same_bytes(
        &landed,
        &to_ts_json(&serde_json::Value::Object(updated.0.clone())),
        &source,
    );
}
