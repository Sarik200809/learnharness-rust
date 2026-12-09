//! Job store behavior. parity: learnharness/src/store/jobs.ts,
//! learnharness/tests/jobs.test.ts:255-315 — spec 01 §2.5

use std::fs;
use std::path::Path;

use lh_core::jobs::{CreateJobInit, PluginJobMetadata};
use lh_store::{JobStore, StoreError};
use serde_json::{json, Map};

fn init(kind: &str, chat_id: &str, tool_call_id: &str) -> CreateJobInit {
    CreateJobInit {
        kind: kind.into(),
        chat_id: chat_id.into(),
        tool_call_id: tool_call_id.into(),
        ..Default::default()
    }
}

fn patch(pairs: &[(&str, serde_json::Value)]) -> Map<String, serde_json::Value> {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert((*k).to_string(), v.clone());
    }
    m
}

fn keys(record: &lh_core::jobs::JobRecord) -> Vec<String> {
    record.0.keys().cloned().collect()
}

fn job_file(data: &Path, id: &str) -> std::path::PathBuf {
    data.join("jobs").join(format!("{id}.json"))
}

// parity: learnharness/tests/jobs.test.ts:256-283
#[test]
fn create_get_update_list_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let store = JobStore::new(tmp.path());

    let job = store
        .create_job(init("research", "chat_storetest", "call-store"))
        .unwrap();
    assert!(job.id().starts_with("job_"), "{}", job.id());
    assert_eq!(job.status(), "running");
    assert_eq!(job.activity(), "starting");
    assert_eq!(
        keys(&job),
        [
            "id",
            "kind",
            "chatId",
            "toolCallId",
            "status",
            "activity",
            "createdAt",
            "updatedAt"
        ],
        "exact create key order, no input/plugin when unset"
    );
    assert_eq!(job.created_at(), job.updated_at());

    let loaded = store.get_job(job.id()).expect("getJob round-trips");
    assert_eq!(loaded.tool_call_id(), "call-store");
    assert_eq!(loaded.kind(), "research");

    let updated = store
        .update_job(
            job.id(),
            &patch(&[
                ("activity", json!("web_search: \"test\"")),
                ("status", json!("done")),
                ("result", json!({"brief": "b"})),
            ]),
        )
        .unwrap()
        .expect("update lands");
    assert_eq!(updated.activity(), "web_search: \"test\"");
    assert_eq!(updated.status(), "done");
    assert!(updated.updated_at() >= job.updated_at());
    assert_eq!(
        updated.tool_call_id(),
        "call-store",
        "immutable identity survives"
    );
    assert_eq!(
        store.get_job(updated.id()).unwrap().tool_call_id(),
        "call-store"
    );
    assert_eq!(
        keys(&updated),
        [
            "id",
            "kind",
            "chatId",
            "toolCallId",
            "status",
            "activity",
            "createdAt",
            "updatedAt",
            "result"
        ],
        "existing keys keep position; the new result key appends"
    );

    let listed = store.list_jobs("chat_storetest");
    assert!(listed.iter().any(|j| j.id() == job.id()));
    assert!(
        !store
            .list_jobs("chat_other")
            .iter()
            .any(|j| j.id() == job.id()),
        "jobs are scoped to their chat"
    );

    let by_tool = store.find_job_by_tool_call_id("chat_storetest", "call-store");
    assert_eq!(
        by_tool.as_ref().map(|j| j.id().to_string()),
        Some(job.id().to_string())
    );
    assert!(store
        .find_job_by_tool_call_id("chat_storetest", "call-missing")
        .is_none());
}

#[test]
fn create_with_input_activity_and_plugin_key_order() {
    let tmp = tempfile::tempdir().unwrap();
    let store = JobStore::new(tmp.path());
    let mut init = init("plugin", "chat_p", "call-p");
    init.input = Some(json!({"brief": "b"}));
    init.activity = Some("working".into());
    init.plugin = Some(PluginJobMetadata {
        plugin_id: "example".into(),
        tool_name: "task".into(),
        worker_id: "worker".into(),
        request_id: "request".into(),
        ..Default::default()
    });
    let job = store.create_job(init).unwrap();
    assert_eq!(
        keys(&job),
        [
            "id",
            "kind",
            "chatId",
            "toolCallId",
            "input",
            "status",
            "activity",
            "createdAt",
            "updatedAt",
            "plugin"
        ]
    );
    assert_eq!(job.activity(), "working");
    let text = fs::read_to_string(job_file(tmp.path(), job.id())).unwrap();
    assert!(!text.ends_with('\n'), "tab-indented, no trailing newline");
    assert!(
        text.contains("\n\t\"id\": \"job_"),
        "tab indentation: {text:.80}"
    );
    assert!(!job.0.contains_key("version"), "no version stamp on jobs");
}

