//! Source organization: the folder tree and per-source placements in
//! `<data>/graph/source-organization.json`. TS:
//! `src/store/source-organization.ts` (read/write, tab-indented JSON +
//! trailing newline, format-stamp guarded), `src/core/source-organization.ts`
//! (validation, actions, import placement), and the store-facing parts
//! of `src/server/source-organization.ts` (`change`'s notes branch,
//! `registerImport`). Spec 04 §2.17.
//!
//! Representation: the document is kept as the raw ordered JSON object
//! ([`SourceOrganization`]), because TS `parseSourceOrganization`
//! returns its input object itself and the write path stringifies that
//! whole object — unknown keys at every level, and their order, survive
//! a read → write round trip exactly. Typed [`SourceFolder`] /
//! [`SourcePlacement`] structs are the reading view on top (the
//! jobs/graph-store precedent); folder key order follows the TS
//! creation literals (`id, createdAt, name, parentId[, importPath]`),
//! not the interface declaration order.
//!
//! The TS `sources-changed` emit on write is the server layer's job in
//! Rust (the chats/jobs stores are likewise event-free).
//!
//! Concurrency: TS runs every read-modify-write synchronously on one
//! thread. The `apply_action` / `rename_*` / `create_folder` / … /
//! `register_imported_source` methods hold a process-wide lock across
//! their read-modify-write (the `chats.rs` precedent), so concurrent
//! Rust threads cannot lose each other's edits. A plain
//! [`SourceOrganizationStore::read`] takes no lock: writes land by
//! atomic rename, so a read sees a whole old or new document.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use lh_core::ids;
use lh_core::notes_limits::notes_source_id;

use crate::atomic::{create_parent, remove_leftover_temps, write_text_atomic};
use crate::error::StoreError;
use crate::graph::GraphStore;
use crate::json::{parse_ts_json, to_ts_json};

/// Serializes read-modify-writes across threads (see module docs).
static WRITE_LOCK: Mutex<()> = Mutex::new(());

fn lock() -> std::sync::MutexGuard<'static, ()> {
    WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

fn action_err(message: &str) -> StoreError {
    StoreError::InvalidSourceOrganizationAction(message.to_string())
}

/// JS whitespace for `String.prototype.trim` (the same set as lh-core's
/// `content_reader::js_is_space`, which is crate-private there).
fn js_is_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(js_is_space)
}

fn js_nonblank(s: &str) -> bool {
    !js_trim(s).is_empty()
}

// ─── typed views ─────────────────────────────────────────────────────────────

/// One folder. TS: `SourceFolder` (`src/core/source-organization.ts:5-12`).
/// Field order is the TS writers' stored order: creation literals are
/// `{id, createdAt, name, parentId[, importPath]}` (core `:115`, `:153`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceFolder {
    pub id: String,
    pub created_at: String,
    pub name: String,
    pub parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub import_path: Option<String>,
    /// Unknown keys, preserved verbatim in the raw document; in this
    /// typed view they collect here (after the known fields).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl SourceFolder {
    /// The typed view of one raw folder object.
    pub fn from_value(value: &Value) -> Option<Self> {
        serde_json::from_value(value.clone()).ok()
    }
}

/// One source's placement. TS: `SourcePlacement`
/// (`src/core/source-organization.ts:13-17`). `name` is the imported-file
/// display override only; chat titles live in the chat store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourcePlacement {
    pub folder_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Unknown keys, preserved verbatim in the raw document.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl SourcePlacement {
    /// The typed view of one raw placement object.
    pub fn from_value(value: &Value) -> Option<Self> {
        serde_json::from_value(value.clone()).ok()
    }
}

/// A freshly minted folder identity. TS: the `{id, createdAt}` pair the
/// server passes in (`server/source-organization.ts:14`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewFolder {
    pub id: String,
    pub created_at: String,
}

/// One validated organization operation. TS: `OrganizationAction`
/// (`src/core/source-organization.ts:41-46`); names arrive trimmed by
/// [`parse_organization_action`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrganizationAction {
    CreateFolder {
        name: String,
        parent_id: Option<String>,
    },
    RenameFolder {
        id: String,
        name: String,
    },
    RenameSource {
        id: String,
        name: String,
    },
    Move {
        kind: MoveKind,
        id: String,
        parent_id: Option<String>,
    },
    DeleteFolder {
        id: String,
    },
}

/// TS: the `move` action's `kind` (`core/source-organization.ts:45`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveKind {
    Source,
    Folder,
}

