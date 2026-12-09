//! Chat store behavior. parity: learnharness/src/store/chats.ts — spec 01

use std::collections::HashSet;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

use base64::Engine as _;
use lh_core::chat::{CallUsage, ChatRecord, ImageSnapshot, TurnUsage};
use lh_store::{ChatStore, StoreError};
use sha2::Digest as _;

fn snapshot_for(bytes: &[u8], width: u32, height: u32) -> (String, ImageSnapshot) {
    let digest = sha2::Sha256::digest(bytes);
    let mut id = String::new();
    for byte in digest {
        id.push_str(&format!("{byte:02x}"));
    }
    (
        id,
        ImageSnapshot {
            mime_type: "image/png".into(),
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
            width,
            height,
        },
    )
}

fn record(id: &str, updated: &str) -> ChatRecord {
    let mut r = ChatRecord::new(id.into(), "title".into(), "2026-01-01T00:00:00.000Z".into());
    r.touch(updated.into());
    r
}

// parity: learnharness/src/store/chats.ts:160-167 (appendTurnUsage),
// learnharness/src/core/contracts/chat.ts:166-198 (CallUsage/TurnUsage) — spec 01 §2.4, spec 03 §6.2
fn turn(id: &str) -> TurnUsage {
    TurnUsage {
        id: id.into(),
        message_id: "msg_1".into(),
        at: "2026-01-02T00:00:00.000Z".into(),
        model: "openrouter:deepseek/deepseek-v4.1-flash".into(),
        steps: vec![CallUsage {
            input_tokens: Some(6359.0),
            output_tokens: Some(436.0),
            cache_read_tokens: Some(0.0),
            cache_write_tokens: Some(0.0),
            reasoning_tokens: Some(333.0),
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn turns_of(store: &ChatStore, id: &str) -> Vec<serde_json::Value> {
    let loaded = store.load(id).unwrap().unwrap();
    loaded
        .0
        .get("turns")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default()
}

#[test]
fn list_load_save_delete() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ChatStore::new(tmp.path());
    assert!(store.list().unwrap().is_empty());
    assert!(store.load("chat_a").unwrap().is_none());

    store
        .save(&record("chat_a", "2026-01-02T00:00:00.000Z"))
        .unwrap();
    store
        .save(&record("chat_b", "2026-01-03T00:00:00.000Z"))
        .unwrap();
    let text = fs::read_to_string(tmp.path().join("chats/chat_a.json")).unwrap();
    assert_eq!(
        text,
        "{\n\t\"id\": \"chat_a\",\n\t\"title\": \"title\",\n\t\"createdAt\": \"2026-01-01T00:00:00.000Z\",\n\t\"updatedAt\": \"2026-01-02T00:00:00.000Z\",\n\t\"messages\": [],\n\t\"version\": 2\n}"
    );
    let ids: Vec<String> = store
        .list()
        .unwrap()
        .iter()
        .map(|r| r.id().to_string())
        .collect();
    assert_eq!(ids, ["chat_b", "chat_a"]);
    assert_eq!(store.load("chat_a").unwrap().unwrap().version(), 2);

    fs::write(tmp.path().join("chats/chat_a.json.tmp-left"), "x").unwrap();
    store.delete("chat_a").unwrap();
    assert!(store.load("chat_a").unwrap().is_none());
    assert_eq!(fs::read_dir(tmp.path().join("chats")).unwrap().count(), 1);
    assert!(matches!(
        store.delete("chat_a"),
        Err(StoreError::NotFound(_))
    ));
}

#[test]
fn newer_corrupt_and_foreign_files_are_skipped_and_untouched() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ChatStore::new(tmp.path());
    store
        .save(&record("chat_ok", "2026-01-02T00:00:00.000Z"))
        .unwrap();
    let dir = tmp.path().join("chats");
    let newer = r#"{"id":"chat_new","updatedAt":"z","messages":[],"version":3}"#;
    for (name, body) in [
        ("chat_new.json", newer),
        ("chat_bad.json", "{ not json"),
        ("chat_null.json", "null"),
        ("chat_nomsg.json", r#"{"id":"chat_nomsg"}"#),
        ("notes.txt", "x"),
        ("chat_ok.json.tmp-1", "x"),
    ] {
        fs::write(dir.join(name), body).unwrap();
    }
    let list = store.list().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id(), "chat_ok");
    assert!(store.load("chat_new").unwrap().is_none());
    assert!(store.load("chat_bad").unwrap().is_none());
    assert_eq!(
        fs::read_to_string(dir.join("chat_new.json")).unwrap(),
        newer
    );
}

#[test]
fn ids_are_guarded() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ChatStore::new(tmp.path());
    for id in ["", "../x", "a/b", "a.b", "é"] {
        assert!(store.load(id).unwrap().is_none(), "{id:?}");
        assert!(
            matches!(
                store.save(&record(id, "z")),
                Err(StoreError::InvalidChatId(_))
            ),
            "{id:?}"
        );
        assert!(
            matches!(store.delete(id), Err(StoreError::NotFound(_))),
            "{id:?}"
        );
    }
}

#[test]
fn append_turn_usage_appends_once_and_leaves_updated_at_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ChatStore::new(tmp.path());
    store
        .save(&record("chat_a", "2026-01-01T00:00:00.000Z"))
        .unwrap();

    assert!(store.append_turn_usage("chat_a", turn("turn_1")).unwrap());

    // Byte-exact: `turns` is a new last key (version keeps its place ahead of
    // it, as in TS), token counts print as integers, omitted fields print
    // nothing. updatedAt is NOT bumped (TS appendTurnUsage law).
    let text = fs::read_to_string(tmp.path().join("chats/chat_a.json")).unwrap();
    assert_eq!(
        text,
        "{\n\t\"id\": \"chat_a\",\n\t\"title\": \"title\",\n\t\"createdAt\": \"2026-01-01T00:00:00.000Z\",\n\t\"updatedAt\": \"2026-01-01T00:00:00.000Z\",\n\t\"messages\": [],\n\t\"version\": 2,\n\t\"turns\": [\n\t\t{\n\t\t\t\"id\": \"turn_1\",\n\t\t\t\"messageId\": \"msg_1\",\n\t\t\t\"at\": \"2026-01-02T00:00:00.000Z\",\n\t\t\t\"model\": \"openrouter:deepseek/deepseek-v4.1-flash\",\n\t\t\t\"steps\": [\n\t\t\t\t{\n\t\t\t\t\t\"inputTokens\": 6359,\n\t\t\t\t\t\"outputTokens\": 436,\n\t\t\t\t\t\"cacheReadTokens\": 0,\n\t\t\t\t\t\"cacheWriteTokens\": 0,\n\t\t\t\t\t\"reasoningTokens\": 333\n\t\t\t\t}\n\t\t\t]\n\t\t}\n\t]\n}"
    );
    let loaded = store.load("chat_a").unwrap().unwrap();
    assert_eq!(loaded.updated_at(), "2026-01-01T00:00:00.000Z");
}

