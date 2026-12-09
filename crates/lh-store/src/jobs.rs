//! One JSON file per background job in `<data>/jobs/`. TS:
//! `src/store/jobs.ts` (implements the `JobStore` port in
//! `src/core/ports.ts:173-203`). Writes are tab-indented JSON via the
//! shared atomic writer; plugin-linked jobs are strict (0600, no
//! in-place fallback, directory fsync off Windows) as in TS.
//!
//! The `jobs-changed` announcement is the server layer's job (the
//! Rust chats store is likewise event-free); this store only persists.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use lh_core::ids;
use lh_core::jobs::{CreateJobInit, JobRecord};
use serde_json::{Map, Value};

use crate::atomic::{create_parent, remove_leftover_temps, write_text_atomic};
use crate::error::StoreError;
use crate::json::{parse_ts_json, to_ts_json};

/// TS runs every job read-modify-write synchronously on one thread;
/// this does the same job for Rust threads (spec 01 §3.3.6). Static,
/// like the chat store's lock, so separate `JobStore` instances for
/// the same data dir still exclude each other.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Identity fields a patch may never change. TS: the `JobPatch` type
/// (`src/core/ports.ts:186`) excludes them statically; the Rust store
/// filters them at runtime so a hand-built patch cannot rewrite a
/// record's identity (a TS runtime spread would have applied them —
/// the typed contract is the law here).
const IDENTITY_FIELDS: [&str; 5] = ["id", "kind", "chatId", "toolCallId", "createdAt"];

/// The job record files.
#[derive(Debug, Clone)]
pub struct JobStore {
    dir: PathBuf,
}