// parity: ports.ts:185-186 — identity fields are immutable; spec 01 §2.5
#[test]
fn update_ignores_identity_fields_and_honors_explicit_updated_at() {
    let tmp = tempfile::tempdir().unwrap();
    let store = JobStore::new(tmp.path());
    let job = store
        .create_job(init("research", "chat_idtest", "call-id"))
        .unwrap();

    let updated = store
        .update_job(
            job.id(),
            &patch(&[
                ("id", json!("job_evil")),
                ("kind", json!("demo")),
                ("chatId", json!("chat_evil")),
                ("toolCallId", json!("call-evil")),
                ("createdAt", json!("1970-01-01T00:00:00.000Z")),
                ("activity", json!("patched")),
                ("updatedAt", json!("2026-02-02T00:00:00.000Z")),
            ]),
        )
        .unwrap()
        .unwrap();
    assert_eq!(updated.id(), job.id());
    assert_eq!(updated.kind(), "research");
    assert_eq!(updated.chat_id(), "chat_idtest");
    assert_eq!(updated.tool_call_id(), "call-id");
    assert_eq!(updated.created_at(), job.created_at());
    assert_eq!(updated.activity(), "patched");
    assert_eq!(
        updated.updated_at(),
        "2026-02-02T00:00:00.000Z",
        "explicit patch.updatedAt honored"
    );
    assert_eq!(
        store.get_job("job_evil"),
        None,
        "identity rewrite wrote no new file"
    );

    // Missing id: null, nothing written.
    assert!(store
        .update_job("job_missing", &patch(&[("activity", json!("noop"))]))
        .unwrap()
        .is_none());
    assert!(store.get_job("job_missing").is_none());
}

#[test]
fn list_sorts_by_updated_at_desc_and_skips_foreign_files() {
    let tmp = tempfile::tempdir().unwrap();
    let store = JobStore::new(tmp.path());
    let a = store
        .create_job(init("research", "chat_sort", "call-a"))
        .unwrap();
    let b = store
        .create_job(init("demo", "chat_sort", "call-b"))
        .unwrap();
    let c = store
        .create_job(init("visual", "chat_sort", "call-c"))
        .unwrap();
    let other = store
        .create_job(init("pdf", "chat_other", "call-o"))
        .unwrap();

    // Deterministic order via honored patch.updatedAt (jobs.ts comment).
    for (job, at) in [
        (&a, "2026-01-01T00:00:00.000Z"),
        (&b, "2026-01-03T00:00:00.000Z"),
        (&c, "2026-01-02T00:00:00.000Z"),
    ] {
        store
            .update_job(job.id(), &patch(&[("updatedAt", json!(at))]))
            .unwrap()
            .unwrap();
    }
    let dir = tmp.path().join("jobs");
    fs::write(dir.join("notes.txt"), "x").unwrap();
    fs::write(dir.join("job_broken.json"), "{ not json").unwrap();
    fs::write(dir.join("job_null.json"), "null").unwrap();

    let listed = store.list_jobs("chat_sort");
    let ids: Vec<&str> = listed.iter().map(|j| j.id()).collect();
    assert_eq!(ids, [b.id(), c.id(), a.id()], "newest updatedAt first");
    assert!(!ids.contains(&other.id()));

    // Find-by-tool-call returns the first (newest) record for the call.
    let dup = store
        .create_job(init("research", "chat_sort", "call-a"))
        .unwrap();
    store
        .update_job(
            dup.id(),
            &patch(&[("updatedAt", json!("2026-01-04T00:00:00.000Z"))]),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        store
            .find_job_by_tool_call_id("chat_sort", "call-a")
            .map(|j| j.id().to_string()),
        Some(dup.id().to_string()),
        "spawn dedup sees the newest record for a tool call"
    );
}

#[test]
fn delete_jobs_for_chat_counts_and_cleans_temps() {
    let tmp = tempfile::tempdir().unwrap();
    let store = JobStore::new(tmp.path());
    let a = store
        .create_job(init("research", "chat_del", "call-1"))
        .unwrap();
    let b = store
        .create_job(init("demo", "chat_del", "call-2"))
        .unwrap();
    let keep = store
        .create_job(init("pdf", "chat_keep", "call-3"))
        .unwrap();
    let dir = tmp.path().join("jobs");
    fs::write(dir.join(format!("{}.json.tmp-stale", a.id())), "x").unwrap();

    assert_eq!(store.delete_jobs_for_chat("chat_del"), 2);
    assert!(store.get_job(a.id()).is_none());
    assert!(store.get_job(b.id()).is_none());
    assert!(store.get_job(keep.id()).is_some(), "other chats untouched");
    assert_eq!(
        fs::read_dir(&dir).unwrap().count(),
        1,
        "leftover temp beside the deleted job is gone"
    );
    assert_eq!(
        store.delete_jobs_for_chat("chat_del"),
        0,
        "a zero-file delete counts zero"
    );
}

