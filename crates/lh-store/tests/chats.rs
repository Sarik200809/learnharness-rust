//! Chat store behavior. parity: learnharness/src/store/chats.ts — spec 01

use std::fs;

use lh_core::chat::ChatRecord;
use lh_store::{ChatStore, StoreError};

fn record(id: &str, updated: &str) -> ChatRecord {
    let mut r = ChatRecord::new(id.into(), "title".into(), "2026-01-01T00:00:00.000Z".into());
    r.touch(updated.into());
    r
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
