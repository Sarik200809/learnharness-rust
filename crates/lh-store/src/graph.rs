//! The graph store: JSONL ledgers + side files under `<data>/graph/`.
//! TS: `src/store/graph.ts` and `src/store/graph-format.ts` — spec 04
//! §2.13.
//!
//! Representation choice for `sources.json`: the map is kept as raw
//! `serde_json` values (guard-filtered exactly like TS `readSourceMap`:
//! shallow id/filePath/importedAt strings), so legacy entries —
//! `contentFp`, old usage steps without `cacheWrite1hTokens`, unknown
//! keys — round-trip byte-for-byte through a rewrite. The typed
//! [`NotesSource`] (lh-core) is the construction/reading view on top:
//! `upsert_source` takes a typed source, `read_sources` converts the
//! guarded raw entries to typed values (entries whose optional fields
//! do not convert are skipped in the typed view but retained raw).
//! The golden `sources.json` converts typed ↔ raw byte-identically;
//! the raw map additionally survives shapes the typed view cannot
//! express, which is the data-compatibility-sacred half of the choice.

use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::UNIX_EPOCH;

use lh_core::chat::ExtractionRunUsage;
use lh_core::coverage::CoverageEntry;
use lh_core::graph::{
    GraphChain, GraphNode, NotesSource, Position, SessionCheckpoint, CURRENT_GRAPH_FORMAT_VERSION,
};
use lh_core::graph_deletion::LedgerRewritePlan;
use serde_json::{json, Map, Value};

use crate::atomic::{create_parent, remove_leftover_temps, write_text_atomic};
use crate::error::StoreError;
use crate::json::{parse_ts_json, to_ts_json, to_ts_json_compact};

/// TS runs every graph read-modify-write synchronously on one thread;
/// this does the same job for Rust threads (the `chats.rs` /
/// `source_organization.rs` precedent), so separate `GraphStore`
/// instances for the same data dir still exclude each other. Held
/// across every write / read-modify-write below; the private
/// `*_unlocked` helpers assume the caller already holds it (the mutex
/// is not reentrant, so public wrappers must lock exactly once).
static WRITE_LOCK: Mutex<()> = Mutex::new(());

fn lock() -> std::sync::MutexGuard<'static, ()> {
    WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One JSONL ledger in the graph directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LedgerKind {
    Nodes,
    Chains,
    Coverage,
    Sessions,
}

impl LedgerKind {
    fn file_name(self) -> &'static str {
        match self {
            LedgerKind::Nodes => "nodes.jsonl",
            LedgerKind::Chains => "chains.jsonl",
            LedgerKind::Coverage => "coverage.jsonl",
            LedgerKind::Sessions => "sessions.jsonl",
        }
    }
}

/// The graph-family store over `<data_dir>/graph`. Constructing it
/// purges the legacy `edges.jsonl`/`events.jsonl` ledgers (TS adapter
/// load behavior, `store/graph.ts:301-315`).
#[derive(Debug, Clone)]
pub struct GraphStore {
    dir: PathBuf,
}

impl GraphStore {
    pub fn new(data_dir: &Path) -> Self {
        let store = Self {
            dir: data_dir.join("graph"),
        };
        store.purge_legacy_ledgers();
        store
    }

    /// The graph directory (`<data>/graph`).
    pub fn graph_dir(&self) -> &Path {
        &self.dir
    }

    fn purge_legacy_ledgers(&self) {
        let _guard = lock();
        for legacy in ["edges.jsonl", "events.jsonl"] {
            let file = self.dir.join(legacy);
            if !file.exists() {
                continue;
            }
            match fs::remove_file(&file) {
                Ok(()) => {
                    tracing::info!(path = %file.display(), "[graph-store] purged legacy ledger");
                }
                Err(e) => {
                    tracing::warn!(path = %file.display(), error = %e, "[graph-store] could not purge legacy ledger");
                }
            }
        }
    }

