//! One JSON file per plugin worker task: `<plugin data>/tasks/<id>.json`.
//! TS: `src/store/plugin-task-records.ts` (validator :14-47, store
//! :51-117, recovery read :137-152, bootstrap sweep :157-184); record
//! type `src/core/plugin-workers.ts:40-60`. Spec 01 §2.11, spec 05 §2.4.
//!
//! Byte laws: tab-indented JSON with **no trailing newline**
//! (`plugin-task-records.ts:98`), temp file mode 0600 then rename, file
//! fsync plus directory fsync off Windows (:102-114). Corrupt records
//! throw — they are never skipped, reset or treated as missing.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::atomic::write_text_atomic;
use crate::error::StoreError;
use crate::json::{parse_ts_json, to_ts_json};

/// TS: `PluginTaskStatus` (`src/core/plugin-workers.ts:40`).
pub const TASK_STATUSES: [&str; 6] = [
    "queued",
    "running",
    "succeeded",
    "failed",
    "cancelled",
    "interrupted",
];

/// TS: `PluginTaskError.code` (`src/core/plugin-workers.ts:42`).
pub const TASK_ERROR_CODES: [&str; 7] = [
    "no_result",
    "max_turns",
    "timeout",
    "run_error",
    "storage_error",
    "cancelled",
    "interrupted",
];

/// The error TS stamps on restart-interrupted tasks
/// (`src/store/plugin-task-records.ts:179`).
pub const INTERRUPTED_ERROR_MESSAGE: &str =
    "Task interrupted by server restart; no work was replayed";

fn invalid(expected: &str) -> StoreError {
    StoreError::Corrupt(format!(
        "Corrupt or unsupported plugin task record: {expected}"
    ))
}

/// TS: `safeId` (`plugin-task-records.ts:10`):
/// `^[A-Za-z0-9_-]{1,128}$`.
pub fn is_safe_task_id(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The `*.json` filename for a directory entry, or `None` when the
/// entry is not a `.json` name. A non-UTF-8 `.json` name is an error,
/// never a silent skip (on Unix the suffix test runs on the raw
/// bytes, so `\xff.json` is caught rather than missed).
fn json_filename(name: &std::ffi::OsStr) -> Result<Option<String>, StoreError> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        if !name.as_bytes().ends_with(b".json") {
            return Ok(None);
        }
    }
    #[cfg(not(unix))]
    if !name.to_string_lossy().ends_with(".json") {
        return Ok(None);
    }
    name.to_str().map(str::to_string).map(Some).ok_or_else(|| {
        StoreError::Corrupt(format!(
            "Plugin task record filename is not valid UTF-8: {}",
            name.to_string_lossy()
        ))
    })
}

fn is_safe_int(value: &Value) -> bool {
    // TS: Number.isSafeInteger — |v| <= 2^53 - 1.
    const MAX_SAFE: i64 = 9_007_199_254_740_991;
    match value {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                (-MAX_SAFE..=MAX_SAFE).contains(&i)
            } else if let Some(u) = n.as_u64() {
                u <= MAX_SAFE as u64
            } else if let Some(f) = n.as_f64() {
                f.is_finite() && f.fract() == 0.0 && f.abs() <= MAX_SAFE as f64
            } else {
                false
            }
        }
        _ => false,
    }
}

fn as_safe_int(value: &Value) -> Option<i64> {
    if is_safe_int(value) {
        value.as_i64().or_else(|| value.as_f64().map(|f| f as i64))
    } else {
        None
    }
}

fn nonnegative(value: &Value) -> bool {
    value.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0)
}

