//! One JSON file per chat in `<data>/chats/`. TS: `src/store/chats.ts`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use base64::Engine as _;
use lh_core::chat::{
    ChatRecord, ExtractionRunUsage, ImageSnapshot, SideChatThread, TurnUsage,
    CURRENT_CHAT_VERSION,
};
use serde_json::Value;
use sha2::Digest as _;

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

    /// Append one entry to the record's `extractions` usage log,
    /// idempotent per `startedAt`. TS: `appendExtractionUsage`
    /// (`src/store/chats.ts:172-179`).
    ///
    /// Returns `true` when the entry was appended and saved, `false`
    /// when the log already holds this `startedAt` — then nothing is
    /// written. (TS still rewrites the record on a duplicate, to the
    /// same bytes; the `appendTurnUsage` precedent above follows the
    /// no-write shape.) A record with no `extractions` field (legacy)
    /// starts a fresh log. `updatedAt` is not bumped, as in TS. The
    /// read-modify-write runs under the process-wide write lock.
    ///
    /// Errors: [`StoreError::NotFound`] when the chat is missing (TS
    /// throws `Chat not found: <id>`), [`StoreError::InvalidChatId`]
    /// for a malformed id, [`StoreError::Io`] when the write fails.
    pub fn append_extraction_usage(
        &self,
        id: &str,
        entry: &ExtractionRunUsage,
    ) -> Result<bool, StoreError> {
        let _guard = WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        self.file(id)?;
        let mut record = self
            .read(id)
            .ok_or_else(|| StoreError::NotFound(id.to_string()))?;
        let duplicate = record
            .0
            .get("extractions")
            .and_then(Value::as_array)
            .is_some_and(|runs| {
                // JS `===` on numbers: an integral float spelling (100.0)
                // in a hand-edited record still matches the integer key.
                runs.iter().any(|r| {
                    let started_at = r.get("startedAt");
                    started_at.and_then(Value::as_i64) == Some(entry.started_at)
                        || started_at
                            .and_then(Value::as_f64)
                            .is_some_and(|f| f == entry.started_at as f64)
                })
            });
        if duplicate {
            return Ok(false);
        }
        let value =
            serde_json::to_value(entry).map_err(|e| StoreError::Serialize(e.to_string()))?;
        let runs = record
            .0
            .entry("extractions")
            .or_insert_with(|| Value::Array(vec![]));
        if !runs.is_array() {
            // Corrupt log value: TS would throw spreading it; start fresh.
            tracing::warn!(
                chat_id = id,
                "chat record has a non-array extractions log; replacing it"
            );
            *runs = Value::Array(vec![]);
        }
        if let Some(runs) = runs.as_array_mut() {
            runs.push(value);
        }
        self.save(&record)?;
        Ok(true)
    }

    /// Read-modify-write the record's side-question threads in one
    /// synchronous pass, so a concurrent turn's save (which re-reads
    /// the record) never loses a thread and a thread write never
    /// loses messages. TS: `updateSideChats` (`src/store/chats.ts:236-244`).
    ///
    /// Returns the updated threads (`Some`), or `None` when the chat
    /// is gone (a side answer finishing after session deletion) — then
    /// nothing is written. An empty result removes the `sideChats`
    /// key. `updatedAt` is not bumped, as in TS (`save()` only stamps
    /// the version). The read-modify-write runs under the process-wide
    /// write lock, mirroring [`Self::append_turn_usage`].
    ///
    /// Errors: [`StoreError::InvalidChatId`] for a malformed id,
    /// [`StoreError::Corrupt`] when a present `sideChats` value is not
    /// a JSON array of cleanly-deserializing threads (refused without
    /// writing, so unparseable threads are never silently dropped),
    /// [`StoreError::Serialize`]/[`StoreError::Io`] when the write fails.
    pub fn update_side_chats(
        &self,
        id: &str,
        update: impl FnOnce(Vec<SideChatThread>) -> Vec<SideChatThread>,
    ) -> Result<Option<Vec<SideChatThread>>, StoreError> {
        let _guard = WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        self.file(id)?;
        let Some(mut record) = self.read(id) else {
            return Ok(None);
        };
        if let Some(raw) = record.0.get("sideChats") {
            let valid = raw.as_array().is_some_and(|entries| {
                entries
                    .iter()
                    .all(|entry| serde_json::from_value::<SideChatThread>(entry.clone()).is_ok())
            });
            if !valid {
                return Err(StoreError::Corrupt(format!(
                    "Corrupt sideChats in chat record: {id}"
                )));
            }
        }
        let next = update(record.side_chats());
        record.set_side_chats(next.clone());
        self.save(&record)?;
        Ok(Some(next))
    }

    /// Store one learner-image snapshot by content identity.
    /// TS: `saveImageSnapshot` (`src/store/chats.ts:143-154`).
    ///
    /// The id must be lowercase hex SHA-256 of the base64-decoded data,
    /// verified before the record is even loaded. A repeat save is a
    /// no-op (`Ok(false)`, nothing written); a new snapshot merges into
    /// the `imageSnapshots` map with TS key order and persists through
    /// the atomic [`Self::save`] — which stamps the version but never
    /// bumps `updatedAt`, exactly as TS `writeChat` leaves it alone.
    /// The read-modify-write runs under the process-wide write lock.
    pub fn save_image_snapshot(
        &self,
        chat_id: &str,
        snapshot_id: &str,
        snapshot: &ImageSnapshot,
    ) -> Result<bool, StoreError> {
        // parity: chats.ts:144-146 — identity verified first.
        let valid_id = snapshot_id.len() == 64
            && snapshot_id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase());
        // Node's base64 decoder ignores whitespace; mirror that much.
        let compact: Vec<u8> = snapshot
            .data
            .bytes()
            .filter(|b| !b.is_ascii_whitespace())
            .collect();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(compact)
            .ok();
        let identity_ok = valid_id
            && decoded.as_ref().is_some_and(|bytes| {
                let digest = sha2::Sha256::digest(bytes);
                let mut hex = String::with_capacity(64);
                for byte in digest {
                    hex.push_str(&format!("{byte:02x}"));
                }
                hex == snapshot_id
            });
        if !identity_ok {
            return Err(StoreError::InvalidSnapshot);
        }
        let _guard = WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        self.file(chat_id)?;
        let mut record = self
            .read(chat_id)
            .ok_or_else(|| StoreError::NotFound(chat_id.to_string()))?;
        if record
            .0
            .get("imageSnapshots")
            .and_then(Value::as_object)
            .is_some_and(|map| map.contains_key(snapshot_id))
        {
            return Ok(false);
        }
        let mut merged = record
            .0
            .get("imageSnapshots")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        // parity: chats.ts:150-152 — snapshot key order mimeType,data,width,height.
        let mut entry = serde_json::Map::new();
        entry.insert("mimeType".into(), Value::String(snapshot.mime_type.clone()));
        entry.insert("data".into(), Value::String(snapshot.data.clone()));
        entry.insert("width".into(), Value::from(snapshot.width));
        entry.insert("height".into(), Value::from(snapshot.height));
        merged.insert(snapshot_id.to_string(), Value::Object(entry));
        record
            .0
            .insert("imageSnapshots".into(), Value::Object(merged));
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
