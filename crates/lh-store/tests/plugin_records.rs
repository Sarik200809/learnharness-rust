//! Plugin task/agent record stores, safe data paths and plugins-state.
//! parity: learnharness/src/store/plugin-task-records.ts,
//! plugin-agent-records.ts, plugin-data-paths.ts,
//! learnharness/tests/plugin-task-records.test.ts,
//! src/server/plugin-host.ts:117-145 — spec 01 §2.11, spec 05 §2.1.

use std::fs;
use std::path::PathBuf;

use lh_core::plugins::PluginsState;
use lh_store::plugin_agent_records::{PluginAgentRecord, PluginAgentStore};
use lh_store::plugin_data_paths::{
    safe_plugin_data_directory, CorePluginDataLocation, PluginDataOrigin,
};
use lh_store::plugin_task_records::{PluginTaskRecord, PluginTaskStore, INTERRUPTED_ERROR_MESSAGE};
use lh_store::plugins_state::PluginsStateStore;
use serde_json::{json, Map, Value};

fn task_map() -> Map<String, Value> {
    // parity: learnharness/tests/plugin-task-records.test.ts:13-16
    let mut map = Map::new();
    let mut put = |k: &str, v: Value| {
        map.insert(k.to_string(), v);
    };
    put("version", json!(1));
    put("id", json!("task_one"));
    put("definitionId", json!("worker"));
    put("requestId", json!("request_one"));
    put("input", json!({"source": "trusted"}));
    put("prompt", json!("Explicit instructions"));
    put("model", json!({"provider": "fixture", "id": "offline"}));
    put("purpose", json!("background"));
    put("maxTurns", json!(3));
    put("createdAt", json!("2026-10-31T00:00:00.000Z"));
    put("updatedAt", json!("2026-10-31T00:00:00.000Z"));
    put("status", json!("queued"));
    put("turns", json!(0));
    put(
        "messages",
        json!([{"role": "user", "content": "Explicit instructions", "timestamp": 1}]),
    );
    map
}

fn task_record() -> PluginTaskRecord {
    PluginTaskRecord(task_map())
}

fn succeeded(result: Value) -> PluginTaskRecord {
    let mut map = task_map();
    map.insert("status".into(), json!("succeeded"));
    map.insert("result".into(), result);
    map.insert("completedAt".into(), json!("2026-10-31T00:01:00.000Z"));
    PluginTaskRecord(map)
}

fn mutated(record: &PluginTaskRecord, key: &str, value: Option<Value>) -> PluginTaskRecord {
    let mut map = record.0.clone();
    match value {
        Some(v) => {
            map.insert(key.to_string(), v);
        }
        None => {
            map.remove(key);
        }
    }
    PluginTaskRecord(map)
}

fn err_text<T: std::fmt::Debug, E: std::fmt::Display>(result: Result<T, E>) -> String {
    result.unwrap_err().to_string()
}

// ---------------------------------------------------------------- tasks