/// One directory source entry. TS: `SourceEntry`
/// (`src/core/source-organization.ts:23-31`). The directory read that
/// builds these (chats + graph sources + missing provenance) is the
/// server layer (`server/source-organization.ts:15-28`); only the entry
/// shape and the practice projection live here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceEntry {
    pub id: String,
    pub kind: SourceEntryKind,
    /// `"teach"` / `"practice"` / legacy-absent; read projection only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_kind: Option<String>,
    pub label: Option<String>,
    pub created_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
}

/// TS: `SourceEntry.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceEntryKind {
    Chat,
    Notes,
    Missing,
}

/// TS: `SourceDirectory` (`core/source-organization.ts:32-35`).
#[derive(Debug, Clone, PartialEq)]
pub struct SourceDirectory {
    pub organization: SourceOrganization,
    pub sources: Vec<SourceEntry>,
}

/// Chains browsing and practice picking hide practice-session rows
/// (projection only; the full organization is kept). TS:
/// `chainSourceDirectory` (`core/source-organization.ts:38-40`).
pub fn chain_source_directory(directory: &SourceDirectory) -> SourceDirectory {
    SourceDirectory {
        organization: directory.organization.clone(),
        sources: directory
            .sources
            .iter()
            .filter(|s| s.chat_kind.as_deref() != Some("practice"))
            .cloned()
            .collect(),
    }
}

/// Display label for an imported file path: basename (split on `/` or
/// `\`), final extension removed. TS: `sourceFileLabel`
/// (`src/core/source-label.ts:3-6`).
pub fn source_file_label(file_path: &str) -> String {
    let base = file_path
        .rsplit(['/', '\\'])
        .next()
        .filter(|part| !part.is_empty())
        .unwrap_or(file_path);
    // /\.[^.]+$/ — a trailing dot-suffix of non-dot characters.
    let stripped = match base.rfind('.') {
        Some(dot) if dot + 1 < base.len() => &base[..dot],
        _ => base,
    };
    if stripped.is_empty() {
        base.to_string()
    } else {
        stripped.to_string()
    }
}

// ─── the raw document ────────────────────────────────────────────────────────

/// The organization document as its raw ordered JSON object
/// (`{version, folders, placements}`). TS: `SourceOrganization`
/// (`core/source-organization.ts:18-22`); key order and unknown keys
/// are the file's own, exactly as TS round-trips them.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceOrganization(pub Map<String, Value>);

impl SourceOrganization {
    /// `{version: 1, folders: [], placements: {}}`. TS:
    /// `emptySourceOrganization` (`core/source-organization.ts:48`).
    pub fn empty() -> Self {
        empty_source_organization()
    }

    pub fn to_value(&self) -> Value {
        Value::Object(self.0.clone())
    }

    /// Typed folders in file order. Entries that do not convert are
    /// skipped (only reachable on a document that never went through
    /// [`parse_source_organization`]).
    pub fn folders(&self) -> Vec<SourceFolder> {
        self.folders_raw()
            .iter()
            .filter_map(SourceFolder::from_value)
            .collect()
    }

    /// The typed folder with this id, if present.
    pub fn folder(&self, id: &str) -> Option<SourceFolder> {
        self.folders_raw()
            .iter()
            .find(|f| raw_folder_id(f) == Some(id))
            .and_then(SourceFolder::from_value)
    }

    /// Typed placements in file order.
    pub fn placements(&self) -> Vec<(String, SourcePlacement)> {
        match self.placements_raw() {
            Some(map) => map
                .iter()
                .filter_map(|(id, value)| {
                    SourcePlacement::from_value(value).map(|p| (id.clone(), p))
                })
                .collect(),
            None => Vec::new(),
        }
    }

    /// This source's placement, if it has one. TS: `placementOf`
    /// (`core/source-organization.ts:49-50`).
    pub fn placement_of(&self, id: &str) -> Option<SourcePlacement> {
        placement_of(self, id)
    }