    fn file(&self, kind: LedgerKind) -> PathBuf {
        self.dir.join(kind.file_name())
    }

    fn format_file(&self) -> PathBuf {
        self.dir.join("format.json")
    }

    fn sources_file(&self) -> PathBuf {
        self.dir.join("sources.json")
    }

    fn positions_file(&self) -> PathBuf {
        self.dir.join("positions.json")
    }

    // ─── the format stamp (graph-format.ts) ────────────────────────────────

    /// The stamped format version, or `None` when unstamped: missing
    /// file, corrupt JSON, non-object, or a `version` that is not an
    /// integer number (`2.0` counts as the integer 2). Integers `<= 1`
    /// (0, negatives) are stamped-and-understood.
    pub fn stamped_version(&self) -> Option<i64> {
        let raw = fs::read_to_string(self.format_file()).ok()?;
        let parsed = parse_ts_json(&raw).ok()?;
        let version = parsed.get("version")?;
        if let Some(i) = version.as_i64() {
            return Some(i);
        }
        if let Some(u) = version.as_u64() {
            return Some(i64::try_from(u).unwrap_or(i64::MAX));
        }
        let f = version.as_f64()?;
        if f.is_finite() && f.fract() == 0.0 {
            Some(f as i64)
        } else {
            None
        }
    }

    /// Read-side guard: refuses a data dir stamped newer than this
    /// build, with the exact TS message. Never writes.
    pub fn assert_format(&self) -> Result<(), StoreError> {
        if let Some(v) = self.stamped_version() {
            if v > CURRENT_GRAPH_FORMAT_VERSION {
                return Err(StoreError::GraphFormatVersion(v));
            }
        }
        Ok(())
    }

    /// Write-side stamp (lazy v1): writes `format.json` only when
    /// unstamped ([`Self::stamped_version`] is `None`); a stamped
    /// version — including 0/negative, and including a newer integer —
    /// is left untouched. Content is exactly
    /// `JSON.stringify({version: 1}, null, "\t") + "\n"`, written
    /// atomically with the in-place fallback allowed.
    ///
    /// Deliberate deviation from the TS lazy stamp: a `format.json`
    /// that is present but unparseable / unstamped (corrupt JSON, a
    /// non-integer `version`, a non-object document) is REFUSED with
    /// [`StoreError::Corrupt`] instead of being silently overwritten
    /// with v1 — it may be a newer build's stamp this build cannot
    /// read. Only a genuinely absent file (`NotFound`) is stamped.
    pub fn ensure_format(&self) -> Result<(), StoreError> {
        let _guard = lock();
        self.ensure_format_unlocked()
    }

