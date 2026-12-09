//! One JSON file per chat in `<data>/chats/`. TS: `src/store/chats.ts`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use lh_core::chat::{ChatRecord, TurnUsage, CURRENT_CHAT_VERSION};
use serde_json::Value;

use crate::atomic::{create_parent, remove_leftover_temps, write_text_atomic};
use crate::error::StoreError;
use crate::json::{parse_ts_json, to_ts_json};

/// TS runs every chat read-modify-write synchronously on one thread; this
/// does the same job for Rust threads (spec 01 §3.3.6). Static, like the
/// auth store's write lock, so separate `ChatStore` instances for the same
/// data dir still exclude each other. Cross-process races stay last-rename-
/// wins, exactly as in TS.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// The chat record files.
#[derive(Debug, Clone)]
pub struct ChatStore {
    dir: PathBuf,
}

impl ChatStore {
    /// Chats live in `<data_dir>/chats/<id>.json`.
    pub fn new(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join("chats"),
        }
    }

    /// The id guard: `^[A-Za-z0-9_-]+$`. TS: `chatFile`.
    fn file(&self, id: &str) -> Result<PathBuf, StoreError> {
        let valid = !id.is_empty()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !valid {
            return Err(StoreError::InvalidChatId(id.to_string()));
        }
        Ok(self.dir.join(format!("{id}.json")))
    }

    fn read(&self, id: &str) -> Option<ChatRecord> {
        let file = self.file(id).ok()?;
        let bytes = match fs::read(&file) {
            Ok(bytes) => bytes,
            Err(e) => {
                if e.kind() != io::ErrorKind::NotFound {
                    tracing::warn!(chat_id = id, error = %e, "could not read chat record");
                }
                return None;
            }
        };
        let record = match parse_ts_json(&String::from_utf8_lossy(&bytes)) {
            Ok(Value::Object(map)) => ChatRecord(map),
            Ok(_) => {
                tracing::warn!(
                    chat_id = id,
                    "chat record is not a JSON object; skipping it"
                );
                return None;
            }
            Err(e) => {
                tracing::warn!(chat_id = id, error = %e, "chat record is corrupt; skipping it");
                return None;
            }
        };
        // A record stamped newer than this build reads as absent, so no
        // read-modify-write rewrites what it does not understand.
        if let Some(version) = record.0.get("version").and_then(Value::as_f64) {
            if version > CURRENT_CHAT_VERSION as f64 {
                tracing::error!(
                    chat_id = id,
                    "record stamped with schema version {version} > {CURRENT_CHAT_VERSION}; this app build is older, refusing to read it"
                );
                return None;
            }
        }
        Some(record)
    }

    /// Every readable record, newest `updatedAt` first. Corrupt, too-new and
    /// message-less records are skipped (and logged); an unreadable folder
    /// lists as empty. TS: `listChats`.
    pub fn list(&self) -> Result<Vec<ChatRecord>, StoreError> {
        let names = fs::create_dir_all(&self.dir).and_then(|()| {
            fs::read_dir(&self.dir)?
                .map(|entry| entry.map(|e| e.file_name()))
                .collect::<io::Result<Vec<_>>>()
        });
        let mut names = match names {
            Ok(names) => names,
            Err(e) => {
                tracing::warn!(path = %self.dir.display(), error = %e, "could not list chats");
                return Ok(Vec::new());
            }
        };
        // Node lists a folder in name order; the sort below is stable.
        names.sort();
        let mut records: Vec<ChatRecord> = names
            .iter()
            .filter_map(|name| name.to_str()?.strip_suffix(".json"))
            .filter_map(|id| self.read(id))
            .filter(|record| {
                let ok = record.0.get("messages").is_some_and(Value::is_array);
                if !ok {
                    tracing::warn!(
                        chat_id = record.id(),
                        "chat record has no message list; skipping it"
                    );
                }
                ok
            })
            .collect();
        records.sort_by(|a, b| b.updated_at().cmp(a.updated_at()));
        Ok(records)
    }

    /// `None` when the record is missing, unreadable, corrupt, or stamped newer
    /// than [`CURRENT_CHAT_VERSION`]. TS: `getChat`.
    pub fn load(&self, id: &str) -> Result<Option<ChatRecord>, StoreError> {
        Ok(self.read(id))
    }

    /// Persist the whole record with the current version stamp: an existing
    /// `version` keeps its place, a missing one is appended. TS: `writeChat`.
    pub fn save(&self, record: &ChatRecord) -> Result<(), StoreError> {
        let file = self.file(record.id())?;
        let mut stamped = record.0.clone();
        stamped.insert("version".into(), Value::from(CURRENT_CHAT_VERSION));
        let text = to_ts_json(&Value::Object(stamped));
        create_parent(&file)
            .and_then(|()| write_text_atomic(&file, &text, None, true))
            .map_err(|e| StoreError::io(&file, e))
    }

    /// Append one entry to the record's `turns` usage log, idempotent per
    /// entry id. TS: `appendTurnUsage` (`src/store/chats.ts:160-167`).
    ///
    /// Returns `true` when the entry was appended and saved, `false` when
    /// the log already holds this id — then nothing is written. (TS still
    /// rewrites the record on a duplicate, to the same bytes.) A record with
    /// no `turns` field (legacy) starts a fresh log. `updatedAt` is not
    /// bumped, as in TS. The read-modify-write runs under a process-wide
    /// lock so concurrent threads cannot lose each other's entries.
    ///
    /// Errors: [`StoreError::NotFound`] when the chat is missing (TS throws
    /// `Chat not found: <id>`), [`StoreError::InvalidChatId`] for a malformed
    /// id, [`StoreError::Io`] when the write fails.
    pub fn append_turn_usage(&self, id: &str, entry: TurnUsage) -> Result<bool, StoreError> {
        let _guard = WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        self.file(id)?;
        let mut record = self
            .read(id)
            .ok_or_else(|| StoreError::NotFound(id.to_string()))?;
        let duplicate = record
            .0
            .get("turns")
            .and_then(Value::as_array)
            .is_some_and(|turns| {
                turns
                    .iter()
                    .any(|t| t.get("id").and_then(Value::as_str) == Some(entry.id.as_str()))
            });
        if duplicate {
            return Ok(false);
        }
        let value =
            serde_json::to_value(&entry).map_err(|e| StoreError::Serialize(e.to_string()))?;
        let turns = record
            .0
            .entry("turns")
            .or_insert_with(|| Value::Array(vec![]));
        if !turns.is_array() {
            // Corrupt log value: TS would throw spreading it; start fresh.
            tracing::warn!(
                chat_id = id,
                "chat record has a non-array turns log; replacing it"
            );
            *turns = Value::Array(vec![]);
        }
        if let Some(turns) = turns.as_array_mut() {
            turns.push(value);
        }
        self.save(&record)?;
        Ok(true)
    }

    /// Remove the record and any temp files beside it. [`StoreError::NotFound`]
    /// for an unknown or invalid id (TS `deleteChat` returns `false`, a 404).
    pub fn delete(&self, id: &str) -> Result<(), StoreError> {
        let file = self
            .file(id)
            .map_err(|_| StoreError::NotFound(id.to_string()))?;
        fs::remove_file(&file).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => StoreError::NotFound(id.to_string()),
            _ => StoreError::io(&file, e),
        })?;
        remove_leftover_temps(&file);
        Ok(())
    }
}