    fn folders_raw(&self) -> &[Value] {
        self.0
            .get("folders")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    fn placements_raw(&self) -> Option<&Map<String, Value>> {
        self.0.get("placements").and_then(Value::as_object)
    }

    fn folders_array_mut(&mut self) -> &mut Vec<Value> {
        let entry = self
            .0
            .entry("folders")
            .or_insert_with(|| Value::Array(Vec::new()));
        if !matches!(entry, Value::Array(_)) {
            *entry = Value::Array(Vec::new());
        }
        match entry {
            Value::Array(items) => items,
            _ => unreachable!("folders repaired to an array above"),
        }
    }

    fn placements_map_mut(&mut self) -> &mut Map<String, Value> {
        let entry = self
            .0
            .entry("placements")
            .or_insert_with(|| Value::Object(Map::new()));
        if !matches!(entry, Value::Object(_)) {
            *entry = Value::Object(Map::new());
        }
        match entry {
            Value::Object(map) => map,
            _ => unreachable!("placements repaired to an object above"),
        }
    }
}

/// `{version: 1, folders: [], placements: {}}`. TS:
/// `emptySourceOrganization` (`core/source-organization.ts:48`).
pub fn empty_source_organization() -> SourceOrganization {
    let mut map = Map::new();
    map.insert("version".to_string(), json!(1));
    map.insert("folders".to_string(), Value::Array(Vec::new()));
    map.insert("placements".to_string(), Value::Object(Map::new()));
    SourceOrganization(map)
}

/// This source's typed placement, if it has one. TS: `placementOf`
/// (`core/source-organization.ts:49-50`) — own-property test, so a
/// placement keyed by an absent id is `None`, never a prototype answer.
pub fn placement_of(state: &SourceOrganization, id: &str) -> Option<SourcePlacement> {
    let value = state.placements_raw()?.get(id)?;
    SourcePlacement::from_value(value)
}

fn raw_folder_id(folder: &Value) -> Option<&str> {
    folder.get("id").and_then(Value::as_str)
}

fn raw_parent_id(folder: &Value) -> Option<String> {
    match folder.get("parentId") {
        Some(Value::String(parent)) => Some(parent.clone()),
        _ => None,
    }
}

fn folder_object_mut<'a>(folders: &'a mut [Value], id: &str) -> Option<&'a mut Map<String, Value>> {
    folders
        .iter_mut()
        .find(|f| raw_folder_id(f) == Some(id))
        .and_then(Value::as_object_mut)
}

fn folder_id_value(parent_id: Option<&str>) -> Value {
    match parent_id {
        Some(parent) => Value::String(parent.to_string()),
        None => Value::Null,
    }
}

/// The folder object TS builds when creating one: keys in literal order
/// `id, createdAt, name, parentId[, importPath]`
/// (`core/source-organization.ts:115`, `:153`).
fn new_folder_value(
    fresh: &NewFolder,
    name: &str,
    parent_id: Option<&str>,
    import_path: Option<&str>,
) -> Value {
    let mut map = Map::new();
    map.insert("id".to_string(), Value::String(fresh.id.clone()));
    map.insert(
        "createdAt".to_string(),
        Value::String(fresh.created_at.clone()),
    );
    map.insert("name".to_string(), Value::String(name.to_string()));
    map.insert("parentId".to_string(), folder_id_value(parent_id));
    if let Some(import_path) = import_path {
        map.insert(
            "importPath".to_string(),
            Value::String(import_path.to_string()),
        );
    }
    Value::Object(map)
}

// ─── pure operations (TS core/source-organization.ts) ───────────────────────

/// Whether `id` may be moved under `parent_id`: the parent chain must
/// exist and be acyclic (a dangling or empty-string parent fails, as
/// does the folder itself). Used both for validation and to check
/// drops server-side. TS: `canMoveFolder` (`core/source-organization.ts:58-68`).
pub fn can_move_folder(state: &SourceOrganization, id: &str, parent_id: Option<&str>) -> bool {
    can_move_folder_in(state.folders_raw(), id, parent_id)
}

fn can_move_folder_in(folders: &[Value], id: &str, parent_id: Option<&str>) -> bool {
    let mut seen: HashSet<String> = HashSet::from([id.to_string()]);
    let mut next: Option<String> = parent_id.map(str::to_string);
    while let Some(current) = next {
        if !seen.insert(current.clone()) {
            return false;
        }
        let Some(folder) = folders
            .iter()
            .find(|f| raw_folder_id(f) == Some(current.as_str()))
        else {
            return false;
        };
        next = raw_parent_id(folder);
    }
    true
}

/// A folder is structurally empty when no folder parents to it and no
/// listed source is placed in it (an empty placement record still makes
/// its folder nonempty). TS: `folderIsEmpty`
/// (`core/source-organization.ts:52-55`).
pub fn folder_is_empty(state: &SourceOrganization, id: &str, source_ids: &[String]) -> bool {
    !state
        .folders_raw()
        .iter()
        .any(|f| raw_parent_id(f).as_deref() == Some(id))
        && !source_ids.iter().any(|source_id| {
            placement_of(state, source_id).is_some_and(|p| p.folder_id.as_deref() == Some(id))
        })
}