    /// [`Self::ensure_format`] for callers already holding the write lock.
    fn ensure_format_unlocked(&self) -> Result<(), StoreError> {
        if self.stamped_version().is_some() {
            return Ok(());
        }
        let file = self.format_file();
        match fs::symlink_metadata(&file) {
            Ok(_) => {
                return Err(StoreError::Corrupt(format!(
                    "Corrupt or unsupported graph format stamp: {}",
                    file.display()
                )));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(StoreError::io(&file, e)),
        }
        create_parent(&file).map_err(|e| StoreError::io(&file, e))?;
        let body = format!("{}\n", to_ts_json(&json!({"version": 1})));
        write_text_atomic(&file, &body, None, true).map_err(|e| StoreError::io(&file, e))
    }

    // ─── JSONL reads ───────────────────────────────────────────────────────

    /// Parsed non-blank lines of a ledger file; a missing/unreadable
    /// file reads as no lines, corrupt lines are skipped (TS
    /// `readRawLines`).
    fn read_raw_values(path: &Path) -> Vec<Value> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(_) => return Vec::new(),
        };
        let text = String::from_utf8_lossy(&bytes);
        let mut out = Vec::new();
        for line in text.split('\n') {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(value) = parse_ts_json(trimmed) {
                out.push(value);
            }
        }
        out
    }

    fn read_lines<T>(
        &self,
        kind: LedgerKind,
        parse: fn(&Value) -> Option<T>,
    ) -> Result<Vec<T>, StoreError> {
        self.assert_format()?;
        Ok(Self::read_raw_values(&self.file(kind))
            .iter()
            .filter_map(parse)
            .collect())
    }

    /// Raw node lines in append order (repeated ids are link-appends).
    pub fn read_nodes(&self) -> Result<Vec<GraphNode>, StoreError> {
        self.read_lines(LedgerKind::Nodes, parse_graph_node)
    }

    /// Raw chain assertion lines in append order.
    pub fn read_chains(&self) -> Result<Vec<GraphChain>, StoreError> {
        self.read_lines(LedgerKind::Chains, parse_graph_chain)
    }

    /// Coverage rows in append order.
    pub fn read_coverage(&self) -> Result<Vec<CoverageEntry>, StoreError> {
        self.read_lines(LedgerKind::Coverage, parse_coverage_entry)
    }

    /// Sessions checkpoint rows in append order.
    pub fn read_checkpoints(&self) -> Result<Vec<SessionCheckpoint>, StoreError> {
        self.read_lines(LedgerKind::Sessions, parse_checkpoint)
    }

    // ─── JSONL writes ──────────────────────────────────────────────────────

    /// Append one compact JSON line: creates the graph dir, asserts
    /// then ensures the format stamp, appends with no fsync. The
    /// assert is a deliberate deviation from TS `appendLine` (which
    /// never asserts): a newer-stamped dir refuses the write instead
    /// of appending v1 records into data this build does not
    /// understand. Torn-tail repair (delegated deviation): when the
    /// file is non-empty and does not end in `\n`, a `\n` is appended
    /// first so the new record never glues onto a torn tail. The
    /// whole check-and-append runs under the process-wide write lock.
    pub fn append_line(&self, kind: LedgerKind, record: &Value) -> Result<(), StoreError> {
        let _guard = lock();
        self.append_line_unlocked(kind, record)
    }

    /// [`Self::append_line`] for callers already holding the write lock.
    fn append_line_unlocked(&self, kind: LedgerKind, record: &Value) -> Result<(), StoreError> {
        self.assert_format()?;
        let file = self.file(kind);
        create_parent(&file).map_err(|e| StoreError::io(&file, e))?;
        self.ensure_format_unlocked()?;
        let mut line = String::new();
        if file_needs_newline(&file) {
            line.push('\n');
        }
        line.push_str(&to_ts_json_compact(record));
        line.push('\n');
        let mut handle = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&file)
            .map_err(|e| StoreError::io(&file, e))?;
        handle
            .write_all(line.as_bytes())
            .map_err(|e| StoreError::io(&file, e))
    }

    /// Append one node line. TS: `appendNode`.
    pub fn append_node(&self, node: &GraphNode) -> Result<(), StoreError> {
        let value = serde_json::to_value(node).map_err(|e| StoreError::Serialize(e.to_string()))?;
        self.append_line(LedgerKind::Nodes, &value)
    }

    /// Append one chain assertion line. TS: `appendChain`.
    pub fn append_chain(&self, chain: &GraphChain) -> Result<(), StoreError> {
        let value =
            serde_json::to_value(chain).map_err(|e| StoreError::Serialize(e.to_string()))?;
        self.append_line(LedgerKind::Chains, &value)
    }

    /// Append one coverage row. TS: `appendCoverage`.
    pub fn append_coverage(&self, entry: &CoverageEntry) -> Result<(), StoreError> {
        let value =
            serde_json::to_value(entry).map_err(|e| StoreError::Serialize(e.to_string()))?;
        self.append_line(LedgerKind::Coverage, &value)
    }

    /// Append one sessions checkpoint row. TS: `appendCheckpoint`.
    pub fn append_checkpoint(&self, checkpoint: &SessionCheckpoint) -> Result<(), StoreError> {
        let value =
            serde_json::to_value(checkpoint).map_err(|e| StoreError::Serialize(e.to_string()))?;
        self.append_line(LedgerKind::Sessions, &value)
    }

    /// Atomically replace each given ledger's full contents, in the
    /// caller's order (insertion order is observable in crash
    /// semantics). Per file: body = compact lines joined `"\n"` plus a
    /// trailing `"\n"` when non-empty (empty → empty file), atomic
    /// write (no in-place fallback), then leftover temps removed.
    /// Asserts — but still does not ensure — the format stamp: TS
    /// `rewriteLedgers` relied on callers having just read (which
    /// asserts), but a direct call must not rewrite a newer-stamped
    /// dir either. The whole rewrite runs under the write lock.
    /// TS: `rewriteLedgers`.
    pub fn rewrite_ledgers(&self, ledgers: &[(LedgerKind, &[Value])]) -> Result<(), StoreError> {
        let _guard = lock();
        self.rewrite_ledgers_unlocked(ledgers)
    }

    /// [`Self::rewrite_ledgers`] for callers already holding the lock.
    fn rewrite_ledgers_unlocked(
        &self,
        ledgers: &[(LedgerKind, &[Value])],
    ) -> Result<(), StoreError> {
        self.assert_format()?;
        for (kind, records) in ledgers {
            let file = self.file(*kind);
            create_parent(&file).map_err(|e| StoreError::io(&file, e))?;
            let mut body = records
                .iter()
                .map(to_ts_json_compact)
                .collect::<Vec<_>>()
                .join("\n");
            if !records.is_empty() {
                body.push('\n');
            }
            write_text_atomic(&file, &body, None, false).map_err(|e| StoreError::io(&file, e))?;
            remove_leftover_temps(&file);
        }
        Ok(())
    }

    /// Atomically replace the chains ledger with typed lines.
    /// TS: `rewriteLedgers({chains})`.
    pub fn rewrite_chains(&self, chains: &[GraphChain]) -> Result<(), StoreError> {
        let mut values = Vec::with_capacity(chains.len());
        for chain in chains {
            values.push(
                serde_json::to_value(chain).map_err(|e| StoreError::Serialize(e.to_string()))?,
            );
        }
        self.rewrite_ledgers(&[(LedgerKind::Chains, &values)])
    }

    /// Apply one deletion plan's ledger rewrite as a SINGLE
    /// `rewrite_ledgers` call, in TS order nodes → chains → coverage →
    /// checkpoints, for exactly the `Some` ledgers (an absent ledger's
    /// file is not touched; `Some([])` rewrites it empty). TS:
    /// `rewriteLedgers` at the `graph-deletion.ts` call sites
    /// (`:120,138,215-220,307,326-329`) — spec 04 §2.15.
    ///
    /// Positions are deliberately NOT applied here: TS writes them
    /// after the ledger rewrite (`graph-deletion.ts:239-241,338-340`),
    /// so the caller follows up with [`Self::write_positions_typed`]
    /// when the plan carries a positions write. This executor stays
    /// ledger-only, mirroring the port seam.
    pub fn apply_rewrite_plan(&self, plan: &LedgerRewritePlan) -> Result<(), StoreError> {
        let mut owned: Vec<(LedgerKind, Vec<Value>)> = Vec::new();
        if let Some(nodes) = &plan.nodes {
            owned.push((LedgerKind::Nodes, ledger_values(nodes)?));
        }
        if let Some(chains) = &plan.chains {
            owned.push((LedgerKind::Chains, ledger_values(chains)?));
        }
        if let Some(coverage) = &plan.coverage {
            owned.push((LedgerKind::Coverage, ledger_values(coverage)?));
        }
        if let Some(checkpoints) = &plan.checkpoints {
            owned.push((LedgerKind::Sessions, ledger_values(checkpoints)?));
        }
        let refs: Vec<(LedgerKind, &[Value])> = owned
            .iter()
            .map(|(kind, values)| (*kind, values.as_slice()))
            .collect();
        self.rewrite_ledgers(&refs)
    }

    /// The graph's version stamp: the max mtime (ms since the epoch)
    /// across `nodes.jsonl`, `chains.jsonl`, `sessions.jsonl`,
    /// `coverage.jsonl`, and `positions.json`; absent files are
    /// skipped and an all-absent graph reads `0.0`. Moves on ANY graph
    /// write, never on reads — the fs IS the counter. TS:
    /// `graphRevision` (`server/graph.ts:57-73`) — spec 04 §2.13.
    pub fn revision(&self) -> f64 {
        let mut revision = 0.0f64;
        for file in [
            self.file(LedgerKind::Nodes),
            self.file(LedgerKind::Chains),
            self.file(LedgerKind::Sessions),
            self.file(LedgerKind::Coverage),
            self.positions_file(),
        ] {
            let Ok(metadata) = fs::metadata(&file) else {
                continue;
            };
            let Ok(modified) = metadata.modified() else {
                continue;
            };
            let Ok(duration) = modified.duration_since(UNIX_EPOCH) else {
                continue;
            };
            revision = revision.max(duration.as_millis() as f64);
        }
        revision
    }

    // ─── sources.json ──────────────────────────────────────────────────────

    /// The guarded raw sources map (asserts the format stamp first).
    /// Corrupt/non-object reads as `{}`; entries failing the shallow
    /// TS guard (`id`/`filePath`/`importedAt` strings) are dropped.
    pub fn read_source_map(&self) -> Result<Map<String, Value>, StoreError> {
        self.assert_format()?;
        let bytes = match fs::read(self.sources_file()) {
            Ok(bytes) => bytes,
            Err(_) => return Ok(Map::new()),
        };
        let parsed = match parse_ts_json(&String::from_utf8_lossy(&bytes)) {
            Ok(value) => value,
            Err(_) => return Ok(Map::new()),
        };
        let Some(map) = parsed.as_object() else {
            return Ok(Map::new());
        };
        let mut out = Map::new();
        for (id, value) in map {
            if is_notes_source(value) {
                out.insert(id.clone(), value.clone());
            }
        }
        Ok(out)
    }

    /// The typed view of the sources map, in file order. Entries that
    /// pass the shallow guard but do not convert to the typed shape
    /// are skipped here (they remain in the raw map).
    pub fn read_sources(&self) -> Result<Vec<NotesSource>, StoreError> {
        Ok(self
            .read_source_map()?
            .into_values()
            .filter_map(|v| serde_json::from_value(v).ok())
            .collect())
    }

    /// Persist the whole sources map: asserts then ensures the stamp,
    /// pretty tab-indented JSON with no trailing newline, atomic with
    /// the in-place fallback allowed. TS: `writeSourceMap`.
    pub fn write_source_map(&self, map: &Map<String, Value>) -> Result<(), StoreError> {
        let _guard = lock();
        self.write_source_map_unlocked(map)
    }

    /// [`Self::write_source_map`] for callers already holding the lock
    /// (the read-modify-write methods below), so they never re-lock.
    fn write_source_map_unlocked(&self, map: &Map<String, Value>) -> Result<(), StoreError> {
        self.assert_format()?;
        let file = self.sources_file();
        create_parent(&file).map_err(|e| StoreError::io(&file, e))?;
        self.ensure_format_unlocked()?;
        let body = to_ts_json(&Value::Object(map.clone()));
        write_text_atomic(&file, &body, None, true).map_err(|e| StoreError::io(&file, e))
    }

    /// Upsert one source, keeping the existing record's `extractions`
    /// log when re-importing (an existing record without a log clears
    /// the key, as TS's `undefined` spread does). TS: `upsertSource`.
    pub fn upsert_source(&self, source: &NotesSource) -> Result<(), StoreError> {
        let _guard = lock();
        let mut map = self.read_source_map()?;
        let mut entry =
            serde_json::to_value(source).map_err(|e| StoreError::Serialize(e.to_string()))?;
        if let Some(prev) = map.get(&source.id) {
            let prev_extractions = prev.get("extractions").cloned();
            if let Some(obj) = entry.as_object_mut() {
                match prev_extractions {
                    Some(value) => {
                        obj.insert("extractions".to_string(), value);
                    }
                    None => {
                        obj.remove("extractions");
                    }
                }
            }
        }
        map.insert(source.id.clone(), entry);
        self.write_source_map_unlocked(&map)
    }

    /// Append one usage entry to a source's log, idempotent per
    /// `startedAt`; an unknown id is a no-op (nothing written). When
    /// the source exists the map is rewritten even for a duplicate, as
    /// TS does. TS: `appendSourceUsage`.
    pub fn append_source_usage(
        &self,
        id: &str,
        entry: &ExtractionRunUsage,
    ) -> Result<(), StoreError> {
        let _guard = lock();
        let mut map = self.read_source_map()?;
        let Some(source) = map.get_mut(id) else {
            return Ok(());
        };
        let value =
            serde_json::to_value(entry).map_err(|e| StoreError::Serialize(e.to_string()))?;
        let already = source
            .get("extractions")
            .and_then(Value::as_array)
            .is_some_and(|runs| {
                runs.iter().any(|r| {
                    r.get("startedAt")
                        .is_some_and(|v| started_at_matches(v, entry.started_at))
                })
            });
        if !already {
            // Guarded entries are objects, so the object view exists.
            if let Some(obj) = source.as_object_mut() {
                match obj.get_mut("extractions") {
                    Some(Value::Array(runs)) => runs.push(value),
                    Some(other) => {
                        // Corrupt log value: TS would throw spreading it; start fresh.
                        tracing::warn!(
                            source_id = id,
                            "source record has a non-array extractions log; replacing it"
                        );
                        *other = Value::Array(vec![value]);
                    }
                    None => {
                        obj.insert("extractions".to_string(), Value::Array(vec![value]));
                    }
                }
            }
        }
        self.write_source_map_unlocked(&map)
    }

    /// Delete sources by id. An empty id list — or no matching
    /// entries — writes nothing (mtime untouched) and returns 0.
    /// Otherwise the map is atomically written (no in-place fallback,
    /// leftover temps removed). TS: `deleteSources`.
    pub fn delete_sources<S: AsRef<str>>(&self, ids: &[S]) -> Result<usize, StoreError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let _guard = lock();
        let mut map = self.read_source_map()?;
        let mut removed = 0usize;
        for id in ids {
            if map.shift_remove(id.as_ref()).is_some() {
                removed += 1;
            }
        }
        if removed == 0 {
            return Ok(0);
        }
        let file = self.sources_file();
        create_parent(&file).map_err(|e| StoreError::io(&file, e))?;
        let body = to_ts_json(&Value::Object(map));
        write_text_atomic(&file, &body, None, false).map_err(|e| StoreError::io(&file, e))?;
        remove_leftover_temps(&file);
        Ok(removed)
    }

    // ─── positions.json (stamp-exempt: never asserts, never ensures) ──────

    /// The resting layout map as raw `{x, y}` values, in file order.
    /// Missing/corrupt/non-object reads as `{}`; invalid entries drop;
    /// each kept entry is rebuilt as exactly `{x, y}`. Never fails.
    /// TS: `readPositionMap`.
    pub fn read_positions(&self) -> Map<String, Value> {
        let bytes = match fs::read(self.positions_file()) {
            Ok(bytes) => bytes,
            Err(_) => return Map::new(),
        };
        let parsed = match parse_ts_json(&String::from_utf8_lossy(&bytes)) {
            Ok(value) => value,
            Err(_) => return Map::new(),
        };
        let Some(positions) = parsed.get("positions").and_then(Value::as_object) else {
            return Map::new();
        };
        let mut out = Map::new();
        for (id, value) in positions {
            if let Some(point) = parse_position(value) {
                out.insert(id.clone(), point);
            }
        }
        out
    }

    /// The typed positions view, in file order.
    pub fn read_positions_typed(&self) -> Vec<(String, Position)> {
        self.read_positions()
            .into_iter()
            .filter_map(|(id, v)| {
                serde_json::from_value::<Position>(v)
                    .ok()
                    .map(|position| (id, position))
            })
            .collect()
    }

    /// Replace the whole positions map: `{positions, updatedAt}` pretty
    /// tab-indented, no trailing newline, atomic without the in-place
    /// fallback; no format stamp involvement. `updated_at` is the ISO
    /// stamp the caller mints (TS `new Date().toISOString()`).
    /// TS: `writePositionMap`.
    pub fn write_positions(
        &self,
        positions: &Map<String, Value>,
        updated_at: &str,
    ) -> Result<(), StoreError> {
        let _guard = lock();
        let file = self.positions_file();
        create_parent(&file).map_err(|e| StoreError::io(&file, e))?;
        let mut root = Map::new();
        root.insert("positions".to_string(), Value::Object(positions.clone()));
        root.insert(
            "updatedAt".to_string(),
            Value::String(updated_at.to_string()),
        );
        let body = to_ts_json(&Value::Object(root));
        write_text_atomic(&file, &body, None, false).map_err(|e| StoreError::io(&file, e))
    }

    /// Replace the whole positions map from typed points, in slice
    /// order. TS: `writePositions`.
    pub fn write_positions_typed(
        &self,
        positions: &[(String, Position)],
        updated_at: &str,
    ) -> Result<(), StoreError> {
        let mut map = Map::new();
        for (id, point) in positions {
            let value =
                serde_json::to_value(point).map_err(|e| StoreError::Serialize(e.to_string()))?;
            map.insert(id.clone(), value);
        }
        self.write_positions(&map, updated_at)
    }
}