#[test]
fn append_turn_usage_is_idempotent_per_id_and_never_rewrites_on_duplicate() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ChatStore::new(tmp.path());
    store
        .save(&record("chat_a", "2026-01-01T00:00:00.000Z"))
        .unwrap();
    let file = tmp.path().join("chats/chat_a.json");

    assert!(store.append_turn_usage("chat_a", turn("turn_1")).unwrap());
    assert!(store.append_turn_usage("chat_a", turn("turn_2")).unwrap());
    let before = fs::read_to_string(&file).unwrap();

    // Re-appending an existing id is a no-op even with different step data…
    let mut replay = turn("turn_1");
    replay.steps[0].input_tokens = Some(999_999.0);
    assert!(!store.append_turn_usage("chat_a", replay).unwrap());
    // …and the file is untouched.
    assert_eq!(fs::read_to_string(&file).unwrap(), before);

    let turns = turns_of(&store, "chat_a");
    let ids: Vec<&str> = turns.iter().filter_map(|t| t["id"].as_str()).collect();
    assert_eq!(ids, ["turn_1", "turn_2"]);
}

#[test]
fn append_turn_usage_starts_the_log_on_a_legacy_record_without_turns() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ChatStore::new(tmp.path());
    let dir = tmp.path().join("chats");
    fs::create_dir_all(&dir).unwrap();
    // Pre-turns-log record: no `turns`, no version stamp (reads as v1).
    fs::write(
        dir.join("chat_old.json"),
        "{\n\t\"id\": \"chat_old\",\n\t\"title\": \"title\",\n\t\"createdAt\": \"2026-01-01T00:00:00.000Z\",\n\t\"updatedAt\": \"2026-01-01T00:00:00.000Z\",\n\t\"messages\": []\n}",
    )
    .unwrap();

    assert!(store.append_turn_usage("chat_old", turn("turn_1")).unwrap());

    let loaded = store.load("chat_old").unwrap().unwrap();
    assert_eq!(loaded.version(), 2, "the write stamps the current version");
    assert_eq!(
        loaded.updated_at(),
        "2026-01-01T00:00:00.000Z",
        "no updatedAt bump"
    );
    let turns = turns_of(&store, "chat_old");
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0]["id"], "turn_1");
}