/// Validate a raw document, refusing corrupt or newer data rather than
/// ever overwriting it. TS: `parseSourceOrganization`
/// (`core/source-organization.ts:71-90`) — `version` must be 1, folder
/// ids unique non-empty, names non-blank, every parent chain valid and
/// acyclic, every placement's `folderId` null or an existing folder and
/// its `name` absent or non-blank. Unknown keys pass through untouched.
pub fn parse_source_organization(raw: &Value) -> Result<SourceOrganization, StoreError> {
    let invalid = || StoreError::InvalidSourceOrganization;
    let Some(map) = raw.as_object() else {
        return Err(invalid());
    };
    let version_is_one = map
        .get("version")
        .and_then(Value::as_f64)
        .is_some_and(|v| v == 1.0);
    let Some(folders) = map.get("folders").and_then(Value::as_array) else {
        return Err(invalid());
    };
    let Some(placements) = map.get("placements").and_then(Value::as_object) else {
        return Err(invalid());
    };
    if !version_is_one {
        return Err(invalid());
    }
    let mut ids: HashSet<&str> = HashSet::new();
    let mut parents: Vec<(&str, Option<String>)> = Vec::with_capacity(folders.len());
    for folder in folders {
        let Some(folder) = folder.as_object() else {
            return Err(invalid());
        };
        let Some(id) = folder.get("id").and_then(Value::as_str) else {
            return Err(invalid());
        };
        if id.is_empty() || !ids.insert(id) {
            return Err(invalid());
        }
        let name_ok = folder
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(js_nonblank);
        if !name_ok {
            return Err(invalid());
        }
        let parent_id = match folder.get("parentId") {
            Some(Value::Null) => None,
            Some(Value::String(parent)) => Some(parent.clone()),
            _ => return Err(invalid()),
        };
        if folder.get("createdAt").and_then(Value::as_str).is_none() {
            return Err(invalid());
        }
        if let Some(import_path) = folder.get("importPath") {
            if import_path.as_str().is_none() {
                return Err(invalid());
            }
        }
        parents.push((id, parent_id));
    }
    for (id, parent_id) in &parents {
        if !can_move_folder_in(folders, id, parent_id.as_deref()) {
            return Err(invalid());
        }
    }
    for placement in placements.values() {
        let Some(placement) = placement.as_object() else {
            return Err(invalid());
        };
        let folder_ok = match placement.get("folderId") {
            Some(Value::Null) => true,
            Some(Value::String(folder_id)) => ids.contains(folder_id.as_str()),
            _ => false,
        };
        if !folder_ok {
            return Err(invalid());
        }
        if let Some(name) = placement.get("name") {
            if !name.as_str().is_some_and(js_nonblank) {
                return Err(invalid());
            }
        }
    }
    Ok(SourceOrganization(map.clone()))
}

fn action_id(map: &Map<String, Value>) -> Result<String, StoreError> {
    match map.get("id").and_then(Value::as_str) {
        Some(id) if !id.is_empty() => Ok(id.to_string()),
        _ => Err(action_err("A source or folder ID is required.")),
    }
}

fn action_name(map: &Map<String, Value>) -> Result<String, StoreError> {
    match map.get("name").and_then(Value::as_str) {
        Some(name) if js_nonblank(name) => Ok(js_trim(name).to_string()),
        _ => Err(action_err("Name must be a non-empty string.")),
    }
}

fn action_parent(map: &Map<String, Value>) -> Result<Option<String>, StoreError> {
    match map.get("parentId") {
        Some(Value::Null) => Ok(None),
        Some(Value::String(parent)) => Ok(Some(parent.clone())),
        _ => Err(action_err("Invalid parent folder.")),
    }
}