/// `true` when `file` exists, is non-empty, and its last byte is not
/// `\n` (a torn append tail). Missing/empty files need no repair.
fn file_needs_newline(file: &Path) -> bool {
    let mut handle = match OpenOptions::new().read(true).open(file) {
        Ok(handle) => handle,
        Err(_) => return false,
    };
    let len = match handle.metadata() {
        Ok(meta) => meta.len(),
        Err(_) => return false,
    };
    if len == 0 {
        return false;
    }
    if handle.seek(SeekFrom::Start(len - 1)).is_err() {
        return false;
    }
    let mut byte = [0u8; 1];
    match handle.read_exact(&mut byte) {
        Ok(()) => byte[0] != b'\n',
        Err(_) => false,
    }
}

/// Convert typed ledger lines to the raw values `rewrite_ledgers`
/// takes (one `serde_json::to_value` per line; field order and extras
/// are the typed values' own serialization).
fn ledger_values<T: serde::Serialize>(items: &[T]) -> Result<Vec<Value>, StoreError> {
    items
        .iter()
        .map(|item| serde_json::to_value(item).map_err(|e| StoreError::Serialize(e.to_string())))
        .collect()
}

fn started_at_matches(value: &Value, started_at: i64) -> bool {
    value.as_i64() == Some(started_at) || value.as_f64().is_some_and(|f| f == started_at as f64)
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn is_provenance_point(value: &Value) -> bool {
    value.is_object()
        && str_field(value, "chatId").is_some()
        && str_field(value, "messageId").is_some()
}

fn is_provenance_array(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_array)
        .is_some_and(|points| points.iter().all(is_provenance_point))
}