#[test]
fn task_store_lazy_reads_then_round_trips() {
    // parity: plugin-task-records.test.ts:19-29
    let dir = tempfile::tempdir().unwrap();
    let tasks_dir = dir.path().join("data").join("tasks");
    let store = PluginTaskStore::new(&tasks_dir);
    assert_eq!(store.get("missing").unwrap(), None);
    assert_eq!(store.list().unwrap(), Vec::new());
    assert!(
        !dir.path().join("data").exists(),
        "reads must not create dirs"
    );

    let value = succeeded(json!({"final": 0}));
    store.save(&value).unwrap();
    assert_eq!(store.get("task_one").unwrap(), Some(value.clone()));
    assert_eq!(store.list().unwrap(), vec![value.clone()]);
    let names: Vec<String> = fs::read_dir(&tasks_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["task_one.json"]);
    assert!(!dir.path().join("chats").exists());

    // Detached reads: mutating a returned record changes nothing on disk.
    let mut copy = store.get("task_one").unwrap().unwrap();
    copy.0.get_mut("result").unwrap()["final"] = json!(999);
    assert_eq!(
        store.get("task_one").unwrap().unwrap().result(),
        Some(&json!({"final": 0}))
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(tasks_dir.join("task_one.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn task_file_bytes_are_tab_indented_without_trailing_newline() {
    // parity: plugin-task-records.ts:98 JSON.stringify(record, null, "\t")
    let dir = tempfile::tempdir().unwrap();
    let store = PluginTaskStore::new(&dir.path().join("tasks"));
    store.save(&succeeded(json!({"final": 0}))).unwrap();
    let bytes = fs::read_to_string(dir.path().join("tasks/task_one.json")).unwrap();
    let expected = concat!(
        "{\n",
        "\t\"version\": 1,\n",
        "\t\"id\": \"task_one\",\n",
        "\t\"definitionId\": \"worker\",\n",
        "\t\"requestId\": \"request_one\",\n",
        "\t\"input\": {\n",
        "\t\t\"source\": \"trusted\"\n",
        "\t},\n",
        "\t\"prompt\": \"Explicit instructions\",\n",
        "\t\"model\": {\n",
        "\t\t\"provider\": \"fixture\",\n",
        "\t\t\"id\": \"offline\"\n",
        "\t},\n",
        "\t\"purpose\": \"background\",\n",
        "\t\"maxTurns\": 3,\n",
        "\t\"createdAt\": \"2026-10-31T00:00:00.000Z\",\n",
        "\t\"updatedAt\": \"2026-10-31T00:00:00.000Z\",\n",
        "\t\"status\": \"succeeded\",\n",
        "\t\"turns\": 0,\n",
        "\t\"messages\": [\n",
        "\t\t{\n",
        "\t\t\t\"role\": \"user\",\n",
        "\t\t\t\"content\": \"Explicit instructions\",\n",
        "\t\t\t\"timestamp\": 1\n",
        "\t\t}\n",
        "\t],\n",
        "\t\"result\": {\n",
        "\t\t\"final\": 0\n",
        "\t},\n",
        "\t\"completedAt\": \"2026-10-31T00:01:00.000Z\"\n",
        "}",
    );
    assert_eq!(bytes, expected);
    assert!(!bytes.ends_with('\n'));
}

#[test]
fn task_unbounded_and_legacy_max_turns() {
    // parity: plugin-task-records.test.ts:31-47
    let dir = tempfile::tempdir().unwrap();
    let store = PluginTaskStore::new(&dir.path().join("tasks"));
    let unbounded = mutated(&task_record(), "maxTurns", None);
    store.save(&unbounded).unwrap();
    let got = store.get("task_one").unwrap().unwrap();
    assert!(!got.0.contains_key("maxTurns"));

    let mut legacy_map = task_map();
    legacy_map.insert("id".into(), json!("legacy"));
    legacy_map.insert("status".into(), json!("failed"));
    legacy_map.insert("completedAt".into(), json!("2026-10-31T00:01:00.000Z"));
    legacy_map.insert("turns".into(), json!(3));
    legacy_map.insert(
        "error".into(),
        json!({"code": "max_turns", "message": "Worker exhausted maxTurns without an accepted result"}),
    );
    let legacy = PluginTaskRecord(legacy_map);
    store.save(&legacy).unwrap();
    assert_eq!(store.get("legacy").unwrap(), Some(legacy));
    assert_eq!(store.list().unwrap().len(), 2);

    for bad in [
        json!(0),
        json!(-1),
        json!(1.5),
        Value::Null,
        json!("3"),
        json!(9_007_199_254_740_992u64),
    ] {
        let err = err_text(store.save(&mutated(&unbounded, "maxTurns", Some(bad.clone()))));
        assert!(
            err.contains("Corrupt or unsupported"),
            "maxTurns={bad}: {err}"
        );
    }
}

#[test]
fn task_falsy_results_persist() {
    // parity: plugin-task-records.test.ts:49-54. (The TS cases Infinity,
    // NaN, functions, BigInt and Date are unrepresentable in a
    // serde_json::Value, so there is nothing to refuse here.)
    let dir = tempfile::tempdir().unwrap();
    let store = PluginTaskStore::new(&dir.path().join("tasks"));
    for value in [json!(false), json!(0), json!(""), Value::Null] {
        store.save(&succeeded(value.clone())).unwrap();
        assert_eq!(
            store.get("task_one").unwrap().unwrap().result(),
            Some(&value)
        );
    }
}

#[test]
fn task_validator_matrix() {
    // parity: plugin-task-records.ts:14-47 — every rule, one refusal.
    let dir = tempfile::tempdir().unwrap();
    let store = PluginTaskStore::new(&dir.path().join("tasks"));
    let base = task_record();
    let corrupt = |record: &PluginTaskRecord, label: &str| match store.save(record) {
        Ok(()) => panic!("{label}: unexpectedly saved"),
        Err(e) => assert!(
            e.to_string()
                .contains("Corrupt or unsupported plugin task record: task_one"),
            "{label}: {e}"
        ),
    };
    let set = |key: &str, value: Value| mutated(&base, key, Some(value));
    let unset = |key: &str| mutated(&base, key, None);

    corrupt(&set("version", json!(2)), "version 2");
    // id-vs-filename mismatch is a read-path rule: save() names the file
    // after the record's own id, so validate against the filename id the
    // way get() does (plugin-task-records.ts:72).
    let mismatched = set("id", json!("different"));
    assert_eq!(
        err_text(mismatched.validate("task_one")),
        "Corrupt or unsupported plugin task record: task_one"
    );
    corrupt(&set("definitionId", json!("with.dot")), "definitionId dot");
    corrupt(
        &set("definitionId", json!("a".repeat(129))),
        "definitionId long",
    );
    corrupt(&set("definitionId", json!(4)), "definitionId number");
    corrupt(&set("requestId", json!("")), "requestId empty");
    corrupt(&set("requestId", json!(4)), "requestId number");
    corrupt(&set("createdAt", json!("not-a-date")), "createdAt garbage");
    corrupt(
        &set("createdAt", json!("2026-13-01T00:00:00Z")),
        "createdAt month 13",
    );
    corrupt(&set("updatedAt", json!(1)), "updatedAt number");
    corrupt(&set("prompt", json!(4)), "prompt number");
    corrupt(&unset("input"), "input key required");
    corrupt(&set("turns", json!(-1)), "turns negative");
    corrupt(&set("turns", json!(1.5)), "turns fractional");
    corrupt(&unset("turns"), "turns missing");
    corrupt(&set("purpose", json!("other")), "purpose");
    corrupt(
        &set("model", json!({"provider": "  ", "id": "m"})),
        "model provider blank",
    );
    corrupt(
        &set("model", json!({"provider": "p", "id": ""})),
        "model id blank",
    );
    corrupt(&set("model", json!("p/m")), "model not object");
    corrupt(
        &set(
            "model",
            json!({"provider": "p", "id": "m", "thinkingLevel": "huge"}),
        ),
        "thinkingLevel",
    );
    corrupt(
        &set(
            "model",
            json!({"provider": "p", "id": "m", "thinkingLevel": Value::Null}),
        ),
        "thinkingLevel null present",
    );
    corrupt(&set("timeoutMs", json!(0)), "timeoutMs 0");
    corrupt(&set("timeoutMs", json!(-5)), "timeoutMs negative");
    corrupt(&set("timeoutMs", json!(1.5)), "timeoutMs fractional");
    corrupt(&set("activity", json!(4)), "activity number");
    corrupt(&set("status", json!("done")), "status bogus");
    corrupt(&unset("messages"), "messages missing");
    corrupt(&set("messages", json!([])), "messages empty");
    corrupt(&set("messages", json!("x")), "messages not array");
    corrupt(&set("messages", json!([4])), "message not object");
    corrupt(
        &set(
            "messages",
            json!([{"role": "system", "content": "x", "timestamp": 1}]),
        ),
        "system role not allowed in tasks",
    );
    corrupt(
        &set("messages", json!([{"role": "user", "content": "x"}])),
        "message timestamp missing",
    );
    corrupt(
        &set(
            "messages",
            json!([{"role": "user", "content": "x", "timestamp": -1}]),
        ),
        "message timestamp negative",
    );
    corrupt(
        &set(
            "messages",
            json!([{"role": "user", "content": 4, "timestamp": 1}]),
        ),
        "message content number",
    );
    corrupt(
        &set("messages", json!([{"role": "user", "timestamp": 1}])),
        "message content missing",
    );
    // Assistant per-role shape (:37).
    let assistant_msg = |remove: &[&str]| {
        let mut msg = json!({
            "role": "assistant", "timestamp": 1,
            "content": [{"type": "text", "text": "hi"}],
            "api": "openai", "provider": "p", "model": "m",
            "usage": {}, "stopReason": "stop",
        });
        for key in remove {
            msg.as_object_mut().unwrap().remove(*key);
        }
        set("messages", json!([msg]))
    };
    for key in ["api", "provider", "model", "usage", "stopReason"] {
        corrupt(&assistant_msg(&[key]), &format!("assistant missing {key}"));
    }
    let mut rec = assistant_msg(&[]);
    rec.0.insert(
        "messages".into(),
        json!([{"role": "assistant", "timestamp": 1, "content": "text", "api": "a", "provider": "p", "model": "m", "usage": {}, "stopReason": "stop"}]),
    );
    corrupt(&rec, "assistant content must be array");
    let mut rec = assistant_msg(&[]);
    rec.0.insert(
        "messages".into(),
        json!([{"role": "assistant", "timestamp": 1, "content": [], "api": "a", "provider": "p", "model": "m", "usage": {}, "stopReason": "bogus"}]),
    );
    corrupt(&rec, "assistant stopReason bogus");
    store.save(&assistant_msg(&[])).unwrap(); // valid assistant shape passes

    // toolResult per-role shape (:38).
    let tool_result = |msg: Value| set("messages", json!([msg]));
    corrupt(
        &tool_result(
            json!({"role": "toolResult", "timestamp": 1, "content": [], "toolName": "t", "isError": false}),
        ),
        "toolResult toolCallId",
    );
    corrupt(
        &tool_result(
            json!({"role": "toolResult", "timestamp": 1, "content": [], "toolCallId": "c", "isError": false}),
        ),
        "toolResult toolName",
    );
    corrupt(
        &tool_result(
            json!({"role": "toolResult", "timestamp": 1, "content": "x", "toolCallId": "c", "toolName": "t", "isError": false}),
        ),
        "toolResult content",
    );
    corrupt(
        &tool_result(
            json!({"role": "toolResult", "timestamp": 1, "content": [], "toolCallId": "c", "toolName": "t", "isError": "no"}),
        ),
        "toolResult isError",
    );
    store
        .save(&tool_result(json!({"role": "toolResult", "timestamp": 1, "content": [{"type": "text", "text": "r"}], "toolCallId": "c", "toolName": "t", "isError": true})))
        .unwrap();

    // Usage shape (:40-45).
    corrupt(
        &set("usage", json!({"model": 4, "steps": 1})),
        "usage model",
    );
    corrupt(
        &set("usage", json!({"model": "m", "steps": 0})),
        "usage steps 0",
    );
    corrupt(&set("usage", json!({"model": "m"})), "usage steps missing");
    corrupt(
        &set(
            "usage",
            json!({"model": "m", "steps": 1, "inputTokens": -1}),
        ),
        "usage negative",
    );
    corrupt(
        &set(
            "usage",
            json!({"model": "m", "steps": 1, "cacheWrite1hTokens": "x"}),
        ),
        "usage token type",
    );
    corrupt(
        &set("usage", json!({"model": "m", "steps": 1, "calls": {}})),
        "usage calls",
    );
    corrupt(
        &set("usage", json!({"model": "m", "steps": 1, "calls": [1]})),
        "usage calls elem",
    );
    corrupt(
        &set("usage", json!({"model": "m", "steps": 1, "lastStep": 4})),
        "usage lastStep",
    );
    corrupt(&set("usage", json!([])), "usage not object");
    store
        .save(&set(
            "usage",
            json!({"model": "m", "steps": 2, "inputTokens": 10, "outputTokens": 0, "calls": [{"inputTokens": 1}], "lastStep": {}}),
        ))
        .unwrap();

    // Inference options (:26 → plugin-validation.ts:90-116).
    corrupt(
        &set("options", json!({"apiKey": "not allowed"})),
        "options unknown key",
    );
    corrupt(&set("options", json!([])), "options array");
    corrupt(&set("options", Value::Null), "options null");
    corrupt(
        &set("options", json!({"temperature": -1})),
        "options temperature",
    );
    corrupt(
        &set("options", json!({"maxTokens": 0})),
        "options maxTokens 0",
    );
    corrupt(
        &set("options", json!({"timeoutMs": 1.5})),
        "options timeoutMs fractional",
    );
    corrupt(
        &set("options", json!({"reasoning": "off"})),
        "options reasoning off refused",
    );
    corrupt(
        &set("options", json!({"cacheRetention": "forever"})),
        "options cacheRetention",
    );
    corrupt(
        &set("options", json!({"toolChoice": "required"})),
        "options toolChoice",
    );
    corrupt(
        &set("options", json!({"thinkingBudgets": {"max": 5}})),
        "options budget key",
    );
    corrupt(
        &set("options", json!({"thinkingBudgets": {"low": -1}})),
        "options budget value",
    );
    corrupt(
        &set("options", json!({"metadata": []})),
        "options metadata not object",
    );
    store
        .save(&set(
            "options",
            json!({
                "temperature": 0.5, "maxTokens": 100, "reasoning": "high",
                "cacheRetention": "long", "toolChoice": "auto",
                "thinkingBudgets": {"low": 10}, "metadata": {"k": [1, "x"]},
            }),
        ))
        .unwrap();

    // Unknown fields survive everywhere.
    let mut rec = base.clone();
    rec.0
        .insert("futureField".into(), json!({"nested": [1, 2]}));
    store.save(&rec).unwrap();
    assert_eq!(
        store.get("task_one").unwrap().unwrap().0.get("futureField"),
        Some(&json!({"nested": [1, 2]}))
    );
}

#[test]
fn task_terminal_consistency_matrix() {
    // parity: plugin-task-records.ts:29-34
    let dir = tempfile::tempdir().unwrap();
    let store = PluginTaskStore::new(&dir.path().join("tasks"));
    let base = task_record();
    let corrupt = |record: &PluginTaskRecord, label: &str| {
        let err = err_text(store.save(record));
        assert!(err.contains("Corrupt or unsupported"), "{label}: {err}");
    };
    let failed = |code: &str| {
        let mut m = task_map();
        m.insert("status".into(), json!("failed"));
        m.insert("completedAt".into(), json!("2026-10-31T00:01:00.000Z"));
        m.insert("error".into(), json!({"code": code, "message": "x"}));
        PluginTaskRecord(m)
    };
    // succeeded needs result + completedAt and no error key at all.
    let mut rec = succeeded(json!(1));
    rec.0.remove("result");
    corrupt(&rec, "succeeded without result");
    let mut rec = succeeded(json!(1));
    rec.0.remove("completedAt");
    corrupt(&rec, "succeeded without completedAt");
    let mut rec = succeeded(json!(1));
    rec.0.insert("error".into(), Value::Null);
    corrupt(&rec, "succeeded with error:null key");
    let mut rec = succeeded(json!(1));
    rec.0.insert("completedAt".into(), json!("junk"));
    corrupt(&rec, "succeeded completedAt garbage");

    // failed/cancelled/interrupted: no result, completedAt, coded error.
    let mut rec = failed("run_error");
    rec.0.insert("result".into(), json!(1));
    corrupt(&rec, "failed with result");
    let mut rec = failed("run_error");
    rec.0.remove("completedAt");
    corrupt(&rec, "failed without completedAt");
    let mut rec = failed("run_error");
    rec.0.remove("error");
    corrupt(&rec, "failed without error");
    let mut rec = failed("run_error");
    rec.0.insert("error".into(), json!("boom"));
    corrupt(&rec, "failed error not object");
    let mut rec = failed("run_error");
    rec.0
        .insert("error".into(), json!({"code": "run_error", "message": 4}));
    corrupt(&rec, "failed error message type");
    corrupt(&failed("bogus"), "error code bogus");
    // cancelled/interrupted must agree with their code...
    let mut rec = failed("timeout");
    rec.0.insert("status".into(), json!("cancelled"));
    corrupt(&rec, "cancelled with timeout code");
    let mut rec = failed("cancelled");
    rec.0.insert("status".into(), json!("interrupted"));
    corrupt(&rec, "interrupted with cancelled code");
    // ...but failed may carry any known code, including cancelled.
    store.save(&failed("cancelled")).unwrap();
    let mut rec = failed("cancelled");
    rec.0.insert("status".into(), json!("cancelled"));
    store.save(&rec).unwrap();

    // Non-terminal: no result, error or completedAt keys.
    for (key, value) in [
        ("result", json!(1)),
        ("error", json!({"code": "run_error", "message": "x"})),
        ("completedAt", json!("2026-10-31T00:01:00.000Z")),
    ] {
        for status in ["queued", "running"] {
            let mut rec = base.clone();
            rec.0.insert("status".into(), json!(status));
            rec.0.insert(key.into(), value.clone());
            corrupt(&rec, &format!("{status} with {key}"));
        }
    }
    // `running` itself is a valid save.
    let mut rec = base.clone();
    rec.0.insert("status".into(), json!("running"));
    store.save(&rec).unwrap();
}

#[test]
fn task_corrupt_files_throw_and_never_disappear() {
    // parity: plugin-task-records.test.ts:56-64
    let dir = tempfile::tempdir().unwrap();
    let tasks = dir.path().join("tasks");
    let store = PluginTaskStore::new(&tasks);
    store.save(&task_record()).unwrap();
    let file = tasks.join("task_one.json");

    for bad in [
        "{".to_string(),
        serde_json::to_string(&mutated(&task_record(), "version", Some(json!(2))).as_value())
            .unwrap(),
        serde_json::to_string(&mutated(&task_record(), "id", Some(json!("different"))).as_value())
            .unwrap(),
        serde_json::to_string(&mutated(&task_record(), "purpose", Some(json!("other"))).as_value())
            .unwrap(),
        serde_json::to_string(&mutated(&task_record(), "messages", Some(json!([]))).as_value())
            .unwrap(),
        serde_json::to_string(&mutated(&succeeded(json!(1)), "result", None).as_value()).unwrap(),
    ] {
        fs::write(&file, &bad).unwrap();
        let err = err_text(store.get("task_one"));
        assert!(err.contains("Corrupt"), "{bad}: {err}");
        let err = err_text(store.list());
        assert!(err.contains("Corrupt"), "list {bad}: {err}");
    }
    // Corrupt JSON gets its own message (:71).
    fs::write(&file, "{").unwrap();
    assert_eq!(
        err_text(store.get("task_one")),
        "Corrupt plugin task JSON: task_one"
    );

    for id in ["../escape", "with.dot", "", &"a".repeat(129)] {
        assert_eq!(err_text(store.get(id)), "Invalid plugin task id", "{id}");
        assert_eq!(
            err_text(store.save(&mutated(&task_record(), "id", Some(json!(id))))),
            "Invalid plugin task id",
            "{id}"
        );
    }
}

#[test]
fn task_invalid_save_preserves_previous_and_leaves_no_temp() {
    // parity: plugin-task-records.test.ts:66-74
    let dir = tempfile::tempdir().unwrap();
    let tasks = dir.path().join("tasks");
    let store = PluginTaskStore::new(&tasks);
    store.save(&task_record()).unwrap();
    let before = fs::read_to_string(tasks.join("task_one.json")).unwrap();
    assert!(store
        .save(&mutated(&task_record(), "turns", Some(json!(-1))))
        .is_err());
    assert_eq!(
        fs::read_to_string(tasks.join("task_one.json")).unwrap(),
        before
    );

    fs::create_dir(tasks.join("blocked.json")).unwrap();
    assert!(store
        .save(&mutated(&task_record(), "id", Some(json!("blocked"))))
        .is_err());
    let leftovers: Vec<String> = fs::read_dir(&tasks)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    assert_eq!(
        fs::read_to_string(tasks.join("task_one.json")).unwrap(),
        before
    );
}

#[test]
fn task_unsafe_files_are_refused() {
    // parity: plugin-task-records.test.ts:76-82
    let dir = tempfile::tempdir().unwrap();
    let tasks = dir.path().join("tasks");
    let store = PluginTaskStore::new(&tasks);
    fs::create_dir_all(tasks.join("folder.json")).unwrap();
    assert_eq!(
        err_text(store.get("folder")),
        "Unsafe plugin task file: folder"
    );
    assert!(err_text(store.list()).contains("Unsafe"));
    fs::remove_dir(tasks.join("folder.json")).unwrap();

    #[cfg(unix)]
    {
        let outside = tasks.join("outside.txt");
        fs::write(
            &outside,
            serde_json::to_string(&task_record().as_value()).unwrap(),
        )
        .unwrap();
        std::os::unix::fs::symlink(&outside, tasks.join("task_one.json")).unwrap();
        assert_eq!(
            err_text(store.get("task_one")),
            "Unsafe plugin task file: task_one"
        );
        assert!(err_text(store.list()).contains("Unsafe"));
    }
}

#[test]
fn task_read_by_task_and_request_id() {
    // parity: plugin-task-records.ts:137-152; plugin-task-records.test.ts:84-117
    let dir = tempfile::tempdir().unwrap();
    let tasks = dir.path().join("fixture-plugin").join("data").join("tasks");
    let store = PluginTaskStore::new(&tasks);
    store.save(&succeeded(json!(0))).unwrap();
    let before = fs::read_to_string(tasks.join("task_one.json")).unwrap();

    assert_eq!(
        store
            .read_by_task_id("task_one", Some("request_one"))
            .unwrap(),
        Some(succeeded(json!(0)))
    );
    assert_eq!(
        err_text(store.read_by_task_id("task_one", Some("different"))),
        "Plugin task/request identity mismatch"
    );
    assert_eq!(store.read_by_task_id("missing", None).unwrap(), None);
    assert_eq!(
        store
            .read_by_request_id("request_one")
            .unwrap()
            .unwrap()
            .id(),
        "task_one"
    );
    assert_eq!(store.read_by_request_id("missing").unwrap(), None);
    assert_eq!(
        err_text(store.read_by_request_id("")),
        "Invalid plugin task request id"
    );
    assert_eq!(
        fs::read_to_string(tasks.join("task_one.json")).unwrap(),
        before
    );

    // Duplicate request identity throws on scan.
    let mut dup_map = task_map();
    dup_map.insert("id".into(), json!("duplicate"));
    store.save(&PluginTaskRecord(dup_map)).unwrap();
    assert_eq!(
        err_text(store.read_by_request_id("request_one")),
        "Duplicate plugin task request identity"
    );

    // Opaque unicode request ids are lookup keys, never paths (:98-104).
    let store2_dir = dir.path().join("other").join("tasks");
    let store2 = PluginTaskStore::new(&store2_dir);
    let weird = "../学習:chunk:[\"1\",2]";
    let mut rec = succeeded(json!(1));
    rec.0.insert("requestId".into(), json!(weird));
    store2.save(&rec).unwrap();
    assert_eq!(
        store2.read_by_request_id(weird).unwrap().unwrap().id(),
        "task_one"
    );
    let names: Vec<String> = fs::read_dir(&store2_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["task_one.json"]);
}

#[test]
fn task_recovery_sweep_interrupts_unfinished_only() {
    // parity: plugin-task-records.ts:173-180; plugin-task-records.test.ts:119-134
    let dir = tempfile::tempdir().unwrap();
    let tasks = dir.path().join("tasks");
    let store = PluginTaskStore::new(&tasks);
    store.save(&task_record()).unwrap(); // queued task_one
    let mut running = task_record();
    running.0.insert("id".into(), json!("running"));
    running.0.insert("requestId".into(), json!("running"));
    running.0.insert("status".into(), json!("running"));
    store.save(&running).unwrap();
    let mut ok_map = task_map();
    ok_map.insert("id".into(), json!("success"));
    ok_map.insert("requestId".into(), json!("success"));
    ok_map.insert("status".into(), json!("succeeded"));
    ok_map.insert("result".into(), json!(0));
    ok_map.insert("completedAt".into(), json!("2026-10-31T00:01:00.000Z"));
    store.save(&PluginTaskRecord(ok_map)).unwrap();
    let success_before = fs::read_to_string(tasks.join("success.json")).unwrap();

    let now = "2026-11-01T12:00:00.000Z";
    let ids = store.recovery_sweep(now).unwrap();
    assert_eq!(ids, ["running", "task_one"]);

    let interrupted = store.get("task_one").unwrap().unwrap();
    assert_eq!(interrupted.status(), "interrupted");
    assert_eq!(interrupted.completed_at(), Some(now));
    assert_eq!(interrupted.updated_at(), now);
    assert_eq!(
        interrupted.error(),
        Some(&json!({"code": "interrupted", "message": INTERRUPTED_ERROR_MESSAGE}))
    );
    assert_eq!(
        store.get("running").unwrap().unwrap().status(),
        "interrupted"
    );
    assert_eq!(
        fs::read_to_string(tasks.join("success.json")).unwrap(),
        success_before,
        "terminal records are untouched"
    );

    // Idempotent: a second sweep rewrites nothing.
    let before = fs::read_to_string(tasks.join("task_one.json")).unwrap();
    assert_eq!(
        store.recovery_sweep("2026-11-02T00:00:00.000Z").unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(
        fs::read_to_string(tasks.join("task_one.json")).unwrap(),
        before
    );
    // Interrupted bytes still obey the no-trailing-newline law.
    assert!(!before.ends_with('\n') && before.starts_with("{\n\t\"version\": 1,"));
}

#[test]
fn task_recovery_sweep_corrupt_or_duplicate_rewrites_nothing() {
    // parity: plugin-task-records.ts:171-175 — whole package validates first.
    let dir = tempfile::tempdir().unwrap();
    let tasks = dir.path().join("tasks");
    let store = PluginTaskStore::new(&tasks);
    store.save(&task_record()).unwrap();
    let queued_before = fs::read_to_string(tasks.join("task_one.json")).unwrap();
    fs::write(tasks.join("broken.json"), "corrupt").unwrap();
    let err = err_text(store.recovery_sweep("2026-11-01T00:00:00.000Z"));
    assert!(err.contains("Corrupt"), "{err}");
    assert_eq!(
        fs::read_to_string(tasks.join("task_one.json")).unwrap(),
        queued_before
    );

    // Duplicate request ids.
    fs::remove_file(tasks.join("broken.json")).unwrap();
    let mut dup = task_record();
    dup.0.insert("id".into(), json!("duplicate"));
    store.save(&dup).unwrap();
    let err = err_text(store.recovery_sweep("2026-11-01T00:00:00.000Z"));
    assert_eq!(err, "Duplicate plugin task request identity");
    assert_eq!(
        fs::read_to_string(tasks.join("task_one.json")).unwrap(),
        queued_before
    );

    // Missing directory: empty sweep, nothing created.
    let missing = PluginTaskStore::new(&dir.path().join("absent").join("tasks"));
    assert_eq!(
        missing.recovery_sweep("2026-11-01T00:00:00.000Z").unwrap(),
        Vec::<String>::new()
    );
    assert!(!dir.path().join("absent").exists());
}

// ---------------------------------------------------------------- agents

fn agent_map() -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("version".into(), json!(1));
    map.insert("id".into(), json!("agent_one"));
    map.insert("definitionId".into(), json!("helper"));
    map.insert("createdAt".into(), json!("2026-10-31T00:00:00.000Z"));
    map.insert("updatedAt".into(), json!("2026-10-31T00:00:00.000Z"));
    map.insert(
        "messages".into(),
        json!([{"role": "user", "content": "hi", "timestamp": 1}]),
    );
    map.insert("pending".into(), json!([]));
    map.insert("acceptedInputs".into(), json!(["req_1"]));
    map.insert("status".into(), json!("idle"));
    map
}

fn agent_record() -> PluginAgentRecord {
    PluginAgentRecord(agent_map())
}

fn agent_mutated(record: &PluginAgentRecord, key: &str, value: Option<Value>) -> PluginAgentRecord {
    let mut map = record.0.clone();
    match value {
        Some(v) => {
            map.insert(key.to_string(), v);
        }
        None => {
            map.remove(key);
        }
    }
    PluginAgentRecord(map)
}

#[test]
fn agent_constructor_creates_dir_and_round_trips_with_trailing_newline() {
    // parity: plugin-agent-records.ts:34 (mkdir at construction), :61
    // (tab indent + trailing "\n")
    let dir = tempfile::tempdir().unwrap();
    let agents = dir.path().join("pkg").join("agents");
    let store = PluginAgentStore::new(&agents).unwrap();
    assert!(agents.is_dir());

    let record = agent_record();
    store.save(&record).unwrap();
    assert_eq!(store.get("agent_one").unwrap(), Some(record.clone()));
    assert_eq!(store.list().unwrap(), vec![record]);

    let bytes = fs::read_to_string(agents.join("agent_one.json")).unwrap();
    assert!(
        bytes.ends_with('\n') && !bytes.ends_with("\n\n"),
        "exactly one trailing LF"
    );
    assert!(
        bytes.starts_with("{\n\t\"version\": 1,"),
        "tab indent: {bytes:?}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(agents.join("agent_one.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
    assert_eq!(store.get("missing").unwrap(), None);
}

#[test]
fn agent_validator_matrix() {
    // parity: plugin-agent-records.ts:10-23 — note how much looser this
    // is than the task validator (string-only timestamps, role-only
    // message checks, empty arrays fine).
    let dir = tempfile::tempdir().unwrap();
    let store = PluginAgentStore::new(&dir.path().join("agents")).unwrap();
    let base = agent_record();
    let set = |key: &str, value: Value| agent_mutated(&base, key, Some(value));
    let invalid_record = |record: &PluginAgentRecord, label: &str| match store.save(record) {
        Ok(()) => panic!("{label}: unexpectedly saved"),
        Err(e) => assert_eq!(
            e.to_string(),
            "Invalid plugin agent record: agent_one",
            "{label}"
        ),
    };
    invalid_record(&set("version", json!(2)), "version");
    // id mismatch is checked against the filename id on read (and by
    // save() against the record's own id, which always matches there).
    assert_eq!(
        err_text(set("id", json!("other")).validate("agent_one")),
        "Invalid plugin agent record: agent_one"
    );
    invalid_record(&set("definitionId", json!(4)), "definitionId type");
    invalid_record(&set("messages", json!({})), "messages not array");
    invalid_record(&set("pending", json!("x")), "pending not array");
    invalid_record(
        &set("acceptedInputs", json!("x")),
        "acceptedInputs not array",
    );
    invalid_record(&set("acceptedInputs", json!([1])), "acceptedInputs elem");
    invalid_record(&set("createdAt", json!(1)), "createdAt type only");
    invalid_record(&set("status", json!("done")), "status");
    invalid_record(
        &set("pending", json!([{"toolName": "t"}])),
        "pending toolCallId",
    );
    invalid_record(
        &set("pending", json!([{"toolCallId": "c"}])),
        "pending toolName",
    );
    invalid_record(
        &set("pending", json!([{"toolCallId": 1, "toolName": "t"}])),
        "pending toolCallId type",
    );
    invalid_record(&set("pending", json!([null])), "pending null elem");
    invalid_record(&set("messages", json!([{"role": "bogus"}])), "message role");
    invalid_record(&set("messages", json!([null])), "message null elem");
    invalid_record(&set("messages", json!([{}])), "message role missing");

    // A bad definition id that *is* a string gets the identifier refusal.
    assert_eq!(
        err_text(store.save(&set("definitionId", json!("with.dot")))),
        "Invalid plugin agent identifier"
    );
    assert_eq!(
        err_text(store.save(&set("definitionId", json!("")))),
        "Invalid plugin agent identifier"
    );

    // Valid loosened shapes: empty arrays, system role, junk timestamps,
    // unchecked error field, unknown fields.
    for (label, record) in [
        ("empty messages", set("messages", json!([]))),
        (
            "system message",
            set("messages", json!([{"role": "system", "content": "s"}])),
        ),
        ("non-date strings", set("createdAt", json!("whenever"))),
        ("error unchecked", set("error", json!(4))),
        ("unknown field", set("future", json!(true))),
    ] {
        store
            .save(&record)
            .unwrap_or_else(|e| panic!("{label}: {e}"));
    }
    let mut combined = set("future", json!(true));
    combined.0.insert("error".into(), json!(4));
    store.save(&combined).unwrap();
    let got = store.get("agent_one").unwrap().unwrap();
    assert_eq!(got.0.get("future"), Some(&json!(true)));
    assert_eq!(got.0.get("error"), Some(&json!(4)));
}

#[test]
fn agent_corrupt_reads_wrap_and_invalid_saves_preserve() {
    // parity: plugin-agent-records.ts:44-45 (wrap), :57-62 (validate first)
    let dir = tempfile::tempdir().unwrap();
    let agents = dir.path().join("agents");
    let store = PluginAgentStore::new(&agents).unwrap();
    store.save(&agent_record()).unwrap();
    let before = fs::read_to_string(agents.join("agent_one.json")).unwrap();

    assert!(store
        .save(&agent_mutated(
            &agent_record(),
            "status",
            Some(json!("nope"))
        ))
        .is_err());
    assert_eq!(
        fs::read_to_string(agents.join("agent_one.json")).unwrap(),
        before
    );
    let leftovers: Vec<String> = fs::read_dir(&agents)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty());

    fs::write(agents.join("agent_one.json"), "{").unwrap();
    assert_eq!(
        err_text(store.get("agent_one")),
        "Unable to read plugin agent record agent_one"
    );
    let bad = agent_mutated(&agent_record(), "version", Some(json!(9)));
    fs::write(
        agents.join("agent_one.json"),
        serde_json::to_string(&bad.as_value()).unwrap(),
    )
    .unwrap();
    assert_eq!(
        err_text(store.get("agent_one")),
        "Unable to read plugin agent record agent_one"
    );
    assert!(err_text(store.list()).contains("Unable to read"));

    for id in ["../escape", "with.dot", "", &"a".repeat(129)] {
        assert_eq!(
            err_text(store.get(id)),
            "Invalid plugin agent identifier",
            "{id}"
        );
    }
}

#[test]
fn agent_interrupt_running_rewrites_only_running() {
    // parity: src/agent/plugin-agents.ts:118 + commit :98
    let dir = tempfile::tempdir().unwrap();
    let store = PluginAgentStore::new(&dir.path().join("agents")).unwrap();
    let mut running = agent_record();
    running.0.insert("status".into(), json!("running"));
    store.save(&running).unwrap();
    let mut waiting = agent_record();
    waiting.0.insert("id".into(), json!("agent_two"));
    waiting.0.insert("status".into(), json!("waiting"));
    store.save(&waiting).unwrap();

    let now = "2026-11-01T12:00:00.000Z";
    assert_eq!(store.interrupt_running(now).unwrap(), ["agent_one"]);
    let got = store.get("agent_one").unwrap().unwrap();
    assert_eq!(got.status(), "interrupted");
    assert_eq!(
        got.error(),
        Some("Run interrupted by restart; tools were not replayed")
    );
    assert_eq!(got.updated_at(), now);
    assert_eq!(store.get("agent_two").unwrap().unwrap().status(), "waiting");
    assert_eq!(store.interrupt_running(now).unwrap(), Vec::<String>::new());
    // Agent bytes keep their trailing newline after the rewrite.
    let bytes = fs::read_to_string(dir.path().join("agents/agent_one.json")).unwrap();
    assert!(bytes.ends_with('\n') && !bytes.ends_with("\n\n"));
}

#[cfg(unix)]
#[test]
fn agent_symlinked_dir_and_record_file_are_refused() {
    use std::os::unix::fs::symlink;

    // A symlinked agents root is refused at construction (mirrors the
    // task store's unsafe-directory refusal).
    let dir = tempfile::tempdir().unwrap();
    let real_agents = dir.path().join("real-agents");
    fs::create_dir_all(&real_agents).unwrap();
    let linked_agents = dir.path().join("agents");
    symlink(&real_agents, &linked_agents).unwrap();
    assert_eq!(
        err_text(PluginAgentStore::new(&linked_agents)),
        "Unsafe plugin agent store directory"
    );

    // A symlinked record file is refused on read, list and write,
    // even when the link target holds a perfectly valid record.
    let agents = dir.path().join("agents2");
    let store = PluginAgentStore::new(&agents).unwrap();
    let record = agent_record();
    store.save(&record).unwrap();
    let bytes = fs::read(agents.join("agent_one.json")).unwrap();
    let outside = dir.path().join("outside.json");
    fs::write(&outside, &bytes).unwrap();
    fs::remove_file(agents.join("agent_one.json")).unwrap();
    symlink(&outside, agents.join("agent_one.json")).unwrap();
    assert_eq!(
        err_text(store.get("agent_one")),
        "Unsafe plugin agent file: agent_one"
    );
    assert_eq!(
        err_text(store.list()),
        "Unsafe plugin agent file: agent_one"
    );
    assert_eq!(
        err_text(store.save(&record)),
        "Unsafe plugin agent file: agent_one"
    );
    // The link target was never written through.
    assert_eq!(fs::read(&outside).unwrap(), bytes);
}

#[cfg(unix)]
#[test]
fn agent_list_surfaces_non_utf8_json_filenames() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let dir = tempfile::tempdir().unwrap();
    let agents = dir.path().join("agents");
    let store = PluginAgentStore::new(&agents).unwrap();
    store.save(&agent_record()).unwrap();
    let bad = OsString::from_vec(b"bad\xff.json".to_vec());
    fs::write(agents.join(bad), "{}").unwrap();
    assert!(
        store.list().is_err(),
        "a non-UTF-8 .json filename must surface, not be skipped"
    );
}

// ------------------------------------------------------------ data paths

#[test]
fn data_paths_missing_levels_and_creation() {
    // parity: plugin-data-paths.ts:9-30
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("plugins");

    // create=false: missing root is None, nothing created.
    assert_eq!(
        safe_plugin_data_directory(&root, "my-plugin", PluginDataOrigin::Community, false).unwrap(),
        None
    );
    assert!(!root.exists());

    // create=true (community): root recursive, then <id>, then data/.
    let got = safe_plugin_data_directory(&root, "my-plugin", PluginDataOrigin::Community, true)
        .unwrap()
        .unwrap();
    assert_eq!(got, root.join("my-plugin").join("data"));
    assert!(got.is_dir());

    // Existing levels resolve again without create.
    assert_eq!(
        safe_plugin_data_directory(&root, "my-plugin", PluginDataOrigin::Community, false).unwrap(),
        Some(got.clone())
    );

    // Core: only [root, <id>] — no data/ level.
    let core_root = dir.path().join("core-plugin-data");
    let core = CorePluginDataLocation {
        directory: core_root.clone(),
        ids: vec!["flashcards".to_string()],
    };
    let got = safe_plugin_data_directory(&root, "flashcards", PluginDataOrigin::Core(&core), true)
        .unwrap()
        .unwrap();
    assert_eq!(got, core_root.join("flashcards"));
    assert!(got.is_dir());
    assert!(!got.join("data").exists());

    // A core-listed id never resolves under the community root, and a
    // non-core id ignores the core location.
    assert_eq!(
        safe_plugin_data_directory(&root, "other-plugin", PluginDataOrigin::Core(&core), false)
            .unwrap(),
        None
    );
}

#[test]
fn data_paths_refuse_bad_ids_and_unsafe_levels() {
    // parity: plugin-data-paths.ts:10,24 — "Invalid plugin id",
    // "Unsafe plugin data directory: <path>"
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("plugins");
    for bad in ["../escape", "MixedCase", "with.dot", "", "a--b", "-a"] {
        assert_eq!(
            err_text(safe_plugin_data_directory(
                &root,
                bad,
                PluginDataOrigin::Community,
                false
            )),
            "Invalid plugin id",
            "{bad}"
        );
    }

    // A plain file where <id> should be.
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("my-plugin"), "not a dir").unwrap();
    let err = err_text(safe_plugin_data_directory(
        &root,
        "my-plugin",
        PluginDataOrigin::Community,
        false,
    ));
    assert!(err.starts_with("Unsafe plugin data directory: "), "{err}");

    #[cfg(unix)]
    {
        // Symlink at the <id> level.
        let elsewhere = dir.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::remove_file(root.join("my-plugin")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join("linked-plugin")).unwrap();
        let err = err_text(safe_plugin_data_directory(
            &root,
            "linked-plugin",
            PluginDataOrigin::Community,
            false,
        ));
        assert!(err.starts_with("Unsafe plugin data directory: "), "{err}");

        // Symlink at the data/ level.
        let plugin_dir = root.join("real-plugin");
        let target = dir.path().join("data-target");
        fs::create_dir_all(&target).unwrap();
        fs::create_dir_all(&plugin_dir).unwrap();
        std::os::unix::fs::symlink(&target, plugin_dir.join("data")).unwrap();
        let err = err_text(safe_plugin_data_directory(
            &root,
            "real-plugin",
            PluginDataOrigin::Community,
            false,
        ));
        assert!(err.starts_with("Unsafe plugin data directory: "), "{err}");

        // Symlink at the root level itself.
        let real_root = dir.path().join("real-root");
        fs::create_dir_all(real_root.join("x-plugin")).unwrap();
        let link_root = dir.path().join("link-root");
        std::os::unix::fs::symlink(&real_root, &link_root).unwrap();
        let err = err_text(safe_plugin_data_directory(
            &link_root,
            "x-plugin",
            PluginDataOrigin::Community,
            false,
        ));
        assert!(err.starts_with("Unsafe plugin data directory: "), "{err}");
    }
}

// ------------------------------------------------------------ state file

#[test]
fn plugins_state_absent_defaults_and_compact_write() {
    // parity: plugin-host.ts:118 (default), :138-145 (compact, no LF)
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    let store = PluginsStateStore::new(data);
    let state = store.read().unwrap();
    assert_eq!(state, PluginsState::default());
    assert!(
        !data.join("plugins-state.json").exists(),
        "reads never create"
    );

    let mut state = PluginsState::default();
    state.set_enabled("flashcards", true);
    store.write(&state).unwrap();
    let bytes = fs::read_to_string(data.join("plugins-state.json")).unwrap();
    assert_eq!(
        bytes,
        r#"{"version":1,"enabled":{"flashcards":true},"communityEnabled":false,"catalog":{}}"#
    );
    assert!(!bytes.ends_with('\n'));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(data.join("plugins-state.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
    assert_eq!(store.read().unwrap(), state);
}

#[test]
fn plugins_state_corrupt_throws_and_never_resets() {
    // parity: plugin-host.ts:119-132 — unsafe/invalid state refuses.
    let dir = tempfile::tempdir().unwrap();
    let file: PathBuf = dir.path().join("plugins-state.json");
    let store = PluginsStateStore::new(dir.path());

    for (bad, message) in [
        ("{", "Invalid or unsupported plugins-state.json"),
        (
            r#"{"version":2,"enabled":{}}"#,
            "Invalid or unsupported plugins-state.json",
        ),
        (
            r#"{"version":1,"enabled":{"Bad_ID":true}}"#,
            "Invalid plugins-state.json enabled entry",
        ),
        (
            r#"{"version":1,"enabled":{},"communityEnabled":"yes"}"#,
            "Invalid community plugin mode",
        ),
    ] {
        fs::write(&file, bad).unwrap();
        assert_eq!(err_text(store.read()), message, "{bad}");
        assert_eq!(fs::read_to_string(&file).unwrap(), bad, "never rewritten");
    }

    // A directory where the file should be is unsafe, not absent.
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    assert_eq!(err_text(store.read()), "Unsafe plugins-state.json");

    #[cfg(unix)]
    {
        fs::remove_dir(&file).unwrap();
        let target = dir.path().join("state-target.json");
        fs::write(&target, r#"{"version":1,"enabled":{}}"#).unwrap();
        std::os::unix::fs::symlink(&target, &file).unwrap();
        assert_eq!(err_text(store.read()), "Unsafe plugins-state.json");
    }
}