/// Parse and validate one organization action from a request object.
/// TS: `parseOrganizationAction` (`core/source-organization.ts:92-107`)
/// — names are trimmed, ids must be non-empty strings, `parentId` must
/// be present as null or string, and a `move`'s kind is checked before
/// its id/parent. An array body reaches the switch and reports
/// "Unknown source organization action.", as in TS.
pub fn parse_organization_action(raw: &Value) -> Result<OrganizationAction, StoreError> {
    let map = match raw {
        Value::Object(map) => map,
        Value::Array(_) => return Err(action_err("Unknown source organization action.")),
        _ => return Err(action_err("Invalid source organization action.")),
    };
    match map.get("action").and_then(Value::as_str) {
        Some("create-folder") => {
            let name = action_name(map)?;
            let parent_id = action_parent(map)?;
            Ok(OrganizationAction::CreateFolder { name, parent_id })
        }
        Some("rename-folder") => Ok(OrganizationAction::RenameFolder {
            id: action_id(map)?,
            name: action_name(map)?,
        }),
        Some("rename-source") => Ok(OrganizationAction::RenameSource {
            id: action_id(map)?,
            name: action_name(map)?,
        }),
        Some("delete-folder") => Ok(OrganizationAction::DeleteFolder {
            id: action_id(map)?,
        }),
        Some("move") => {
            let kind = match map.get("kind").and_then(Value::as_str) {
                Some("source") => MoveKind::Source,
                Some("folder") => MoveKind::Folder,
                _ => return Err(action_err("Invalid move kind.")),
            };
            Ok(OrganizationAction::Move {
                kind,
                id: action_id(map)?,
                parent_id: action_parent(map)?,
            })
        }
        _ => Err(action_err("Unknown source organization action.")),
    }
}

/// Apply one action to a cloned document (the input is untouched, as
/// with TS `structuredClone`). TS: `applyOrganizationAction`
/// (`core/source-organization.ts:110-135`). `source_ids` is the current
/// directory's source id set (moves of sources and the empty-folder
/// test consult it); `new_folder` mints the identity for a create.
/// `rename-source` is excluded in TS at the type level and handled by
/// the caller (chat titles live in the chat store; notes renames go
/// through [`rename_source_placement`]) — here it is refused instead of
/// falling into the delete-folder branch the TS runtime would take.
pub fn apply_organization_action(
    state: &SourceOrganization,
    action: &OrganizationAction,
    source_ids: &[String],
    new_folder: &NewFolder,
) -> Result<SourceOrganization, StoreError> {
    let mut next = state.clone();
    // The parent-existence pre-check runs before every action that
    // carries a parentId (core:113).
    let carried_parent: Option<Option<&str>> = match action {
        OrganizationAction::CreateFolder { parent_id, .. } => Some(parent_id.as_deref()),
        OrganizationAction::Move { parent_id, .. } => Some(parent_id.as_deref()),
        _ => None,
    };
    if let Some(Some(parent)) = carried_parent {
        if !next
            .folders_raw()
            .iter()
            .any(|f| raw_folder_id(f) == Some(parent))
        {
            return Err(action_err("Parent folder no longer exists."));
        }
    }
    match action {
        OrganizationAction::CreateFolder { name, parent_id } => {
            next.folders_array_mut().push(new_folder_value(
                new_folder,
                name,
                parent_id.as_deref(),
                None,
            ));
        }
        OrganizationAction::Move {
            kind: MoveKind::Source,
            id,
            parent_id,
        } => {
            if !source_ids.iter().any(|s| s == id) {
                return Err(action_err("Source no longer exists."));
            }
            // {...existingPlacement, folderId} — spread keeps key order
            // and any name/extras (core:120).
            let mut placement = match next.placements_raw().and_then(|m| m.get(id)) {
                Some(Value::Object(existing)) => existing.clone(),
                _ => Map::new(),
            };
            placement.insert(
                "folderId".to_string(),
                folder_id_value(parent_id.as_deref()),
            );
            next.placements_map_mut()
                .insert(id.clone(), Value::Object(placement));
        }
        OrganizationAction::RenameFolder { id, name } => {
            let folder = folder_object_mut(next.folders_array_mut(), id)
                .ok_or_else(|| action_err("Folder no longer exists."))?;
            folder.insert("name".to_string(), Value::String(name.clone()));
        }
        OrganizationAction::Move {
            kind: MoveKind::Folder,
            id,
            parent_id,
        } => {
            if folder_object_mut(next.folders_array_mut(), id).is_none() {
                return Err(action_err("Folder no longer exists."));
            }
            if !can_move_folder(&next, id, parent_id.as_deref()) {
                return Err(action_err(
                    "A folder cannot be moved into itself or its descendants.",
                ));
            }
            if let Some(folder) = folder_object_mut(next.folders_array_mut(), id) {
                folder.insert(
                    "parentId".to_string(),
                    folder_id_value(parent_id.as_deref()),
                );
            }
        }
        OrganizationAction::DeleteFolder { id } => {
            if !next
                .folders_raw()
                .iter()
                .any(|f| raw_folder_id(f) == Some(id.as_str()))
            {
                return Err(action_err("Folder no longer exists."));
            }
            if !folder_is_empty(&next, id, source_ids) {
                return Err(action_err(
                    "Only empty folders can be removed. Move their entries out first.",
                ));
            }
            next.folders_array_mut()
                .retain(|f| raw_folder_id(f) != Some(id.as_str()));
            // Placements naming the folder (only reachable for sources
            // outside `source_ids`) fall back to root (core:132).
            for placement in next.placements_map_mut().values_mut() {
                let falls_back = matches!(
                    placement.get("folderId"),
                    Some(Value::String(folder_id)) if folder_id == id
                );
                if falls_back {
                    if let Some(object) = placement.as_object_mut() {
                        object.insert("folderId".to_string(), Value::Null);
                    }
                }
            }
        }
        OrganizationAction::RenameSource { .. } => {
            return Err(action_err("Unknown source organization action."));
        }
    }
    Ok(next)
}