fn is_string_array(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_array)
        .is_some_and(|items| items.iter().all(Value::is_string))
}

/// TS `isGraphNode` (`store/graph.ts:98-107`) + typed conversion
/// (unknown keys ride the flatten extras).
fn parse_graph_node(value: &Value) -> Option<GraphNode> {
    if !value.is_object()
        || str_field(value, "id").is_none()
        || str_field(value, "name").is_none()
        || str_field(value, "statement").is_none()
        || str_field(value, "createdAt").is_none()
        || !is_string_array(value.get("aliases"))
        || !is_provenance_array(value.get("provenance"))
    {
        return None;
    }
    serde_json::from_value(value.clone()).ok()
}

/// TS `isGraphChain` (`store/graph.ts:113-122`): premises non-empty.
fn parse_graph_chain(value: &Value) -> Option<GraphChain> {
    let premises_ok = value
        .get("premises")
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty() && items.iter().all(Value::is_string));
    if !value.is_object()
        || str_field(value, "id").is_none()
        || str_field(value, "conclusion").is_none()
        || str_field(value, "createdAt").is_none()
        || !premises_ok
        || !is_provenance_array(value.get("provenance"))
    {
        return None;
    }
    serde_json::from_value(value.clone()).ok()
}

/// TS `isCheckpoint` (`store/graph.ts:124-125`).
fn parse_checkpoint(value: &Value) -> Option<SessionCheckpoint> {
    if !value.is_object()
        || str_field(value, "chatId").is_none()
        || str_field(value, "foldedAt").is_none()
    {
        return None;
    }
    serde_json::from_value(value.clone()).ok()
}

