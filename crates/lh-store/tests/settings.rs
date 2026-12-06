//! Settings file behavior. parity: learnharness/src/store/settings.ts,
//! src/core/settings.ts:930 — spec 01

use std::fs;

use lh_core::settings::Settings;
use lh_store::SettingsStore;
use serde_json::{json, Value};

fn store_with(body: Option<&str>) -> (tempfile::TempDir, SettingsStore) {
    let tmp = tempfile::tempdir().unwrap();
    if let Some(body) = body {
        fs::write(tmp.path().join("settings.json"), body).unwrap();
    }
    let store = SettingsStore::new(tmp.path());
    (tmp, store)
}

fn disk(tmp: &tempfile::TempDir) -> Value {
    serde_json::from_str(&fs::read_to_string(tmp.path().join("settings.json")).unwrap()).unwrap()
}

#[test]
fn missing_file_is_default_and_save_creates_it() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SettingsStore::new(&tmp.path().join("data"));
    assert_eq!(store.load().unwrap(), Settings::default());
    let mut s = store.load().unwrap();
    s.set_model_slot("cheap", "p", "i", None);
    store.save(&s).unwrap();
    assert_eq!(
        fs::read_to_string(tmp.path().join("data/settings.json")).unwrap(),
        "{\n\t\"version\": 1,\n\t\"models\": {\n\t\t\"cheap\": {\n\t\t\t\"model\": {\n\t\t\t\t\"provider\": \"p\",\n\t\t\t\t\"id\": \"i\"\n\t\t\t}\n\t\t}\n\t}\n}"
    );
    assert_eq!(store.load().unwrap(), s);
}

#[test]
fn unknown_keys_survive_in_sanitizer_order_and_chat_is_dropped() {
    let (tmp, store) = store_with(Some(
        r#"{"zeta":1,"chat":{"x":1},"compaction":{"thresholdTokens":50000},"version":7,"models":{},"alpha":[2]}"#,
    ));
    store.save(&store.load().unwrap()).unwrap();
    let saved = disk(&tmp);
    let keys: Vec<&str> = saved
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, ["version", "models", "compaction", "zeta", "alpha"]);
    assert_eq!(saved["version"], json!(7), "a newer version passes through");
}

#[test]
fn a_corrupt_file_loads_as_default_and_is_repaired_blocked() {
    for body in ["{ nope", "[]"] {
        let (tmp, store) = store_with(Some(body));
        assert_eq!(store.load().unwrap(), Settings::default());
        store.save(&Settings::default()).unwrap();
        assert_eq!(
            disk(&tmp)["agent"]["fileAccess"],
            json!({"restricted": true, "folders": []})
        );
    }
}

#[test]
fn a_malformed_file_access_policy_stays_blocked() {
    for policy in [
        r#""off""#,
        r#"{"restricted":false,"extra":1}"#,
        r#"{"folders":["rel"]}"#,
    ] {
        let (tmp, store) = store_with(Some(&format!(
            r#"{{"version":1,"agent":{{"fileAccess":{policy}}}}}"#
        )));
        let loaded = store.load().unwrap();
        assert_eq!(
            loaded.0["agent"]["fileAccess"],
            json!({"restricted": true, "folders": []})
        );
        store.save(&Settings::default()).unwrap();
        assert_eq!(disk(&tmp)["agent"]["fileAccess"]["restricted"], json!(true));
    }
}

#[test]
fn a_valid_file_access_policy_is_kept() {
    let (tmp, store) = store_with(Some(
        r#"{"version":1,"agent":{"fileAccess":{"restricted":true,"folders":["~/n"," /a ","/a"]}}}"#,
    ));
    store.save(&store.load().unwrap()).unwrap();
    assert_eq!(
        disk(&tmp)["agent"]["fileAccess"],
        json!({"restricted": true, "folders": ["~/n", "/a"]})
    );
}