/// The notes branch of a source rename: set the placement `name` while
/// preserving the existing `folderId` (`{folderId: null,
/// ...existingPlacement, name}` — the spread keeps a placed file in its
/// folder). TS: `server/source-organization.ts:41`. The name arrives
/// already trimmed by [`parse_organization_action`]; chat renames are
/// the chat store's job and never reach this.
pub fn rename_source_placement(
    state: &SourceOrganization,
    id: &str,
    name: &str,
) -> SourceOrganization {
    let mut next = state.clone();
    let mut placement = Map::new();
    placement.insert("folderId".to_string(), Value::Null);
    if let Some(Value::Object(existing)) = next.placements_raw().and_then(|m| m.get(id)).cloned() {
        for (key, value) in existing {
            placement.insert(key, value);
        }
    }
    placement.insert("name".to_string(), Value::String(name.to_string()));
    next.placements_map_mut()
        .insert(id.to_string(), Value::Object(placement));
    next
}

/// Place a newly admitted import. An existing placement always wins
/// (the returned document is then unchanged and the bool is `false` —
/// TS returns the same object). Otherwise folders are rebuilt from the
/// path's directory segments, reusing the deepest existing folder whose
/// `importPath` matches (its ancestors may have been moved or deleted;
/// unused ones are not recreated). TS: `placeImportedSource`
/// (`core/source-organization.ts:139-159`).
pub fn place_imported_source(
    state: &SourceOrganization,
    source_id: &str,
    file_path: &str,
    make_folder: &mut dyn FnMut() -> NewFolder,
) -> (SourceOrganization, bool) {
    if placement_of(state, source_id).is_some() {
        return (state.clone(), false);
    }
    let mut next = state.clone();
    let segments: Vec<&str> = file_path.split('/').collect();
    let directories = &segments[..segments.len().saturating_sub(1)];
    let mut parent_id: Option<String> = None;
    let mut start = 0;
    for i in (0..directories.len()).rev() {
        let target = directories[..=i].join("/");
        let existing = next
            .folders_raw()
            .iter()
            .find(|f| f.get("importPath").and_then(Value::as_str) == Some(target.as_str()));
        if let Some(existing) = existing {
            parent_id = raw_folder_id(existing).map(str::to_string);
            start = i + 1;
            break;
        }
    }
    for i in start..directories.len() {
        let fresh = make_folder();
        let import_path = directories[..=i].join("/");
        next.folders_array_mut().push(new_folder_value(
            &fresh,
            directories[i],
            parent_id.as_deref(),
            Some(&import_path),
        ));
        parent_id = Some(fresh.id);
    }
    let mut placement = Map::new();
    placement.insert(
        "folderId".to_string(),
        folder_id_value(parent_id.as_deref()),
    );
    next.placements_map_mut()
        .insert(source_id.to_string(), Value::Object(placement));
    (next, true)
}

/// Admission-time registration after the source id is minted: a legacy
/// notes source with no placement stays at root (explicitly recorded,
/// no folders built); anything else goes through
/// [`place_imported_source`]. Returns the next document and whether it
/// changed (the caller writes only on a change, as TS checks identity).
/// TS: `registerImport` (`server/source-organization.ts:56-68`).
pub fn register_import_placement(
    state: &SourceOrganization,
    source_id: &str,
    file_path: &str,
    is_known_source: bool,
    make_folder: &mut dyn FnMut() -> NewFolder,
) -> (SourceOrganization, bool) {
    if placement_of(state, source_id).is_none() && is_known_source {
        let mut next = state.clone();
        next.placements_map_mut()
            .insert(source_id.to_string(), json!({"folderId": null}));
        return (next, true);
    }
    place_imported_source(state, source_id, file_path, make_folder)
}