/// Coverage `tokens` as a u64. TS accepts any number; the typed
/// `CoverageEntry` carries a u64, so a numeric tokens value that is
/// fractional, negative, or out of u64 range skips the line
/// (delegated deviation; integral floats like `63.0` convert).
fn coverage_tokens(value: Option<&Value>) -> Option<u64> {
    let value = value?;
    if let Some(u) = value.as_u64() {
        return Some(u);
    }
    if let Some(i) = value.as_i64() {
        return u64::try_from(i).ok();
    }
    let f = value.as_f64()?;
    if f.is_finite() && f.fract() == 0.0 && (0.0..18446744073709551616.0).contains(&f) {
        Some(f as u64)
    } else {
        None
    }
}

/// TS `isCoverageEntry` (`store/graph.ts:127-128`), with the delegated
/// tokens rule above. `CoverageEntry` has no extras channel (F1 core
/// type), so unknown keys do not survive a coverage rewrite.
fn parse_coverage_entry(value: &Value) -> Option<CoverageEntry> {
    if !value.is_object() {
        return None;
    }
    Some(CoverageEntry {
        chat_id: str_field(value, "chatId")?.to_string(),
        fp: str_field(value, "fp")?.to_string(),
        tokens: coverage_tokens(value.get("tokens"))?,
        folded_at: str_field(value, "foldedAt")?.to_string(),
    })
}

/// TS `isNotesSource` (`store/graph.ts:317-318`): the shallow guard.
fn is_notes_source(value: &Value) -> bool {
    value.is_object()
        && str_field(value, "id").is_some()
        && str_field(value, "filePath").is_some()
        && str_field(value, "importedAt").is_some()
}

/// TS `isPosition` (`store/graph.ts:266-267`): finite numeric x/y.
/// The kept value is rebuilt as exactly `{x, y}` (extras drop).
fn parse_position(value: &Value) -> Option<Value> {
    let x = value.get("x")?;
    let y = value.get("y")?;
    if !x.as_f64().is_some_and(|f| f.is_finite()) || !y.as_f64().is_some_and(|f| f.is_finite()) {
        return None;
    }
    let mut out = Map::new();
    out.insert("x".to_string(), x.clone());
    out.insert("y".to_string(), y.clone());
    Some(Value::Object(out))
}