/// TS: `timestamp` (`plugin-task-records.ts:12`): a string `Date.parse`
/// accepts. The formats TS actually writes (`toISOString`) plus the
/// other ISO forms JS parses are covered, matching the approximation
/// already used in `lh-core` (`plugin_questions::date_parses`).
fn timestamp_ok(value: &Value) -> bool {
    fn digits(bytes: &[u8], at: usize, len: usize) -> Option<u32> {
        let slice = bytes.get(at..at + len)?;
        if !slice.iter().all(u8::is_ascii_digit) {
            return None;
        }
        let mut n = 0u32;
        for &b in slice {
            n = n * 10 + u32::from(b - b'0');
        }
        Some(n)
    }
    fn days_in_month(year: u32, month: u32) -> u32 {
        match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 => {
                if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
                {
                    29
                } else {
                    28
                }
            }
            _ => 0,
        }
    }
    let Some(s) = value.as_str() else {
        return false;
    };
    let bytes = s.as_bytes();
    // Date: YYYY-MM-DD (what toISOString writes, plus the date-only form
    // JS also accepts).
    let Some(year) = digits(bytes, 0, 4) else {
        return false;
    };
    if bytes.get(4) != Some(&b'-') || bytes.get(7) != Some(&b'-') {
        return false;
    }
    let (Some(month), Some(day)) = (digits(bytes, 5, 2), digits(bytes, 8, 2)) else {
        return false;
    };
    if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return false;
    }
    let mut at = 10;
    if at == bytes.len() {
        return true;
    }
    // Optional time: [T ]HH:MM[:SS[.frac]][Z|±HH[:MM]|±HHMM].
    if !matches!(bytes.get(at), Some(b'T') | Some(b't') | Some(b' ')) {
        return false;
    }
    at += 1;
    let (Some(hour), Some(minute)) = (digits(bytes, at, 2), digits(bytes, at + 3, 2)) else {
        return false;
    };
    if bytes.get(at + 2) != Some(&b':') || hour > 23 || minute > 59 {
        return false;
    }
    at += 5;
    if bytes.get(at) == Some(&b':') {
        let Some(seconds) = digits(bytes, at + 1, 2) else {
            return false;
        };
        if seconds > 59 {
            return false;
        }
        at += 3;
        if bytes.get(at) == Some(&b'.') {
            at += 1;
            let start = at;
            while bytes.get(at).is_some_and(u8::is_ascii_digit) {
                at += 1;
            }
            if at == start {
                return false;
            }
        }
    }
    match bytes.get(at) {
        None => true,
        Some(b'Z') | Some(b'z') => at + 1 == bytes.len(),
        Some(b'+') | Some(b'-') => {
            at += 1;
            let Some(off_hour) = digits(bytes, at, 2) else {
                return false;
            };
            if off_hour > 23 {
                return false;
            }
            at += 2;
            if bytes.get(at) == Some(&b':') {
                at += 1;
            }
            if at == bytes.len() {
                return true;
            }
            let Some(off_min) = digits(bytes, at, 2) else {
                return false;
            };
            off_min <= 59 && at + 2 == bytes.len()
        }
        _ => false,
    }
}