#[test]
fn append_turn_usage_preserves_unknown_fields_byte_for_byte() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ChatStore::new(tmp.path());
    let dir = tmp.path().join("chats");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("chat_x.json");
    // Unknown top-level field, unknown field on the stored TurnUsage entry,
    // unknown field on its CallUsage step: all survive verbatim.
    let original = "{\n\t\"id\": \"chat_x\",\n\t\"title\": \"t\",\n\t\"createdAt\": \"2026-01-01T00:00:00.000Z\",\n\t\"updatedAt\": \"2026-01-01T00:00:00.000Z\",\n\t\"messages\": [],\n\t\"futureTop\": {\n\t\t\"keep\": [\n\t\t\t1,\n\t\t\t2.5,\n\t\t\t\"é\"\n\t\t]\n\t},\n\t\"turns\": [\n\t\t{\n\t\t\t\"id\": \"turn_old\",\n\t\t\t\"messageId\": \"msg_0\",\n\t\t\t\"at\": \"2026-01-01T00:00:00.000Z\",\n\t\t\t\"model\": \"openrouter:m\",\n\t\t\t\"steps\": [\n\t\t\t\t{\n\t\t\t\t\t\"inputTokens\": 10,\n\t\t\t\t\t\"outputTokens\": 5,\n\t\t\t\t\t\"futureCall\": true\n\t\t\t\t}\n\t\t\t],\n\t\t\t\"futureTurn\": \"keep-me\"\n\t\t}\n\t],\n\t\"version\": 2\n}";
    fs::write(&file, original).unwrap();

    // The appended entry itself may carry fields this build does not know.
    let entry: TurnUsage = serde_json::from_value(serde_json::json!({
        "id": "turn_new", "messageId": "msg_1", "at": "2026-01-02T00:00:00.000Z",
        "model": "openrouter:m", "futureEntry": [1, 2],
        "steps": [{"inputTokens": 42, "outputTokens": 7, "futureStep": null}]
    }))
    .unwrap();
    assert!(store.append_turn_usage("chat_x", entry).unwrap());

    let expected = "{\n\t\"id\": \"chat_x\",\n\t\"title\": \"t\",\n\t\"createdAt\": \"2026-01-01T00:00:00.000Z\",\n\t\"updatedAt\": \"2026-01-01T00:00:00.000Z\",\n\t\"messages\": [],\n\t\"futureTop\": {\n\t\t\"keep\": [\n\t\t\t1,\n\t\t\t2.5,\n\t\t\t\"é\"\n\t\t]\n\t},\n\t\"turns\": [\n\t\t{\n\t\t\t\"id\": \"turn_old\",\n\t\t\t\"messageId\": \"msg_0\",\n\t\t\t\"at\": \"2026-01-01T00:00:00.000Z\",\n\t\t\t\"model\": \"openrouter:m\",\n\t\t\t\"steps\": [\n\t\t\t\t{\n\t\t\t\t\t\"inputTokens\": 10,\n\t\t\t\t\t\"outputTokens\": 5,\n\t\t\t\t\t\"futureCall\": true\n\t\t\t\t}\n\t\t\t],\n\t\t\t\"futureTurn\": \"keep-me\"\n\t\t},\n\t\t{\n\t\t\t\"id\": \"turn_new\",\n\t\t\t\"messageId\": \"msg_1\",\n\t\t\t\"at\": \"2026-01-02T00:00:00.000Z\",\n\t\t\t\"model\": \"openrouter:m\",\n\t\t\t\"steps\": [\n\t\t\t\t{\n\t\t\t\t\t\"inputTokens\": 42,\n\t\t\t\t\t\"outputTokens\": 7,\n\t\t\t\t\t\"futureStep\": null\n\t\t\t\t}\n\t\t\t],\n\t\t\t\"futureEntry\": [\n\t\t\t\t1,\n\t\t\t\t2\n\t\t\t]\n\t\t}\n\t],\n\t\"version\": 2\n}";
    assert_eq!(fs::read_to_string(&file).unwrap(), expected);
}

#[test]
fn append_turn_usage_missing_chat_and_bad_id_are_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ChatStore::new(tmp.path());
    // parity: chats.ts:162 — TS throws `Chat not found: <id>`.
    assert!(matches!(
        store.append_turn_usage("chat_gone", turn("turn_1")),
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        store.append_turn_usage("../x", turn("turn_1")),
        Err(StoreError::InvalidChatId(_))
    ));
}

