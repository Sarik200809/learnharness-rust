//! Side-chat store seam. parity:
//! learnharness/src/store/chats.ts:231-244 (`updateSideChats`),
//! learnharness/tests/side-chat.test.ts:347-365 — spec 03 §5.1.

use lh_core::chat::{ChatRecord, SideChatAnchor, SideChatMessage, SideChatThread};
use lh_store::{ChatStore, StoreError};
use serde_json::{json, Map};

fn thread(id: &str) -> SideChatThread {
    SideChatThread {
        id: id.into(),
        anchor: SideChatAnchor {
            message_id: "m".into(),
            part_id: "m-t0".into(),
            block_index: 0,
            block_text: "b".into(),
            extra: Map::new(),
        },
        open: true,
        created_at: String::new(),
        messages: vec![SideChatMessage {
            id: "q1".into(),
            role: "user".into(),
            text: "hello".into(),
            quotes: None,
            quote_citations: None,
            at: "2026-01-01T00:00:00.000Z".into(),
            model: None,
            request_id: None,
            stopped: None,
            pending: None,
            error: None,
            extra: Map::new(),
        }],
        context_snapshot: None,
        extra: Map::new(),
    }
}

fn seeded_record() -> ChatRecord {
    let mut r = ChatRecord::new(
        "chat_a".into(),
        "title".into(),
        "2026-01-01T00:00:00.000Z".into(),
    );
    r.messages_mut()
        .push(json!({"id": "u1", "role": "user", "content": "hello", "timestamp": 1}));
    r
}

#[test]
fn update_side_chats_survives_a_turn_save_and_removes_when_empty() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ChatStore::new(tmp.path());
    store.save(&seeded_record()).unwrap();

    // Append a thread: messages and updatedAt untouched (TS law).
    let updated = store
        .update_side_chats("chat_a", |threads| {
            let mut threads = threads;
            threads.push(thread("side_a"));
            threads
        })
        .unwrap()
        .unwrap();
    assert_eq!(updated.len(), 1);
    let loaded = store.load("chat_a").unwrap().unwrap();
    assert_eq!(loaded.side_chats().len(), 1);
    assert_eq!(loaded.messages().len(), 1);
    assert_eq!(loaded.updated_at(), "2026-01-01T00:00:00.000Z");

    // A concurrent turn persist re-reads the record (saveMessages):
    // the thread survives the message append.
    let mut turn_record = store.load("chat_a").unwrap().unwrap();
    turn_record.messages_mut().push(json!({
        "id": "u2", "role": "user", "content": "again", "timestamp": 2
    }));
    store.save(&turn_record).unwrap();
    let loaded = store.load("chat_a").unwrap().unwrap();
    assert_eq!(loaded.side_chats().len(), 1);
    assert_eq!(loaded.side_chats()[0].id, "side_a");
    assert_eq!(loaded.messages().len(), 2);

    // Emptying drops the key entirely.
    let emptied = store.update_side_chats("chat_a", |_| vec![]).unwrap().unwrap();
    assert!(emptied.is_empty());
    let loaded = store.load("chat_a").unwrap().unwrap();
    assert!(!loaded.0.contains_key("sideChats"));
    assert_eq!(loaded.messages().len(), 2);
}

#[test]
fn update_side_chats_refuses_to_clobber_malformed_threads() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ChatStore::new(tmp.path());
    let file = tmp.path().join("chats").join("chat_a.json");

    // One malformed entry (missing anchor/messages/...): the update
    // must refuse with Corrupt and write nothing, instead of silently
    // dropping that thread via the lossy `side_chats()` view.
    let mut record = seeded_record();
    record
        .0
        .insert("sideChats".into(), json!([{"id": 123}, {"bogus": true}]));
    store.save(&record).unwrap();
    let before = std::fs::read(&file).unwrap();
    assert!(matches!(
        store.update_side_chats("chat_a", |threads| {
            let mut threads = threads;
            threads.push(thread("side_a"));
            threads
        }),
        Err(StoreError::Corrupt(_))
    ));
    assert_eq!(std::fs::read(&file).unwrap(), before, "nothing was written");

    // A present but non-array `sideChats` refuses the same way.
    let mut record = seeded_record();
    record.0.insert("sideChats".into(), json!({"id": "side_a"}));
    store.save(&record).unwrap();
    let before = std::fs::read(&file).unwrap();
    assert!(matches!(
        store.update_side_chats("chat_a", |t| t),
        Err(StoreError::Corrupt(_))
    ));
    assert_eq!(std::fs::read(&file).unwrap(), before, "nothing was written");
}

#[test]
fn update_side_chats_unknown_chat_is_none_and_bad_id_is_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ChatStore::new(tmp.path());
    // parity: chats.ts:237-238 — null when the chat is gone.
    assert_eq!(
        store.update_side_chats("chat_missing", |t| t).unwrap(),
        None
    );
    assert!(matches!(
        store.update_side_chats("../x", |t| t),
        Err(StoreError::InvalidChatId(_))
    ));
}