#[test]
fn corrupt_and_invalid_records_read_as_none() {
    let tmp = tempfile::tempdir().unwrap();
    let store = JobStore::new(tmp.path());
    let dir = tmp.path().join("jobs");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("job_bad.json"), "{ not json").unwrap();
    fs::write(dir.join("job_list.json"), "[1,2]").unwrap();

    assert!(store.get_job("job_bad").is_none(), "corrupt file -> None");
    assert!(store.get_job("job_list").is_none(), "non-object -> None");
    assert!(
        store.list_jobs("chat_any").is_empty(),
        "list skips corrupt records"
    );

    for id in ["", "../x", "a/b", "a.b", "é", "job_ok.json"] {
        assert!(
            store.get_job(id).is_none(),
            "invalid id {id:?} reads None (TS getJob catch)"
        );
        assert!(
            store
                .update_job(id, &patch(&[("activity", json!("x"))]))
                .unwrap()
                .is_none(),
            "invalid id {id:?} updates nothing"
        );
    }
}

#[test]
fn a_record_with_an_invalid_content_id_fails_its_write() {
    let tmp = tempfile::tempdir().unwrap();
    let store = JobStore::new(tmp.path());
    let dir = tmp.path().join("jobs");
    fs::create_dir_all(&dir).unwrap();
    // Filename id is valid; the content id (which writeJob names the
    // file by, TS jobs.ts:35) is not — the write must refuse.
    fs::write(
        dir.join("job_named.json"),
        "{\n\t\"id\": \"../evil\",\n\t\"kind\": \"research\",\n\t\"chatId\": \"chat_x\",\n\t\"toolCallId\": \"c\",\n\t\"status\": \"running\",\n\t\"activity\": \"starting\",\n\t\"createdAt\": \"2026-01-01T00:00:00.000Z\",\n\t\"updatedAt\": \"2026-01-01T00:00:00.000Z\"\n}",
    )
    .unwrap();
    let err = store
        .update_job("job_named", &patch(&[("activity", json!("x"))]))
        .unwrap_err();
    assert!(
        matches!(err, StoreError::InvalidJobId(ref id) if id == "../evil"),
        "{err:?}"
    );
    assert_eq!(err.to_string(), "Invalid job id: ../evil");
}

// parity: learnharness/tests/job-write-integration.test.ts:38-58 (strict
// half) — plugin-kind and plugin-linked jobs write 0600, native jobs do not.
#[cfg(unix)]
#[test]
fn strict_writes_are_0600_and_native_writes_are_not() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let store = JobStore::new(tmp.path());
    let mode_of = |id: &str| {
        fs::metadata(job_file(tmp.path(), id))
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    };

    let plugin_kind = store
        .create_job(init("plugin", "chat_s", "call-pk"))
        .unwrap();
    assert_eq!(mode_of(plugin_kind.id()), 0o600, "plugin kind is strict");

    let mut linked = init("research", "chat_s", "call-linked");
    linked.plugin = Some(PluginJobMetadata {
        plugin_id: "example".into(),
        tool_name: "task".into(),
        worker_id: "worker".into(),
        request_id: "request".into(),
        ..Default::default()
    });
    let linked = store.create_job(linked).unwrap();
    assert_eq!(
        mode_of(linked.id()),
        0o600,
        "plugin-linked native job is strict"
    );

    // An update keeps the strict mode (the temp carries it over rename).
    store
        .update_job(linked.id(), &patch(&[("status", json!("done"))]))
        .unwrap()
        .unwrap();
    assert_eq!(mode_of(linked.id()), 0o600);

    let native = store
        .create_job(init("research", "chat_s", "call-n"))
        .unwrap();
    assert_ne!(
        mode_of(native.id()),
        0o600,
        "native jobs keep the default mode"
    );
}

// parity: job-write-integration.test.ts:46-54 — a failed strict write
// never truncates the old record and leaves no temp behind.
#[cfg(unix)]
#[test]
fn failed_strict_write_leaves_old_bytes_and_no_temps() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let store = JobStore::new(tmp.path());
    let job = store
        .create_job(init("plugin", "chat_strictfail", "call-sf"))
        .unwrap();
    let file = job_file(tmp.path(), job.id());
    let before = fs::read_to_string(&file).unwrap();
    let dir = tmp.path().join("jobs");

    // Make the jobs dir read-only: the temp cannot be created, the
    // rename never happens, and the old bytes must survive intact.
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
    let result = store.update_job(job.id(), &patch(&[("status", json!("done"))]));
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();

    assert!(
        result.is_err(),
        "the write must fail loudly, got {result:?}"
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        before,
        "old record untouched"
    );
    let temps: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".tmp-"))
        .collect();
    assert!(temps.is_empty(), "no leftover temps: {temps:?}");
}

#[cfg(unix)]
#[test]
fn failed_write_leaves_no_temp_behind() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let store = JobStore::new(tmp.path());
    let job = store
        .create_job(init("research", "chat_wf", "call-wf"))
        .unwrap();
    let file = job_file(tmp.path(), job.id());
    let before = fs::read_to_string(&file).unwrap();
    let dir = tmp.path().join("jobs");
    // Read-only dir: the record still reads, but the atomic temp
    // cannot be created — the write fails and no temp is left
    // (atomic.rs law; the strict twin is the test above).
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
    let result = store.update_job(job.id(), &patch(&[("status", json!("done"))]));
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        result.is_err(),
        "the write must fail loudly, got {result:?}"
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        before,
        "old record untouched"
    );
    let leftovers: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".tmp-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp cleaned on failure: {leftovers:?}"
    );
}