// ─── the store ───────────────────────────────────────────────────────────────

/// `graph/source-organization.json` under the data dir. TS:
/// `SOURCE_ORGANIZATION_FILE` (`config.ts:83`).
#[derive(Debug, Clone)]
pub struct SourceOrganizationStore {
    graph: GraphStore,
}

impl SourceOrganizationStore {
    /// Organization state lives in the graph directory of `data_dir`;
    /// constructing the store shares the graph family's format stamp
    /// (and its legacy-ledger purge) with [`GraphStore`].
    pub fn new(data_dir: &Path) -> Self {
        Self {
            graph: GraphStore::new(data_dir),
        }
    }

    /// Share an existing graph store (one stamp, one directory).
    pub fn with_graph_store(graph: GraphStore) -> Self {
        Self { graph }
    }

    /// The shared graph store.
    pub fn graph_store(&self) -> &GraphStore {
        &self.graph
    }

    /// `<data>/graph/source-organization.json`.
    pub fn organization_file(&self) -> PathBuf {
        self.graph.graph_dir().join("source-organization.json")
    }

    /// Read the organization. Asserts the format stamp first; a missing
    /// file reads as the empty organization; any other failure —
    /// unreadable file, unparseable JSON, or a document
    /// [`parse_source_organization`] refuses — is an error, never a
    /// silent reset. TS: `sourceOrganizationStore.read`
    /// (`store/source-organization.ts:11-20`). (Corrupt JSON refuses
    /// with the generic invalid-data message; TS propagates the
    /// `JSON.parse` SyntaxError — the refusal is the same.)
    pub fn read(&self) -> Result<SourceOrganization, StoreError> {
        self.graph.assert_format()?;
        let file = self.organization_file();
        let bytes = match fs::read(&file) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(empty_source_organization());
            }
            Err(e) => return Err(StoreError::io(&file, e)),
        };
        let parsed = parse_ts_json(&String::from_utf8_lossy(&bytes))
            .map_err(|_| StoreError::InvalidSourceOrganization)?;
        parse_source_organization(&parsed)
    }

    /// Validate and persist the whole document: tab-indented JSON plus
    /// a trailing newline, atomic rename with no in-place fallback,
    /// leftover temps removed. The format stamp is asserted, the state
    /// re-validated, then ensured — invalid state is refused, never
    /// written over the file. TS: `sourceOrganizationStore.write`
    /// (`store/source-organization.ts:21-29`), minus the
    /// `sources-changed` emit (server layer). The write itself is
    /// serialized against the read-modify-write methods.
    pub fn write(&self, state: &SourceOrganization) -> Result<(), StoreError> {
        let _guard = lock();
        self.write_unlocked(state)
    }

    fn write_unlocked(&self, state: &SourceOrganization) -> Result<(), StoreError> {
        self.graph.assert_format()?;
        let valid = parse_source_organization(&state.to_value())?;
        let file = self.organization_file();
        create_parent(&file).map_err(|e| StoreError::io(&file, e))?;
        self.graph.ensure_format()?;
        let mut body = to_ts_json(&valid.to_value());
        body.push('\n');
        write_text_atomic(&file, &body, None, false).map_err(|e| StoreError::io(&file, e))?;
        remove_leftover_temps(&file);
        Ok(())
    }

    fn fresh_folder() -> NewFolder {
        NewFolder {
            id: format!("folder_{}", ids::uuid_v4()),
            created_at: ids::now_iso(),
        }
    }

    /// One locked read → apply → write cycle over a raw action object,
    /// mirroring the server's `change` for organization actions: the
    /// action is parsed (names trimmed), applied against the current
    /// document and persisted. Returns the new document and, for
    /// `create-folder`, the minted folder id. A `rename-source` here is
    /// the notes-placement branch only — the caller must route chat
    /// renames to the chat store first, as TS `change` does; the source
    /// must be listed in `source_ids` (existing and not missing).
    pub fn apply_action(
        &self,
        raw_action: &Value,
        source_ids: &[String],
    ) -> Result<(SourceOrganization, Option<String>), StoreError> {
        let _guard = lock();
        let action = parse_organization_action(raw_action)?;
        let state = self.read()?;
        // TS mints the fresh folder before applying, create or not.
        let fresh = Self::fresh_folder();
        if let OrganizationAction::RenameSource { id, name } = &action {
            if !source_ids.iter().any(|s| s == id) {
                return Err(action_err("Source no longer exists."));
            }
            let next = rename_source_placement(&state, id, name);
            self.write_unlocked(&next)?;
            return Ok((next, None));
        }
        let created_id = match &action {
            OrganizationAction::CreateFolder { .. } => Some(fresh.id.clone()),
            _ => None,
        };
        let next = apply_organization_action(&state, &action, source_ids, &fresh)?;
        self.write_unlocked(&next)?;
        Ok((next, created_id))
    }

    /// Create a folder (name trimmed, blank refused). Returns the new
    /// document and the created folder's id.
    pub fn create_folder(
        &self,
        name: &str,
        parent_id: Option<&str>,
    ) -> Result<(SourceOrganization, String), StoreError> {
        let raw = json!({
            "action": "create-folder",
            "name": name,
            "parentId": parent_id,
        });
        let (state, created) = self.apply_action(&raw, &[])?;
        let created = created.ok_or_else(|| action_err("Unknown source organization action."))?;
        Ok((state, created))
    }

    /// Rename a folder (name trimmed, blank refused).
    pub fn rename_folder(&self, id: &str, name: &str) -> Result<SourceOrganization, StoreError> {
        let raw = json!({"action": "rename-folder", "id": id, "name": name});
        Ok(self.apply_action(&raw, &[])?.0)
    }

    /// Move a folder under a new parent (`None` = root); cycles refuse.
    pub fn move_folder(
        &self,
        id: &str,
        parent_id: Option<&str>,
    ) -> Result<SourceOrganization, StoreError> {
        let raw = json!({
            "action": "move",
            "kind": "folder",
            "id": id,
            "parentId": parent_id,
        });
        Ok(self.apply_action(&raw, &[])?.0)
    }

    /// Delete an empty folder; a non-empty one refuses (move its
    /// entries out first). `source_ids` is the directory's source set.
    pub fn delete_folder(
        &self,
        id: &str,
        source_ids: &[String],
    ) -> Result<SourceOrganization, StoreError> {
        let raw = json!({"action": "delete-folder", "id": id});
        Ok(self.apply_action(&raw, source_ids)?.0)
    }

    /// Assign a source to a folder (`None` = root), preserving any
    /// placement name/extras. The source must be listed in `source_ids`.
    pub fn move_source(
        &self,
        id: &str,
        parent_id: Option<&str>,
        source_ids: &[String],
    ) -> Result<SourceOrganization, StoreError> {
        let raw = json!({
            "action": "move",
            "kind": "source",
            "id": id,
            "parentId": parent_id,
        });
        Ok(self.apply_action(&raw, source_ids)?.0)
    }

    /// Set an imported file's display name, keeping its folder
    /// placement. (Chat renames belong to the chat store; the caller
    /// has verified the source exists and is a notes source, as the
    /// server's directory check does. The name is trimmed and a blank
    /// one refused, via the action parser.)
    pub fn rename_source_placement(
        &self,
        id: &str,
        name: &str,
    ) -> Result<SourceOrganization, StoreError> {
        let _guard = lock();
        let raw = json!({"action": "rename-source", "id": id, "name": name});
        let action = parse_organization_action(&raw)?;
        let OrganizationAction::RenameSource { id, name } = action else {
            return Err(action_err("Unknown source organization action."));
        };
        let state = self.read()?;
        let next = rename_source_placement(&state, &id, &name);
        self.write_unlocked(&next)?;
        Ok(next)
    }

    /// Admission-time import registration (the `onAdmitted` target):
    /// mints the `src_` id from `file_path`, keeps a legacy known
    /// source at root, otherwise builds/reuses the folder chain for the
    /// path's directories. Writes only when the document changed.
    /// Returns whether it wrote. TS: `sourceDirectory.registerImport`
    /// (`server/source-organization.ts:56-68`).
    pub fn register_imported_source(
        &self,
        graph: &GraphStore,
        file_path: &str,
    ) -> Result<bool, StoreError> {
        let _guard = lock();
        let state = self.read()?;
        let source_id = notes_source_id(file_path);
        let is_known_source = graph
            .read_sources()?
            .iter()
            .any(|source| source.id == source_id);
        let mut make_folder = || Self::fresh_folder();
        let (next, changed) = register_import_placement(
            &state,
            &source_id,
            file_path,
            is_known_source,
            &mut make_folder,
        );
        if changed {
            self.write_unlocked(&next)?;
        }
        Ok(changed)
    }
}
