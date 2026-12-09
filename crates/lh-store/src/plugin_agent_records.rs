//! One JSON file per plugin agent conversation:
//! `<plugin data>/agents/<id>.json`. TS:
//! `src/store/plugin-agent-records.ts` (validator :10-23, store
//! :31-78); record type `src/core/plugin-agents.ts:42-54`; the
//! running-at-load interruption lives in the service
//! (`src/agent/plugin-agents.ts:118`) — this store provides the
//! persistence ops plus the [`PluginAgentStore::interrupt_running`]
//! helper the service wires up. Spec 01 §2.11, spec 05 §2.4.
//!
//! Byte laws: tab-indented JSON **plus a trailing newline**
//! (`plugin-agent-records.ts:61`), temp file mode 0600 with fsync before
//! rename and no directory fsync (:63-75). Reading validates and throws
//! on any malformed record — never a silent skip.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::atomic::write_text_atomic;
use crate::error::StoreError;
use crate::json::{parse_ts_json, to_ts_json};

/// TS: the error the agents service stamps when a `running` record is
/// found at load (`src/agent/plugin-agents.ts:118`).
pub const INTERRUPTED_ON_RESTART_MESSAGE: &str =
    "Run interrupted by restart; tools were not replayed";

// TS: `safeId` (`plugin-agent-records.ts:7-9`) — the same shape as the
// task store's, with its own refusal wording.
fn check_identifier(id: &str) -> Result<(), StoreError> {
    let ok = (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if !ok {
        return Err(StoreError::InvalidPlugin(
            "Invalid plugin agent identifier".to_string(),
        ));
    }
    Ok(())
}

fn invalid_record(id: &str) -> StoreError {
    StoreError::Corrupt(format!("Invalid plugin agent record: {id}"))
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
            "Plugin agent record filename is not valid UTF-8: {}",
            name.to_string_lossy()
        ))
    })
}

/// TS: `validate` (`src/store/plugin-agent-records.ts:10-23`). Deliberately
/// loose compared with the task validator: timestamps are only checked
/// to be strings, messages only to carry a known role, and unknown
/// fields (including `error`) are left alone.
fn validate_agent_value(value: &Value, expected: &str) -> Result<(), StoreError> {
    // Parity: learnharness/src/store/plugin-agent-records.ts:10-23.
    let Some(r) = value.as_object() else {
        return Err(invalid_record(expected));
    };
    let version_ok = r.get("version").and_then(Value::as_f64) == Some(1.0);
    let role_ok = |m: &Value| {
        m.as_object()
            .and_then(|m| m.get("role"))
            .and_then(Value::as_str)
            .is_some_and(|role| ["user", "assistant", "toolResult", "system"].contains(&role))
    };
    let pending_ok = |p: &Value| {
        p.as_object().is_some_and(|p| {
            p.get("toolCallId").is_some_and(Value::is_string)
                && p.get("toolName").is_some_and(Value::is_string)
        })
    };
    let ok = version_ok
        && r.get("id").and_then(Value::as_str) == Some(expected)
        && r.get("definitionId").is_some_and(Value::is_string)
        && r.get("messages").is_some_and(Value::is_array)
        && r.get("pending").is_some_and(Value::is_array)
        && r.get("acceptedInputs").is_some_and(Value::is_array)
        && r.get("createdAt").is_some_and(Value::is_string)
        && r.get("updatedAt").is_some_and(Value::is_string)
        && r.get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| ["idle", "running", "waiting", "error", "interrupted"].contains(&s))
        && r.get("acceptedInputs")
            .and_then(Value::as_array)
            .is_some_and(|inputs| inputs.iter().all(Value::is_string))
        && r.get("pending")
            .and_then(Value::as_array)
            .is_some_and(|pending| pending.iter().all(pending_ok))
        && r.get("messages")
            .and_then(Value::as_array)
            .is_some_and(|messages| messages.iter().all(role_ok));
    if !ok {
        return Err(invalid_record(expected));
    }
    // TS runs safeId(definitionId) after the combined check, so a bad
    // definition id gets the identifier refusal, not the record one.
    check_identifier(
        r.get("definitionId")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )?;
    Ok(())
}

/// A plugin agent record kept as its ordered JSON object; unknown
/// fields and key order survive round trips. TS: `PluginAgentRecord`
/// (`src/core/plugin-agents.ts:42-54`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PluginAgentRecord(pub Map<String, Value>);

impl PluginAgentRecord {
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

    pub fn status(&self) -> &str {
        self.str_field("status")
    }

    pub fn created_at(&self) -> &str {
        self.str_field("createdAt")
    }

    pub fn updated_at(&self) -> &str {
        self.str_field("updatedAt")
    }

    pub fn error(&self) -> Option<&str> {
        self.0.get("error").and_then(Value::as_str)
    }

    /// TS: `validate` (`plugin-agent-records.ts:10-23`).
    pub fn validate(&self, expected_id: &str) -> Result<(), StoreError> {
        validate_agent_value(&self.as_value(), expected_id)
    }
}

/// The `<plugin data>/agents` directory store. TS:
/// `createPluginAgentRecordStore(directory)`
/// (`src/store/plugin-agent-records.ts:31-78`), constructed with the
/// agents directory itself (`src/server/plugins.ts:62`) and creating it
/// recursively at construction (:34) — unlike the task store.
#[derive(Debug, Clone)]
pub struct PluginAgentStore {
    root: PathBuf,
}