// parity: spec 01 §3.3.6 — TS is single-threaded sync; Rust threads need
// their own synchronization so concurrent appends lose nothing.
#[test]
fn concurrent_appends_from_separate_store_instances_lose_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ChatStore::new(tmp.path());
    store
        .save(&record("chat_c", "2026-01-01T00:00:00.000Z"))
        .unwrap();
    let base = tmp.path().to_path_buf();

    std::thread::scope(|scope| {
        for t in 0..8 {
            let base = base.clone();
            scope.spawn(move || {
                // A fresh store per thread: safety must not depend on sharing
                // one ChatStore instance.
                let store = ChatStore::new(&base);
                for i in 0..10 {
                    let id = format!("turn_{t}_{i}");
                    assert!(
                        store.append_turn_usage("chat_c", turn(&id)).unwrap(),
                        "{id}"
                    );
                }
            });
        }
    });

    let turns = turns_of(&store, "chat_c");
    assert_eq!(turns.len(), 80);
    let ids: HashSet<&str> = turns.iter().filter_map(|t| t["id"].as_str()).collect();
    assert_eq!(ids.len(), 80, "every append landed exactly once");
    for t in 0..8 {
        for i in 0..10 {
            assert!(ids.contains(format!("turn_{t}_{i}").as_str()));
        }
    }
}

#[test]
fn concurrent_appends_of_one_id_land_exactly_once() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ChatStore::new(tmp.path());
    store
        .save(&record("chat_c", "2026-01-01T00:00:00.000Z"))
        .unwrap();
    let base = tmp.path().to_path_buf();
    let wins = AtomicUsize::new(0);

    std::thread::scope(|scope| {
        for _ in 0..4 {
            let base = base.clone();
            let wins = &wins;
            scope.spawn(move || {
                let store = ChatStore::new(&base);
                if store.append_turn_usage("chat_c", turn("turn_1")).unwrap() {
                    wins.fetch_add(1, Ordering::SeqCst);
                }
            });
        }
    });

    assert_eq!(wins.load(Ordering::SeqCst), 1, "exactly one append wins");
    assert_eq!(turns_of(&store, "chat_c").len(), 1);
}

// parity: learnharness/src/store/chats.ts:143-154 (saveImageSnapshot),
// learnharness/tests/learner-image-snapshots.test.ts:38-55 — spec 01/04
#[test]
fn save_image_snapshot_verifies_identity_dedupes_and_keeps_key_order() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ChatStore::new(tmp.path());
    store
        .save(&record("chat_a", "2026-01-01T00:00:00.000Z"))
        .unwrap();
    let file = tmp.path().join("chats/chat_a.json");

    let (id1, snap1) = snapshot_for(b"first-image-bytes", 40, 30);
    assert!(store.save_image_snapshot("chat_a", &id1, &snap1).unwrap());

    // Byte-exact: imageSnapshots is a new last key (version keeps its
    // place), snapshot keys are mimeType,data,width,height (TS order),
    // and updatedAt is untouched (TS snapshot writes do not reorder
    // the sidebar).
    let text = fs::read_to_string(&file).unwrap();
    assert_eq!(
        text,
        format!(
            "{{\n\t\"id\": \"chat_a\",\n\t\"title\": \"title\",\n\t\"createdAt\": \"2026-01-01T00:00:00.000Z\",\n\t\"updatedAt\": \"2026-01-01T00:00:00.000Z\",\n\t\"messages\": [],\n\t\"version\": 2,\n\t\"imageSnapshots\": {{\n\t\t\"{id1}\": {{\n\t\t\t\"mimeType\": \"image/png\",\n\t\t\t\"data\": \"{}\",\n\t\t\t\"width\": 40,\n\t\t\t\"height\": 30\n\t\t}}\n\t}}\n}}",
            snap1.data
        )
    );

    // Dedupe: same identity again writes nothing.
    let before = fs::read_to_string(&file).unwrap();
    assert!(!store.save_image_snapshot("chat_a", &id1, &snap1).unwrap());
    assert_eq!(fs::read_to_string(&file).unwrap(), before);

    // A second distinct snapshot merges after the first, order kept.
    let (id2, snap2) = snapshot_for(b"second-image-bytes!", 41, 30);
    assert!(store.save_image_snapshot("chat_a", &id2, &snap2).unwrap());
    let loaded = store.load("chat_a").unwrap().unwrap();
    assert_eq!(loaded.updated_at(), "2026-01-01T00:00:00.000Z");
    let snaps = loaded.0["imageSnapshots"].as_object().unwrap();
    let keys: Vec<&str> = snaps.keys().map(String::as_str).collect();
    assert_eq!(keys, [id1.as_str(), id2.as_str()]);
    let entry_keys: Vec<&str> = snaps[&id1]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(entry_keys, ["mimeType", "data", "width", "height"]);
    // The summaries never carry snapshots (TS listChats strips them);
    // our list records are the full records, so assert the field lives
    // only on the loaded record shape the store wrote.
    assert!(loaded.0.contains_key("imageSnapshots"));
}

