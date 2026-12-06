//! Byte-exact round trips of real data.
//! parity: learnharness/tests/golden-fixtures.test.ts — spec 01

use std::fs;
use std::path::{Path, PathBuf};

use lh_store::{parse_ts_json, to_ts_json, ChatStore, SettingsStore};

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