impl PluginAgentStore {
    pub fn new(agents_dir: &Path) -> Result<Self, StoreError> {
        let store = Self {
            root: agents_dir.to_path_buf(),
        };
        if store.directory_exists()? {
            return Ok(store);
        }
        fs::create_dir_all(agents_dir).map_err(|e| StoreError::io(agents_dir, e))?;
        // Re-check after creating: the final component must be a real
        // directory, not a symlink a racing writer planted.
        store.directory_exists()?;
        Ok(store)
    }

    /// Mirror of the task store's `directory_exists`
    /// (`plugin-task-records.ts:55-60`): a symlinked or non-directory
    /// agents root is unsafe and refused before any read or write.
    fn directory_exists(&self) -> Result<bool, StoreError> {
        match fs::symlink_metadata(&self.root) {
            Ok(stat) => {
                if !stat.is_dir() || stat.file_type().is_symlink() {
                    return Err(StoreError::InvalidPlugin(
                        "Unsafe plugin agent store directory".to_string(),
                    ));
                }
                Ok(true)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(StoreError::io(&self.root, e)),
        }
    }

    /// Refuse a record path that is present but is a symlink or not a
    /// regular file (the task store's `get`/`save` checks).
    fn check_record_file(&self, id: &str, file: &Path) -> Result<bool, StoreError> {
        match fs::symlink_metadata(file) {
            Ok(stat) => {
                if !stat.is_file() || stat.file_type().is_symlink() {
                    return Err(StoreError::InvalidPlugin(format!(
                        "Unsafe plugin agent file: {id}"
                    )));
                }
                Ok(true)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(StoreError::io(file, e)),
        }
    }

    /// Convenience for the usual wiring: `<package data dir>/agents`.
    pub fn for_package_data_dir(package_data_dir: &Path) -> Result<Self, StoreError> {
        Self::new(&package_data_dir.join("agents"))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn filename(&self, id: &str) -> Result<PathBuf, StoreError> {
        check_identifier(id)?;
        Ok(self.root.join(format!("{id}.json")))
    }

    /// TS `get` (`plugin-agent-records.ts:36-46`): missing file is
    /// `Ok(None)`; parse/validation failures are wrapped as
    /// `Unable to read plugin agent record <id>`.
    pub fn get(&self, id: &str) -> Result<Option<PluginAgentRecord>, StoreError> {
        let file = self.filename(id)?;
        if !self.directory_exists()? {
            return Ok(None);
        }
        if !self.check_record_file(id, &file)? {
            return Ok(None);
        }
        let text = match fs::read(&file) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(StoreError::io(&file, e)),
        };
        let parsed = parse_ts_json(&text)
            .map_err(|_| StoreError::Corrupt(format!("Unable to read plugin agent record {id}")))?;
        validate_agent_value(&parsed, id)
            .map_err(|_| StoreError::Corrupt(format!("Unable to read plugin agent record {id}")))?;
        Ok(parsed.as_object().cloned().map(PluginAgentRecord))
    }

    /// TS `list` (`plugin-agent-records.ts:49-56`): `*.json` files in
    /// name order; a vanished record fails the listing.
    pub fn list(&self) -> Result<Vec<PluginAgentRecord>, StoreError> {
        if !self.directory_exists()? {
            return Ok(Vec::new());
        }
        let entries = fs::read_dir(&self.root).map_err(|e| StoreError::io(&self.root, e))?;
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
                        "Plugin agent record disappeared while loading: {id}"
                    )));
                }
            }
        }
        Ok(records)
    }

    /// TS `save` (`plugin-agent-records.ts:57-76`): serialize (tab
    /// indent plus trailing newline) and validate before touching disk,
    /// then temp-write at mode 0600, fsync, rename. No directory fsync.
    /// The shared atomic writer names its temp `<file>.tmp-<uuid>` where
    /// TS uses `.<id>.<uuid>.tmp`; the name is transient either way.
    pub fn save(&self, record: &PluginAgentRecord) -> Result<(), StoreError> {
        let file = self.filename(record.id())?;
        let mut body = to_ts_json(&record.as_value());
        body.push('\n');
        let reparsed = parse_ts_json(&body).map_err(|_| invalid_record(record.id()))?;
        validate_agent_value(&reparsed, record.id())?;
        if !self.directory_exists()? {
            fs::create_dir_all(&self.root).map_err(|e| StoreError::io(&self.root, e))?;
            self.directory_exists()?;
        }
        self.check_record_file(record.id(), &file)?;
        write_text_atomic(&file, &body, Some(0o600), false)
            .map_err(|e| StoreError::io(&file, e))?;
        Ok(())
    }

    /// The load-time interruption the agents service performs
    /// (`src/agent/plugin-agents.ts:118`): every `running` record is
    /// rewritten as `interrupted` with the restart error text and
    /// `updatedAt = now_iso` (the service's `commit` stamps it,
    /// :98). Returns the interrupted ids in list order.
    pub fn interrupt_running(&self, now_iso: &str) -> Result<Vec<String>, StoreError> {
        let mut ids = Vec::new();
        for record in self.list()? {
            if record.status() != "running" {
                continue;
            }
            let mut next = record.0.clone();
            next.insert("status".into(), Value::String("interrupted".into()));
            next.insert(
                "error".into(),
                Value::String(INTERRUPTED_ON_RESTART_MESSAGE.into()),
            );
            next.insert("updatedAt".into(), Value::String(now_iso.into()));
            let next = PluginAgentRecord(next);
            self.save(&next)?;
            ids.push(next.id().to_string());
        }
        Ok(ids)
    }
}