/// TS: `validatePluginInferenceOptions`
/// (`src/core/plugin-validation.ts:90-116`), reduced to its verdict.
/// Returns false exactly where the TS function throws. The `metadata`
/// walk rejects non-finite numbers and non-JSON values, which
/// `serde_json::Value` cannot represent, so only its object shape
/// remains to check.
fn inference_options_ok(value: &Value) -> bool {
    const LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
    let Some(options) = value.as_object() else {
        return false;
    };
    for key in options.keys() {
        match key.as_str() {
            "temperature" | "maxTokens" | "timeoutMs" | "maxRetries" | "maxRetryDelayMs"
            | "cacheRetention" | "reasoning" | "thinkingBudgets" | "toolChoice" | "metadata" => {}
            _ => return false,
        }
    }
    for key in [
        "temperature",
        "maxTokens",
        "timeoutMs",
        "maxRetries",
        "maxRetryDelayMs",
    ] {
        if let Some(n) = options.get(key) {
            let Some(f) = n.as_f64() else { return false };
            if !f.is_finite() || f < 0.0 {
                return false;
            }
            if key != "temperature" && !is_safe_int(n) {
                return false;
            }
            if (key == "maxTokens" || key == "timeoutMs") && f == 0.0 {
                return false;
            }
        }
    }
    if let Some(v) = options.get("reasoning") {
        // "off" is refused here even though it is a thinking level.
        if !v
            .as_str()
            .is_some_and(|s| LEVELS.contains(&s) && s != "off")
        {
            return false;
        }
    }
    if let Some(v) = options.get("cacheRetention") {
        if !v
            .as_str()
            .is_some_and(|s| ["none", "short", "long"].contains(&s))
        {
            return false;
        }
    }
    if let Some(v) = options.get("toolChoice") {
        if !v.as_str().is_some_and(|s| ["auto", "none"].contains(&s)) {
            return false;
        }
    }
    if let Some(v) = options.get("thinkingBudgets") {
        let Some(budgets) = v.as_object() else {
            return false;
        };
        for (key, n) in budgets {
            if !["minimal", "low", "medium", "high"].contains(&key.as_str()) {
                return false;
            }
            if !is_safe_int(n) || n.as_f64().is_none_or(|f| f < 0.0) {
                return false;
            }
        }
    }
    if let Some(v) = options.get("metadata") {
        if !v.is_object() {
            return false;
        }
        fn json_safe(v: &Value) -> bool {
            match v {
                Value::Number(n) => n.as_f64().is_some_and(|f| f.is_finite()),
                Value::Array(items) => items.iter().all(json_safe),
                Value::Object(map) => map.values().all(json_safe),
                _ => true,
            }
        }
        if !json_safe(v) {
            return false;
        }
    }
    true
}

/// A plugin task record kept as its ordered JSON object, so unknown
/// fields and key order survive a read → write round trip (data
/// compatibility rule). TS: `PluginTaskRecord`
/// (`src/core/plugin-workers.ts:45-60`); strict validation in
/// `src/store/plugin-task-records.ts:14-47`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PluginTaskRecord(pub Map<String, Value>);

impl PluginTaskRecord {
    pub fn from_map(map: Map<String, Value>) -> Self {
        Self(map)
    }

    pub fn into_map(self) -> Map<String, Value> {
        self.0
    }

    pub fn as_value(&self) -> Value {
        Value::Object(self.0.clone())
    }

    fn str_field(&self, key: &str) -> &str {
        self.0.get(key).and_then(Value::as_str).unwrap_or_default()
    }

    pub fn id(&self) -> &str {
        self.str_field("id")
    }

    pub fn definition_id(&self) -> &str {
        self.str_field("definitionId")
    }

    pub fn request_id(&self) -> &str {
        self.str_field("requestId")
    }

    pub fn status(&self) -> &str {
        self.str_field("status")
    }

    pub fn prompt(&self) -> &str {
        self.str_field("prompt")
    }

    pub fn created_at(&self) -> &str {
        self.str_field("createdAt")
    }

    pub fn updated_at(&self) -> &str {
        self.str_field("updatedAt")
    }

    pub fn completed_at(&self) -> Option<&str> {
        self.0.get("completedAt").and_then(Value::as_str)
    }

    pub fn input(&self) -> Option<&Value> {
        self.0.get("input")
    }

    /// Present only for `succeeded` records; falsy JSON values are valid
    /// results, so presence is the signal, not truthiness.
    pub fn result(&self) -> Option<&Value> {
        self.0.get("result")
    }

    pub fn error(&self) -> Option<&Value> {
        self.0.get("error")
    }

    pub fn turns(&self) -> Option<i64> {
        self.0.get("turns").and_then(as_safe_int)
    }

    /// TS: `validate` (`src/store/plugin-task-records.ts:14-47`): every
    /// failure is the one `Corrupt or unsupported plugin task record:
    /// <expected>` refusal.
    pub fn validate(&self, expected_id: &str) -> Result<(), StoreError> {
        validate_task_value(&self.as_value(), expected_id)
    }
}