#[test]
fn save_image_snapshot_rejects_bad_identity_missing_chat_and_bad_id() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ChatStore::new(tmp.path());
    store
        .save(&record("chat_a", "2026-01-01T00:00:00.000Z"))
        .unwrap();
    let (id, snap) = snapshot_for(b"some-image-bytes", 10, 10);

    // Wrong hash for the data.
    let (other_id, _) = snapshot_for(b"different-bytes!", 10, 10);
    assert!(matches!(
        store.save_image_snapshot("chat_a", &other_id, &snap),
        Err(StoreError::InvalidSnapshot)
    ));
    // Non-hex / short / uppercase ids.
    for bad in ["xyz", &"a".repeat(63), &"A".repeat(64), &id.to_uppercase()] {
        assert!(
            matches!(
                store.save_image_snapshot("chat_a", bad, &snap),
                Err(StoreError::InvalidSnapshot)
            ),
            "{bad}"
        );
    }
    // Malformed base64 payload cannot verify.
    let garbage = ImageSnapshot {
        data: "!!!not-base64!!!".into(),
        ..snap.clone()
    };
    assert!(matches!(
        store.save_image_snapshot("chat_a", &id, &garbage),
        Err(StoreError::InvalidSnapshot)
    ));
    // Nothing was written by any failed call.
    let loaded = store.load("chat_a").unwrap().unwrap();
    assert!(!loaded.0.contains_key("imageSnapshots"));

    // Valid identity, unknown chat → NotFound; malformed chat id →
    // InvalidChatId (identity is still verified first, as in TS).
    assert!(matches!(
        store.save_image_snapshot("chat_gone", &id, &snap),
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        store.save_image_snapshot("../x", &id, &snap),
        Err(StoreError::InvalidChatId(_))
    ));
}

#[test]
fn save_image_snapshot_preserves_existing_ts_written_snapshots() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ChatStore::new(tmp.path());
    let dir = tmp.path().join("chats");
    fs::create_dir_all(&dir).unwrap();
    let (existing_id, existing) = snapshot_for(b"ts-written-image", 8, 8);
    fs::write(
        dir.join("chat_ts.json"),
        format!(
            "{{\n\t\"id\": \"chat_ts\",\n\t\"title\": \"t\",\n\t\"createdAt\": \"2026-01-01T00:00:00.000Z\",\n\t\"updatedAt\": \"2026-01-01T00:00:00.000Z\",\n\t\"messages\": [],\n\t\"imageSnapshots\": {{\n\t\t\"{existing_id}\": {{\n\t\t\t\"mimeType\": \"image/png\",\n\t\t\t\"data\": \"{}\",\n\t\t\t\"width\": 8,\n\t\t\t\"height\": 8\n\t\t}}\n\t}},\n\t\"version\": 2\n}}",
            existing.data
        ),
    )
    .unwrap();

    let (new_id, new_snap) = snapshot_for(b"rust-added-image!", 9, 9);
    assert!(store
        .save_image_snapshot("chat_ts", &new_id, &new_snap)
        .unwrap());
    // Re-saving the TS-written snapshot dedupes without a rewrite.
    let before = fs::read_to_string(dir.join("chat_ts.json")).unwrap();
    assert!(!store
        .save_image_snapshot("chat_ts", &existing_id, &existing)
        .unwrap());
    assert_eq!(
        fs::read_to_string(dir.join("chat_ts.json")).unwrap(),
        before
    );

    let loaded = store.load("chat_ts").unwrap().unwrap();
    let snaps = loaded.0["imageSnapshots"].as_object().unwrap();
    let keys: Vec<&str> = snaps.keys().map(String::as_str).collect();
    assert_eq!(keys, [existing_id.as_str(), new_id.as_str()]);
    assert_eq!(loaded.updated_at(), "2026-01-01T00:00:00.000Z");
}