impl JobStore {
    /// Jobs live in `<data_dir>/jobs/<id>.json`.
    pub fn new(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join("jobs"),
        }
    }

    /// The id guard: `^[A-Za-z0-9_-]+$`. TS: `jobFile`.
    fn file(&self, id: &str) -> Result<PathBuf, StoreError> {
        let valid = !id.is_empty()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !valid {
            return Err(StoreError::InvalidJobId(id.to_string()));
        }
        Ok(self.dir.join(format!("{id}.json")))
    }

    fn read(&self, id: &str) -> Option<JobRecord> {
        let file = match self.file(id) {
            Ok(file) => file,
            Err(_) => {
                tracing::warn!(job_id = id, "invalid job id; no record");
                return None;
            }
        };
        let bytes = match fs::read(&file) {
            Ok(bytes) => bytes,
            Err(e) => {
                if e.kind() != io::ErrorKind::NotFound {
                    tracing::warn!(job_id = id, error = %e, "could not read job record");
                }
                return None;
            }
        };
        match parse_ts_json(&String::from_utf8_lossy(&bytes)) {
            Ok(Value::Object(map)) => Some(JobRecord(map)),
            Ok(_) => {
                tracing::warn!(job_id = id, "job record is not a JSON object; skipping it");
                None
            }
            Err(e) => {
                tracing::warn!(job_id = id, error = %e, "job record is corrupt; skipping it");
                None
            }
        }
    }

    /// TS `writeJob`: strict (0600, no in-place fallback, directory
    /// fsync on unix) for plugin-kind or plugin-linked records, the
    /// shared atomic writer otherwise.
    fn write_job(&self, record: &JobRecord) -> Result<(), StoreError> {
        let file = self.file(record.id())?;
        let strict = record.kind() == "plugin" || record.plugin_present();
        let text = to_ts_json(&Value::Object(record.0.clone()));
        create_parent(&file)
            .and_then(|()| write_text_atomic(&file, &text, strict.then_some(0o600), !strict))
            .map_err(|e| StoreError::io(&file, e))?;
        #[cfg(unix)]
        if strict {
            let directory = fs::File::open(&self.dir).map_err(|e| StoreError::io(&self.dir, e))?;
            directory
                .sync_all()
                .map_err(|e| StoreError::io(&self.dir, e))?;
        }
        Ok(())
    }

    /// Create a running job. TS: `createJob` — exact key order
    /// (id, kind, chatId, toolCallId, input?, status, activity,
    /// createdAt, updatedAt, plugin?); the job id is
    /// `job_<base36 ms>_<8hex>` (TS: Date.now base36 + randomUUID
    /// slice). The strict-write failures propagate and no record is
    /// acknowledged, as in TS.
    pub fn create_job(&self, init: CreateJobInit) -> Result<JobRecord, StoreError> {
        let now = ids::now_iso();
        let mut map = Map::new();
        map.insert("id".into(), Value::String(ids::new_id("job")));
        map.insert("kind".into(), Value::String(init.kind));
        map.insert("chatId".into(), Value::String(init.chat_id));
        map.insert("toolCallId".into(), Value::String(init.tool_call_id));
        if let Some(input) = init.input {
            map.insert("input".into(), input);
        }
        map.insert("status".into(), Value::String("running".into()));
        map.insert(
            "activity".into(),
            Value::String(init.activity.unwrap_or_else(|| "starting".to_string())),
        );
        map.insert("createdAt".into(), Value::String(now.clone()));
        map.insert("updatedAt".into(), Value::String(now));
        if let Some(plugin) = &init.plugin {
            let value =
                serde_json::to_value(plugin).map_err(|e| StoreError::Serialize(e.to_string()))?;
            map.insert("plugin".into(), value);
        }
        let record = JobRecord(map);
        fs::create_dir_all(&self.dir).map_err(|e| StoreError::io(&self.dir, e))?;
        self.write_job(&record)?;
        Ok(record)
    }

    /// The job record, or `None` when missing, unreadable, corrupt,
    /// non-object, or the id is invalid. TS: `getJob` (never throws).
    pub fn get_job(&self, id: &str) -> Option<JobRecord> {
        self.read(id)
    }

    /// Merge a patch into the record (existing keys keep their
    /// position, new keys append in patch order). Identity fields in
    /// the patch are ignored. An explicit `patch.updatedAt` is
    /// honored (null also bumps, TS `??`); otherwise `updatedAt` is
    /// set to now — keeping its position, or appending when the
    /// record lacked one. `None` when the job does not exist (nothing
    /// is written). TS: `updateJob`.
    pub fn update_job(
        &self,
        id: &str,
        patch: &Map<String, Value>,
    ) -> Result<Option<JobRecord>, StoreError> {
        let _guard = WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(record) = self.read(id) else {
            return Ok(None);
        };
        let mut next = record.0.clone();
        for (key, value) in patch {
            if IDENTITY_FIELDS.contains(&key.as_str()) {
                continue;
            }
            next.insert(key.clone(), value.clone());
        }
        let updated_at = patch
            .get("updatedAt")
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or_else(|| Value::String(ids::now_iso()));
        next.insert("updatedAt".into(), updated_at);
        let next = JobRecord(next);
        self.write_job(&next)?;
        Ok(Some(next))
    }

    /// All jobs for a chat, newest activity first (`updatedAt`
    /// descending string compare, over a filename-order pre-sort so
    /// ties are stable). Corrupt and foreign files are skipped; an
    /// unreadable folder lists as empty. TS: `listJobs`.
    pub fn list_jobs(&self, chat_id: &str) -> Vec<JobRecord> {
        let names = fs::create_dir_all(&self.dir).and_then(|()| {
            fs::read_dir(&self.dir)?
                .map(|entry| entry.map(|e| e.file_name()))
                .collect::<io::Result<Vec<_>>>()
        });
        let mut names = match names {
            Ok(names) => names,
            Err(e) => {
                tracing::warn!(path = %self.dir.display(), error = %e, "could not list jobs");
                return Vec::new();
            }
        };
        names.sort();
        let mut jobs: Vec<JobRecord> = names
            .iter()
            .filter_map(|name| name.to_str()?.strip_suffix(".json"))
            .filter_map(|id| self.read(id))
            .filter(|record| record.chat_id() == chat_id)
            .collect();
        jobs.sort_by(|a, b| b.updated_at().cmp(a.updated_at()));
        jobs
    }

    /// The job fulfilling a given tool part, if any (spawn-hook
    /// dedup: the newest record for the tool call wins, as the first
    /// match in `listJobs` order). TS: `findJobByToolCallId`.
    pub fn find_job_by_tool_call_id(&self, chat_id: &str, tool_call_id: &str) -> Option<JobRecord> {
        self.list_jobs(chat_id)
            .into_iter()
            .find(|j| j.tool_call_id() == tool_call_id)
    }

    /// Delete every job record file for a chat, plus any temp files
    /// beside them. Returns how many files were removed (best
    /// effort: per-file failures are skipped and uncounted). TS:
    /// `deleteJobsForChat`.
    pub fn delete_jobs_for_chat(&self, chat_id: &str) -> usize {
        let _guard = WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let mut removed = 0;
        for job in self.list_jobs(chat_id) {
            let Ok(file) = self.file(job.id()) else {
                continue;
            };
            match fs::remove_file(&file) {
                Ok(()) => {
                    remove_leftover_temps(&file);
                    removed += 1;
                }
                Err(e) => {
                    if e.kind() != io::ErrorKind::NotFound {
                        tracing::warn!(job_id = job.id(), error = %e, "could not delete job record");
                    }
                }
            }
        }
        removed
    }
}