fn validate_task_value(value: &Value, expected: &str) -> Result<(), StoreError> {
    // Parity: learnharness/src/store/plugin-task-records.ts:14-47.
    let Some(r) = value.as_object() else {
        return Err(invalid(expected));
    };
    let version_ok = r.get("version").and_then(Value::as_f64) == Some(1.0);
    let id = r.get("id").and_then(Value::as_str);
    if !version_ok
        || id != Some(expected)
        || !id.is_some_and(is_safe_task_id)
        || !r
            .get("definitionId")
            .and_then(Value::as_str)
            .is_some_and(is_safe_task_id)
        || !r
            .get("requestId")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    {
        return Err(invalid(expected));
    }
    if !r.get("createdAt").is_some_and(timestamp_ok)
        || !r.get("updatedAt").is_some_and(timestamp_ok)
        || !matches!(r.get("prompt"), Some(Value::String(_)))
        || !r.contains_key("input")
    {
        return Err(invalid(expected));
    }
    if let Some(max_turns) = r.get("maxTurns") {
        if as_safe_int(max_turns).is_none_or(|n| n < 1) {
            return Err(invalid(expected));
        }
    }
    if r.get("turns").and_then(as_safe_int).is_none_or(|n| n < 0) {
        return Err(invalid(expected));
    }
    if !matches!(
        r.get("purpose").and_then(Value::as_str),
        Some("user") | Some("background")
    ) {
        return Err(invalid(expected));
    }
    let model_ok = r
        .get("model")
        .and_then(Value::as_object)
        .is_some_and(|model| {
            model
                .get("provider")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
                && model
                    .get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty())
        });
    if !model_ok {
        return Err(invalid(expected));
    }
    if let Some(model) = r.get("model").and_then(Value::as_object) {
        if let Some(level) = model.get("thinkingLevel") {
            if !level.as_str().is_some_and(|s| {
                ["off", "minimal", "low", "medium", "high", "xhigh", "max"].contains(&s)
            }) {
                return Err(invalid(expected));
            }
        }
    }
    if let Some(timeout) = r.get("timeoutMs") {
        if as_safe_int(timeout).is_none_or(|n| n < 1) {
            return Err(invalid(expected));
        }
    }
    if let Some(options) = r.get("options") {
        if !inference_options_ok(options) {
            return Err(invalid(expected));
        }
    }
    if let Some(activity) = r.get("activity") {
        if !activity.is_string() {
            return Err(invalid(expected));
        }
    }
    let status = r.get("status").and_then(Value::as_str);
    if !status.is_some_and(|s| TASK_STATUSES.contains(&s)) {
        return Err(invalid(expected));
    }
    let status = status.unwrap_or_default();
    if status == "succeeded" {
        if !r.contains_key("result")
            || !r.get("completedAt").is_some_and(timestamp_ok)
            || r.contains_key("error")
        {
            return Err(invalid(expected));
        }
    } else if ["failed", "cancelled", "interrupted"].contains(&status) {
        let terminal_ok = !r.contains_key("result")
            && r.get("completedAt").is_some_and(timestamp_ok)
            && r.get("error")
                .and_then(Value::as_object)
                .is_some_and(|error| {
                    error.get("message").is_some_and(Value::is_string)
                        && error
                            .get("code")
                            .and_then(Value::as_str)
                            .is_some_and(|c| TASK_ERROR_CODES.contains(&c))
                });
        if !terminal_ok {
            return Err(invalid(expected));
        }
        let code = r
            .get("error")
            .and_then(Value::as_object)
            .and_then(|e| e.get("code"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        if (status == "cancelled" && code != "cancelled")
            || (status == "interrupted" && code != "interrupted")
        {
            return Err(invalid(expected));
        }
    } else if r.contains_key("result") || r.contains_key("error") || r.contains_key("completedAt") {
        return Err(invalid(expected));
    }
    let messages = r.get("messages").and_then(Value::as_array);
    let messages_ok = messages.is_some_and(|messages| {
        !messages.is_empty()
            && messages.iter().all(|m| {
                let Some(m) = m.as_object() else { return false };
                matches!(
                    m.get("role").and_then(Value::as_str),
                    Some("user") | Some("assistant") | Some("toolResult")
                ) && m.get("timestamp").is_some_and(nonnegative)
                    && matches!(
                        m.get("content"),
                        Some(Value::String(_)) | Some(Value::Array(_))
                    )
            })
    });
    if !messages_ok {
        return Err(invalid(expected));
    }
    let empty: Vec<Value> = Vec::new();
    for m in messages.unwrap_or(&empty) {
        let Some(m) = m.as_object() else { continue };
        let role = m.get("role").and_then(Value::as_str);
        if role == Some("assistant") {
            let ok = m.get("api").is_some_and(Value::is_string)
                && m.get("provider").is_some_and(Value::is_string)
                && m.get("model").is_some_and(Value::is_string)
                && matches!(m.get("content"), Some(Value::Array(_)))
                && m.get("usage").is_some_and(Value::is_object)
                && m.get("stopReason")
                    .and_then(Value::as_str)
                    .is_some_and(|s| {
                        ["stop", "length", "toolUse", "error", "aborted", "deferred"].contains(&s)
                    });
            if !ok {
                return Err(invalid(expected));
            }
        } else if role == Some("toolResult") {
            let ok = m.get("toolCallId").is_some_and(Value::is_string)
                && m.get("toolName").is_some_and(Value::is_string)
                && matches!(m.get("content"), Some(Value::Array(_)))
                && m.get("isError").is_some_and(Value::is_boolean);
            if !ok {
                return Err(invalid(expected));
            }
        }
    }
    if let Some(usage) = r.get("usage") {
        let usage_ok = usage.as_object().is_some_and(|usage| {
            usage.get("model").is_some_and(Value::is_string)
                && usage
                    .get("steps")
                    .and_then(as_safe_int)
                    .is_some_and(|steps| steps >= 1)
                && [
                    "inputTokens",
                    "outputTokens",
                    "cacheReadTokens",
                    "cacheWriteTokens",
                    "reasoningTokens",
                    "cacheWrite1hTokens",
                ]
                .iter()
                .all(|key| usage.get(*key).is_none_or(nonnegative))
                && usage.get("calls").is_none_or(|calls| {
                    calls
                        .as_array()
                        .is_some_and(|calls| calls.iter().all(Value::is_object))
                })
                && usage.get("lastStep").is_none_or(Value::is_object)
        });
        if !usage_ok {
            return Err(invalid(expected));
        }
    }
    Ok(())
}

/// TS: the `jsonSafe` precheck in `save`
/// (`plugin-task-records.ts:90-97`): finite numbers only, and in TS also
/// plain objects/arrays with no cycles or custom `toJSON`. A
/// `serde_json::Value` cannot hold cycles, functions or non-plain
/// objects, so the finite-number check is what remains reachable.
fn json_safe(value: &Value) -> bool {
    match value {
        Value::Number(n) => n.as_f64().is_some_and(|f| f.is_finite()),
        Value::Array(items) => items.iter().all(json_safe),
        Value::Object(map) => map.values().all(json_safe),
        _ => true,
    }
}

/// The `<plugin data>/tasks` directory store. TS:
/// `createPluginTaskRecordStore(directory)`
/// (`src/store/plugin-task-records.ts:51-117`), constructed with the
/// tasks directory itself (`src/server/plugins.ts:71`). Construction is
/// lazy: the directory is only created by `save`.
#[derive(Debug, Clone)]
pub struct PluginTaskStore {
    root: PathBuf,
}

impl PluginTaskStore {
    pub fn new(tasks_dir: &Path) -> Self {
        Self {
            root: tasks_dir.to_path_buf(),
        }
    }

    /// Convenience for the usual wiring: `<package data dir>/tasks`.
    pub fn for_package_data_dir(package_data_dir: &Path) -> Self {
        Self::new(&package_data_dir.join("tasks"))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn filename(&self, id: &str) -> Result<PathBuf, StoreError> {
        if !is_safe_task_id(id) {
            return Err(StoreError::InvalidPlugin(
                "Invalid plugin task id".to_string(),
            ));
        }
        Ok(self.root.join(format!("{id}.json")))
    }

    /// TS: `directoryExists` (`plugin-task-records.ts:55-60`).
    fn directory_exists(&self) -> Result<bool, StoreError> {
        match fs::symlink_metadata(&self.root) {
            Ok(stat) => {
                if !stat.is_dir() || stat.file_type().is_symlink() {
                    return Err(StoreError::InvalidPlugin(
                        "Unsafe plugin task store directory".to_string(),
                    ));
                }
                Ok(true)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(StoreError::io(&self.root, e)),
        }
    }

    /// TS `get` (`plugin-task-records.ts:61-73`): missing directory or
    /// file is `Ok(None)`; unsafe files, corrupt JSON and invalid
    /// records throw.
    pub fn get(&self, id: &str) -> Result<Option<PluginTaskRecord>, StoreError> {
        let file = self.filename(id)?;
        if !self.directory_exists()? {
            return Ok(None);
        }
        let raw = match fs::symlink_metadata(&file) {
            Ok(stat) => {
                if !stat.is_file() || stat.file_type().is_symlink() {
                    return Err(StoreError::InvalidPlugin(format!(
                        "Unsafe plugin task file: {id}"
                    )));
                }
                match fs::read(&file) {
                    Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                    Err(e) => return Err(StoreError::io(&file, e)),
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(StoreError::io(&file, e)),
        };
        let parsed = parse_ts_json(&raw)
            .map_err(|_| StoreError::Corrupt(format!("Corrupt plugin task JSON: {id}")))?;
        let record = PluginTaskRecord(parsed.as_object().cloned().unwrap_or_default());
        if parsed.as_object().is_none() {
            return Err(invalid(id));
        }
        record.validate(id)?;
        Ok(Some(record))
    }

    /// TS `list` (`plugin-task-records.ts:76-85`): `*.json` files in
    /// name order; any corrupt or unsafe file fails the whole listing.
    pub fn list(&self) -> Result<Vec<PluginTaskRecord>, StoreError> {
        if !self.directory_exists()? {
            return Ok(Vec::new());
        }
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(StoreError::io(&self.root, e)),
        };
        let mut names: Vec<String> = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| StoreError::io(&self.root, e))?;
            if let Some(name) = json_filename(&entry.file_name())? {
                names.push(name);
            }
        }
        names.sort();
        let mut records = Vec::with_capacity(names.len());
        for name in &names {
            let id = &name[..name.len() - ".json".len()];
            match self.get(id)? {
                Some(record) => records.push(record),
                None => {
                    return Err(StoreError::InvalidPlugin(format!(
                        "Plugin task disappeared during list: {name}"
                    )));
                }
            }
        }
        Ok(records)
    }

    /// TS `save` (`plugin-task-records.ts:86-115`): JSON-safety precheck
    /// and full validation before the disk is touched, then tab-indented
    /// bytes with no trailing newline written at mode 0600 via
    /// temp-write/fsync/rename, followed by a directory fsync off
    /// Windows. The shared atomic writer names its temp
    /// `<file>.tmp-<uuid>` where TS uses `.<id>.<uuid>.tmp`; the name is
    /// transient and invisible to listings either way.
    pub fn save(&self, record: &PluginTaskRecord) -> Result<(), StoreError> {
        let file = self.filename(record.id())?;
        if !json_safe(&record.as_value()) {
            return Err(StoreError::Corrupt(
                "Plugin task record must contain finite JSON data".to_string(),
            ));
        }
        let data = to_ts_json(&record.as_value());
        let reparsed = parse_ts_json(&data).map_err(|_| invalid(record.id()))?;
        validate_task_value(&reparsed, record.id())?;
        if !self.directory_exists()? {
            fs::create_dir_all(&self.root).map_err(|e| StoreError::io(&self.root, e))?;
            self.directory_exists()?;
        }
        write_text_atomic(&file, &data, Some(0o600), false)
            .map_err(|e| StoreError::io(&file, e))?;
        #[cfg(not(windows))]
        {
            let dir = fs::File::open(&self.root).map_err(|e| StoreError::io(&self.root, e))?;
            dir.sync_all().map_err(|e| StoreError::io(&self.root, e))?;
        }
        Ok(())
    }

    /// TS recovery read by task id (`plugin-task-records.ts:144-148`):
    /// when a request id is also supplied it must match the record's.
    pub fn read_by_task_id(
        &self,
        task_id: &str,
        request_id: Option<&str>,
    ) -> Result<Option<PluginTaskRecord>, StoreError> {
        let record = self.get(task_id)?;
        if let (Some(record), Some(request_id)) = (&record, request_id) {
            if record.request_id() != request_id {
                return Err(StoreError::InvalidPlugin(
                    "Plugin task/request identity mismatch".to_string(),
                ));
            }
        }
        Ok(record)
    }

    /// TS recovery read by request id (`plugin-task-records.ts:149-151`):
    /// scans the package; two records claiming one request id throw.
    pub fn read_by_request_id(
        &self,
        request_id: &str,
    ) -> Result<Option<PluginTaskRecord>, StoreError> {
        if request_id.is_empty() {
            return Err(StoreError::InvalidPlugin(
                "Invalid plugin task request id".to_string(),
            ));
        }
        let matching: Vec<PluginTaskRecord> = self
            .list()?
            .into_iter()
            .filter(|record| record.request_id() == request_id)
            .collect();
        if matching.len() > 1 {
            return Err(StoreError::InvalidPlugin(
                "Duplicate plugin task request identity".to_string(),
            ));
        }
        Ok(matching.into_iter().next())
    }

    /// One package's boot sweep. TS:
    /// `recoverPluginTaskRecords` body (`plugin-task-records.ts:173-180`)
    /// applied to this store: the whole package is read and validated
    /// first (corruption rewrites nothing), duplicate request ids throw,
    /// then every `queued`/`running` record is rewritten as
    /// `interrupted` with `completedAt = updatedAt = now_iso`. Returns
    /// the interrupted task ids in list order. Never creates the
    /// directory: a missing package sweeps to an empty vec.
    pub fn recovery_sweep(&self, now_iso: &str) -> Result<Vec<String>, StoreError> {
        let records = self.list()?;
        let mut seen: Vec<&str> = Vec::with_capacity(records.len());
        for record in &records {
            if seen.contains(&record.request_id()) {
                return Err(StoreError::InvalidPlugin(
                    "Duplicate plugin task request identity".to_string(),
                ));
            }
            seen.push(record.request_id());
        }
        let mut interrupted_ids = Vec::new();
        for record in records {
            if record.status() != "queued" && record.status() != "running" {
                continue;
            }
            let mut next = record.0.clone();
            // TS spread order: status (existing), completedAt, updatedAt
            // (existing), error — inserts keep position, new keys append.
            next.insert("status".into(), Value::String("interrupted".into()));
            next.insert("completedAt".into(), Value::String(now_iso.into()));
            next.insert("updatedAt".into(), Value::String(now_iso.into()));
            let mut error = Map::new();
            error.insert("code".into(), Value::String("interrupted".into()));
            error.insert(
                "message".into(),
                Value::String(INTERRUPTED_ERROR_MESSAGE.into()),
            );
            next.insert("error".into(), Value::Object(error));
            let next = PluginTaskRecord(next);
            self.save(&next)?;
            interrupted_ids.push(next.id().to_string());
        }
        Ok(interrupted_ids)
    }
}
