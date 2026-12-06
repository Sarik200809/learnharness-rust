//! `<data>/settings.json`. TS: `src/store/settings.ts`.
//!
//! This adapter applies the parts of the TS sanitizer
//! (`sanitizeUserSettings`) that concern the record as a whole: the version
//! stamp, section order, the dead `chat` section, and the rule that a broken
//! file-access policy stays blocked. Per-field validation of the other
//! sections is not applied here; the `lh_core::settings` accessors read
//! invalid values as absent.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use lh_core::settings::{Settings, CURRENT_SETTINGS_VERSION};
use serde_json::{json, Map, Value};

use crate::atomic::{create_parent, is_truly_absent, write_text_atomic};
use crate::error::StoreError;
use crate::json::{parse_ts_json, to_ts_json};

/// Known sections in the order the TS sanitizer emits them.
const SECTIONS: [&str; 9] = [
    "general",
    "dictation",
    "claudeCode",
    "agent",
    "appearance",
    "models",
    "customProvider",
    "graph",
    "compaction",
];

/// The user settings file.
#[derive(Debug, Clone)]
pub struct SettingsStore {
    file: PathBuf,
}

impl SettingsStore {
    /// The record is `<data_dir>/settings.json`.
    pub fn new(data_dir: &Path) -> Self {
        Self {
            file: data_dir.join("settings.json"),
        }
    }

    fn parse(&self) -> Result<Option<Value>, io::Error> {
        let bytes = fs::read(&self.file)?;
        Ok(parse_ts_json(&String::from_utf8_lossy(&bytes))
            .map_err(|e| tracing::warn!(error = %e, "settings.json is corrupt"))
            .ok())
    }

    /// The stored record, or [`Settings::default`] when there is none or it
    /// cannot be read (TS `readSettings` returns `null`). Unknown keys stay.
    pub fn load(&self) -> Result<Settings, StoreError> {
        let raw = match self.parse() {
            Ok(raw) => raw,
            Err(e) => {
                if e.kind() != io::ErrorKind::NotFound {
                    tracing::warn!(error = %e, "could not read settings.json");
                }
                None
            }
        };
        let Some(Value::Object(raw)) = raw else {
            return Ok(Settings::default());
        };
        let policy_ok = file_access_readable(&raw);
        let mut record = normalize(&raw);
        if !policy_ok {
            // Never let a malformed policy turn into unrestricted reads.
            block_file_access(&mut record);
        }
        Ok(Settings(record))
    }

    /// Persist the record. TS: `writeSettings`.
    pub fn save(&self, settings: &Settings) -> Result<(), StoreError> {
        let mut record = normalize(&settings.0);
        match record.get("agent").and_then(|a| a.get("fileAccess")) {
            Some(policy) => {
                let policy = parse_file_access(policy).unwrap_or_else(blocked_policy);
                set_file_access(&mut record, policy);
            }
            // A corrupt file is repaired into a blocked policy, unless this
            // write supplies a valid one.
            None if !self.stored_file_access_readable() => block_file_access(&mut record),
            None => {}
        }
        let text = to_ts_json(&Value::Object(record));
        create_parent(&self.file)
            .and_then(|()| write_text_atomic(&self.file, &text, None, true))
            .map_err(|e| StoreError::io(&self.file, e))
    }

    /// TS: `readFileAccessSettings().ok`.
    fn stored_file_access_readable(&self) -> bool {
        match self.parse() {
            Ok(Some(Value::Object(raw))) => file_access_readable(&raw),
            Ok(_) => false,
            Err(e) => e.kind() == io::ErrorKind::NotFound && is_truly_absent(&self.file),
        }
    }
}

/// Version first (a bad one becomes current), known sections in TS order,
/// then unknown keys as they were. The dead `chat` section is dropped.
fn normalize(raw: &Map<String, Value>) -> Map<String, Value> {
    let version = raw
        .get("version")
        .filter(|v| v.as_f64().is_some_and(|n| n >= 1.0 && n.fract() == 0.0))
        .cloned()
        .unwrap_or_else(|| Value::from(CURRENT_SETTINGS_VERSION));
    let mut out = Map::new();
    out.insert("version".into(), version);
    for key in SECTIONS {
        if let Some(value) = raw.get(key) {
            if value.is_object() || matches!(key, "dictation" | "claudeCode") {
                out.insert(key.into(), value.clone());
            }
        }
    }
    for (key, value) in raw {
        if key != "chat" && !out.contains_key(key) {
            out.insert(key.clone(), value.clone());
        }
    }
    out
}

/// TS: `isFileAccessFolder` (`src/core/file-access.ts`).
fn is_file_access_folder(folder: &str) -> bool {
    let b = folder.as_bytes();
    let drive =
        b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    !folder.contains('\0')
        && (folder == "~"
            || folder.starts_with("~/")
            || folder.starts_with('/')
            || folder.starts_with("\\\\")
            || drive)
}

/// TS: `parseFileAccessSettings` (`src/core/file-access.ts`). `None` when the
/// policy is malformed.
fn parse_file_access(raw: &Value) -> Option<Value> {
    let map = raw.as_object()?;
    if map.keys().any(|k| k != "restricted" && k != "folders") {
        return None;
    }
    let restricted = match map.get("restricted") {
        None => false,
        Some(v) => v.as_bool()?,
    };
    let mut folders: Vec<&str> = Vec::new();
    if let Some(list) = map.get("folders") {
        for entry in list.as_array()? {
            let folder = entry.as_str()?.trim();
            if !is_file_access_folder(folder) {
                return None;
            }
            if !folders.contains(&folder) {
                folders.push(folder);
            }
        }
    }
    Some(json!({"restricted": restricted, "folders": folders}))
}

/// The strict view of a stored record. TS: `fileAccessFromRecord`.
fn file_access_readable(record: &Map<String, Value>) -> bool {
    let Some(agent) = record.get("agent") else {
        return true;
    };
    let Some(agent) = agent.as_object() else {
        return false;
    };
    let Some(policy) = agent.get("fileAccess") else {
        return true;
    };
    parse_file_access(policy).is_some_and(|parsed| {
        parsed["folders"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .all(|folder| {
                folder == "~" || folder.starts_with("~/") || Path::new(folder).is_absolute()
            })
    })
}

fn blocked_policy() -> Value {
    json!({"restricted": true, "folders": []})
}

fn block_file_access(record: &mut Map<String, Value>) {
    set_file_access(record, blocked_policy());
}

fn set_file_access(record: &mut Map<String, Value>, policy: Value) {
    let agent = record
        .entry("agent")
        .or_insert_with(|| Value::Object(Map::new()));
    if !agent.is_object() {
        *agent = Value::Object(Map::new());
    }
    if let Some(agent) = agent.as_object_mut() {
        agent.insert("fileAccess".into(), policy);
    }
}
