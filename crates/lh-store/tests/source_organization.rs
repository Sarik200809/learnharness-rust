//! Source organization store + pure operations.
//! parity: learnharness/tests/source-organization.test.ts (all 9 cases),
//! learnharness/src/store/source-organization.ts,
//! learnharness/src/core/source-organization.ts,
//! learnharness/src/server/source-organization.ts (registerImport) —
//! spec 04 §2.17. Store-level cases are constructed from the TS store
//! semantics (there is no TS store test file for the file itself).

use std::fs;
use std::path::Path;
use std::sync::Arc;

use lh_core::graph::NotesSource;
use lh_core::notes_limits::notes_source_id;
use lh_store::source_organization::{
    apply_organization_action, can_move_folder, chain_source_directory, empty_source_organization,
    folder_is_empty, parse_organization_action, parse_source_organization, place_imported_source,
    placement_of, rename_source_placement, source_file_label, NewFolder, OrganizationAction,
    SourceDirectory, SourceEntry, SourceEntryKind, SourceOrganization,
};
use lh_store::{to_ts_json_compact, GraphStore, SourceOrganizationStore};
use serde_json::{json, Value};

/// Mirrors the TS test harness: a minting sequence + parse-then-apply.
struct Harness {
    sequence: u32,
}

impl Harness {
    fn new() -> Self {
        Self { sequence: 0 }
    }
    fn fresh(&mut self) -> NewFolder {
        self.sequence += 1;
        NewFolder {
            id: format!("folder_{}", self.sequence),
            created_at: "2026-10-30T00:00:00Z".to_string(),
        }
    }
    fn apply(
        &mut self,
        state: &SourceOrganization,
        raw: Value,
        ids: &[&str],
    ) -> SourceOrganization {
        let action = parse_organization_action(&raw).unwrap();
        assert!(!matches!(action, OrganizationAction::RenameSource { .. }));
        let fresh = self.fresh();
        let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
        apply_organization_action(state, &action, &ids, &fresh).unwrap()
    }
    fn apply_err(&mut self, state: &SourceOrganization, raw: Value, ids: &[&str]) -> String {
        let action = parse_organization_action(&raw).unwrap();
        let fresh = self.fresh();
        let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
        apply_organization_action(state, &action, &ids, &fresh)
            .unwrap_err()
            .to_string()
    }
    fn place(&mut self, state: &SourceOrganization, id: &str, path: &str) -> SourceOrganization {
        let mut make_folder = || self.fresh();
        let (next, _changed) = place_imported_source(state, id, path, &mut make_folder);
        next
    }
}

fn import_paths(state: &SourceOrganization) -> Vec<Option<String>> {
    state
        .folders()
        .iter()
        .map(|f| f.import_path.clone())
        .collect()
}

// parity: source-organization.test.ts:14-16
#[test]
fn labels_remove_only_final_extension() {
    for (path, label) in [
        ("notes/09_chapter3normal.md", "09_chapter3normal"),
        ("My_Notes.v2.pdf", "My_Notes.v2"),
        ("x/a-b.txt", "a-b"),
        (".hidden", ".hidden"),
        ("README", "README"),
    ] {
        assert_eq!(source_file_label(path), label, "{path}");
    }
}

// parity: source-organization.test.ts:18-31
#[test]
fn chains_projection_hides_only_practice() {
    let mut harness = Harness::new();
    let state = harness.place(&empty_source_organization(), "practice", "A/practice.md");
    let entry = |id: &str, kind: SourceEntryKind, chat_kind: Option<&str>| SourceEntry {
        id: id.to_string(),
        kind,
        chat_kind: chat_kind.map(str::to_string),
        label: Some("L".to_string()),
        created_at: Some("now".to_string()),
        file_path: None,
    };
    let sources = vec![
        entry("practice", SourceEntryKind::Chat, Some("practice")),
        entry("teach", SourceEntryKind::Chat, Some("teach")),
        entry("legacy", SourceEntryKind::Chat, None),
        entry("notes", SourceEntryKind::Notes, None),
    ];
    let directory = SourceDirectory {
        organization: state.clone(),
        sources: sources.clone(),
    };
    let view = chain_source_directory(&directory);
    let visible: Vec<&str> = view.sources.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(visible, ["teach", "legacy", "notes"]);
    assert_eq!(view.organization, state);
    assert_eq!(directory.organization, state);
    assert_eq!(directory.sources.len(), 4);
    let all_ids: Vec<String> = sources.iter().map(|s| s.id.clone()).collect();
    assert!(!folder_is_empty(
        &view.organization,
        &state.folders()[0].id,
        &all_ids
    ));
}

// parity: source-organization.test.ts:33-40
#[test]
fn folder_import_builds_only_needed_ancestors() {
    let mut harness = Harness::new();
    let mut state = harness.place(&empty_source_organization(), "s1", "Course/Week 1/notes.md");
    state = harness.place(&state, "s2", "Course/Week 2/notes.md");
    assert_eq!(
        import_paths(&state),
        [
            Some("Course".to_string()),
            Some("Course/Week 1".to_string()),
            Some("Course/Week 2".to_string())
        ]
    );
    assert_ne!(
        placement_of(&state, "s1").unwrap().folder_id,
        placement_of(&state, "s2").unwrap().folder_id
    );
    let folders = state.folders();
    assert_eq!(folders[1].parent_id, Some(folders[0].id.clone()));
    assert_eq!(parse_source_organization(&state.to_value()).unwrap(), state);
}

// parity: source-organization.test.ts:42-55
#[test]
fn renames_moves_preserve_associations_and_reimport() {
    let mut harness = Harness::new();
    let mut state = harness.place(&empty_source_organization(), "s1", "Course/Sub/a.md");
    let root = state.folders()[0].id.clone();
    let sub = state.folders()[1].id.clone();
    state = harness.apply(
        &state,
        json!({"action": "rename-folder", "id": sub, "name": "Renamed"}),
        &["s1", "s2"],
    );
    state = harness.apply(
        &state,
        json!({"action": "move", "kind": "folder", "id": sub, "parentId": null}),
        &["s1", "s2"],
    );
    state = harness.apply(
        &state,
        json!({"action": "move", "kind": "source", "id": "s1", "parentId": root}),
        &["s1", "s2"],
    );
    // TS test sets placements.s1.name directly, then re-imports.
    state = rename_source_placement(&state, "s1", "My title");
    let mut make_folder = || harness.fresh();
    let (same, changed) = place_imported_source(&state, "s1", "Course/Sub/a.md", &mut make_folder);
    assert!(!changed);
    assert_eq!(same, state);
    drop(make_folder);
    let state = harness.place(&state, "s2", "Course/Sub/b.md");
    let s2 = placement_of(&state, "s2").unwrap();
    assert_eq!(s2.folder_id.as_deref(), Some(sub.as_str()));
    let s1 = placement_of(&state, "s1").unwrap();
    assert_eq!(s1.folder_id.as_deref(), Some(root.as_str()));
    assert_eq!(s1.name.as_deref(), Some("My title"));
    let moved = state.folder(&sub).unwrap();
    assert_eq!(moved.name, "Renamed");
    assert_eq!(moved.parent_id, None);
}

// parity: source-organization.test.ts:57-65
#[test]
fn reusing_moved_subtree_does_not_recreate_deleted_ancestors() {
    let mut harness = Harness::new();
    let mut state = harness.place(&empty_source_organization(), "s1", "Course/Sub/a.md");
    let root = state.folders()[0].id.clone();
    let sub = state.folders()[1].id.clone();
    state = harness.apply(
        &state,
        json!({"action": "move", "kind": "folder", "id": sub, "parentId": null}),
        &["s1", "s2"],
    );
    state = harness.apply(
        &state,
        json!({"action": "delete-folder", "id": root}),
        &["s1", "s2"],
    );
    let state = harness.place(&state, "s2", "Course/Sub/b.md");
    assert_eq!(state.folders().len(), 1);
    assert_eq!(
        placement_of(&state, "s2").unwrap().folder_id.as_deref(),
        Some(sub.as_str())
    );
}

// parity: source-organization.test.ts:67-76
#[test]
fn cycles_and_missing_parents_refused() {
    let mut harness = Harness::new();
    let mut state = harness.place(&empty_source_organization(), "s1", "A/B/C/a.md");
    let ids: Vec<String> = state.folders().iter().map(|f| f.id.clone()).collect();
    let (a, b, c) = (ids[0].as_str(), ids[1].as_str(), ids[2].as_str());
    assert!(!can_move_folder(&state, a, Some(c)));
    assert!(!can_move_folder(&state, a, Some(a)));
    assert!(can_move_folder(&state, c, Some(a)));
    let err = harness.apply_err(
        &state,
        json!({"action": "move", "kind": "folder", "id": a, "parentId": c}),
        &["s1", "s2"],
    );
    assert!(err.contains("descendants"), "{err}");
    let err = harness.apply_err(
        &state,
        json!({"action": "move", "kind": "source", "id": "s1", "parentId": "missing"}),
        &["s1", "s2"],
    );
    assert!(err.contains("no longer exists"), "{err}");
    state = harness.apply(
        &state,
        json!({"action": "move", "kind": "source", "id": "s1", "parentId": b}),
        &["s1", "s2"],
    );
    let placement_ids: Vec<String> = state
        .placements()
        .iter()
        .map(|(id, _)| id.clone())
        .collect();
    assert_eq!(placement_ids, ["s1"]);
}

// parity: source-organization.test.ts:78-88
#[test]
fn only_structurally_empty_folders_can_be_removed() {
    let mut harness = Harness::new();
    let mut state = harness.place(&empty_source_organization(), "s1", "A/B/a.md");
    let a = state.folders()[0].id.clone();
    let b = state.folders()[1].id.clone();
    assert!(!folder_is_empty(&state, &b, &["s1".to_string()]));
    for target in [&b, &a] {
        let err = harness.apply_err(
            &state,
            json!({"action": "delete-folder", "id": target}),
            &["s1", "s2"],
        );
        assert!(err.contains("Only empty"), "{err}");
    }
    state = harness.apply(
        &state,
        json!({"action": "move", "kind": "source", "id": "s1", "parentId": null}),
        &["s1", "s2"],
    );
    state = harness.apply(
        &state,
        json!({"action": "delete-folder", "id": b}),
        &["s1", "s2"],
    );
    assert_eq!(state.folders().len(), 1);
    assert_eq!(placement_of(&state, "s1").unwrap().folder_id, None);
}

// parity: source-organization.test.ts:90-93
#[test]
fn action_validation_shapes_and_trimming() {
    for raw in [
        json!(null),
        json!([]),
        json!({}),
        json!({"action": "create-folder", "name": "", "parentId": null}),
        json!({"action": "create-folder", "name": "x"}),
        json!({"action": "move", "kind": "node", "id": "x", "parentId": null}),
        json!({"action": "rename-source", "id": "x", "name": 4}),
    ] {
        assert!(parse_organization_action(&raw).is_err(), "{raw}");
    }
    // Exact TS messages (core/source-organization.ts:93-106).
    assert_eq!(
        parse_organization_action(&json!(null))
            .unwrap_err()
            .to_string(),
        "Invalid source organization action."
    );
    assert_eq!(
        parse_organization_action(&json!([]))
            .unwrap_err()
            .to_string(),
        "Unknown source organization action."
    );
    assert_eq!(
        parse_organization_action(&json!({"action": "create-folder", "name": "x"}))
            .unwrap_err()
            .to_string(),
        "Invalid parent folder."
    );
    assert_eq!(
        parse_organization_action(
            &json!({"action": "move", "kind": "node", "id": "x", "parentId": null})
        )
        .unwrap_err()
        .to_string(),
        "Invalid move kind."
    );
    assert_eq!(
        parse_organization_action(
            &json!({"action": "rename-source", "id": "s1", "name": "  New name  "})
        )
        .unwrap(),
        OrganizationAction::RenameSource {
            id: "s1".to_string(),
            name: "New name".to_string()
        }
    );
}

// parity: source-organization.test.ts:95-97
#[test]
fn corrupt_or_newer_organization_refuses() {
    let message = "Could not read source organization. Its data is invalid or newer than this app.";
    for raw in [
        json!({"version": 2, "folders": [], "placements": {}}),
        json!({"version": 1, "folders": [{"id": "a", "name": "A", "parentId": "a", "createdAt": "x"}], "placements": {}}),
        json!({"version": 1, "folders": [], "placements": {"s": {"folderId": "gone"}}}),
        json!({"version": 1, "folders": [{"id": "a", "name": "  ", "parentId": null, "createdAt": "x"}], "placements": {}}),
        json!({"version": 1, "folders": [{"id": "a", "name": "A", "parentId": "", "createdAt": "x"}], "placements": {}}),
        json!({"version": 1, "folders": [], "placements": {"s": {"folderId": null, "name": " "}}}),
        json!([1, 2, 3]),
    ] {
        assert_eq!(
            parse_source_organization(&raw).unwrap_err().to_string(),
            message,
            "{raw}"
        );
    }
}

// Spread semantics (core:120, server:41): an existing placement's key
// order and extras survive a move; a rename keeps folderId first.
#[test]
fn placement_spreads_preserve_keys_and_extras() {
    let mut harness = Harness::new();
    let state = harness.place(&empty_source_organization(), "s1", "A/B/a.md");
    let sub = state.folders()[1].id.clone();
    let renamed = rename_source_placement(&state, "s1", "My title");
    let raw = renamed.0["placements"]["s1"].clone();
    assert_eq!(
        to_ts_json_compact(&raw),
        format!(r#"{{"folderId":"{sub}","name":"My title"}}"#)
    );
    let moved = harness.apply(
        &renamed,
        json!({"action": "move", "kind": "source", "id": "s1", "parentId": null}),
        &["s1"],
    );
    let raw = moved.0["placements"]["s1"].clone();
    assert_eq!(
        to_ts_json_compact(&raw),
        r#"{"folderId":null,"name":"My title"}"#
    );
}

// ─── store file behavior (constructed from TS store semantics) ──────────────

fn write_file(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

// parity: store/source-organization.ts:11-20 — missing file reads as
// empty and reads never write (no org file, no format stamp).
#[test]
fn read_missing_file_is_empty_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let store = SourceOrganizationStore::new(dir.path());
    assert_eq!(store.read().unwrap(), empty_source_organization());
    let org_file = dir.path().join("graph/source-organization.json");
    assert!(!org_file.exists());
    assert!(!dir.path().join("graph/format.json").exists());
}

// parity: store/source-organization.ts:21-29 — tab-indented JSON plus
// trailing newline; the write ensures the format stamp; bytes are the
// TS `JSON.stringify(valid, null, "\t") + "\n"` output.
#[test]
fn write_bytes_and_format_stamp() {
    let dir = tempfile::tempdir().unwrap();
    let store = SourceOrganizationStore::new(dir.path());
    store.write(&empty_source_organization()).unwrap();
    let org_file = dir.path().join("graph/source-organization.json");
    assert_eq!(
        fs::read_to_string(&org_file).unwrap(),
        "{\n\t\"version\": 1,\n\t\"folders\": [],\n\t\"placements\": {}\n}\n"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("graph/format.json")).unwrap(),
        "{\n\t\"version\": 1\n}\n"
    );
    assert_eq!(store.read().unwrap(), empty_source_organization());
}

// parity: core:153 (placeImportedSource folder literal) through the
// store write — folder keys are id, createdAt, name, parentId, importPath.
#[test]
fn written_folder_key_order_matches_ts_creation_literal() {
    let dir = tempfile::tempdir().unwrap();
    let store = SourceOrganizationStore::new(dir.path());
    let mut harness = Harness::new();
    let state = harness.place(&empty_source_organization(), "s1", "Course/notes.md");
    store.write(&state).unwrap();
    let text = fs::read_to_string(store.organization_file()).unwrap();
    let expected = concat!(
        "{\n",
        "\t\"version\": 1,\n",
        "\t\"folders\": [\n",
        "\t\t{\n",
        "\t\t\t\"id\": \"folder_1\",\n",
        "\t\t\t\"createdAt\": \"2026-10-30T00:00:00Z\",\n",
        "\t\t\t\"name\": \"Course\",\n",
        "\t\t\t\"parentId\": null,\n",
        "\t\t\t\"importPath\": \"Course\"\n",
        "\t\t}\n",
        "\t],\n",
        "\t\"placements\": {\n",
        "\t\t\"s1\": {\n",
        "\t\t\t\"folderId\": \"folder_1\"\n",
        "\t\t}\n",
        "\t}\n",
        "}\n",
    );
    assert_eq!(text, expected);
}

// Unknown keys at every level survive read → write in place (TS
// parse returns the input object; the store rewrites it whole).
#[test]
fn unknown_fields_survive_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let store = SourceOrganizationStore::new(dir.path());
    write_file(
        &store.organization_file(),
        r#"{"version":1,"folders":[{"id":"f1","name":"A","parentId":null,"createdAt":"t","futureFolderKey":{"x":1}}],"placements":{"s1":{"folderId":"f1","futurePlacementKey":true}},"futureTopKey":[1,2]}"#,
    );
    let state = store.read().unwrap();
    let folder = state.folder("f1").unwrap();
    assert_eq!(folder.extra["futureFolderKey"], json!({"x": 1}));
    let placement = placement_of(&state, "s1").unwrap();
    assert_eq!(placement.extra["futurePlacementKey"], json!(true));
    assert_eq!(state.0["futureTopKey"], json!([1, 2]));
    store.write(&state).unwrap();
    let text = fs::read_to_string(store.organization_file()).unwrap();
    // Original key order is the file's own, extras included.
    let pos = |needle: &str| text.find(needle).unwrap();
    assert!(pos("\"id\"") < pos("\"name\""));
    assert!(pos("\"name\"") < pos("\"parentId\""));
    assert!(pos("\"createdAt\"") < pos("\"futureFolderKey\""));
    assert!(pos("\"futurePlacementKey\"") < pos("\"futureTopKey\""));
    assert_eq!(store.read().unwrap(), state);
}

// parity: spec 04 §2.17 — corrupt data refuses instead of resetting,
// and read-modify-write paths never overwrite it. (A direct write of a
// valid state does overwrite, exactly as the TS store would; the
// server's read-first flows are what protect the data.)
#[test]
fn corrupt_file_refuses_without_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let store = SourceOrganizationStore::new(dir.path());
    let file = store.organization_file();
    write_file(&file, "{not json");
    let message = "Could not read source organization. Its data is invalid or newer than this app.";
    assert_eq!(store.read().unwrap_err().to_string(), message);
    assert_eq!(
        store
            .apply_action(
                &json!({"action": "create-folder", "name": "X", "parentId": null}),
                &[]
            )
            .unwrap_err()
            .to_string(),
        message
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "{not json");

    // A structurally invalid (but parseable) document refuses the same.
    write_file(&file, r#"{"version":2,"folders":[],"placements":{}}"#);
    assert_eq!(store.read().unwrap_err().to_string(), message);
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        r#"{"version":2,"folders":[],"placements":{}}"#
    );
}

// parity: store write re-validates the incoming state and refuses
// invalid state before touching disk (store:23).
#[test]
fn write_refuses_invalid_state() {
    let dir = tempfile::tempdir().unwrap();
    let store = SourceOrganizationStore::new(dir.path());
    let bad = SourceOrganization(
        json!({"version": 1, "folders": [], "placements": {"s": {"folderId": "gone"}}})
            .as_object()
            .unwrap()
            .clone(),
    );
    let err = store.write(&bad).unwrap_err();
    assert_eq!(
        err.to_string(),
        "Could not read source organization. Its data is invalid or newer than this app."
    );
    assert!(!store.organization_file().exists());
    assert!(!dir.path().join("graph/format.json").exists());
}

// parity: graph-format stamp — a newer stamp refuses reads and writes
// with the exact TS message (store:12,22 assert before anything).
#[test]
fn newer_format_stamp_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let store = SourceOrganizationStore::new(dir.path());
    write_file(
        &dir.path().join("graph/format.json"),
        "{\n\t\"version\": 2\n}\n",
    );
    let expected =
        "Graph data is stamped with format version 2, but this build understands only 1. \
        The app is older than its data — upgrade the app before touching the knowledge map.";
    assert_eq!(store.read().unwrap_err().to_string(), expected);
    assert_eq!(
        store
            .write(&empty_source_organization())
            .unwrap_err()
            .to_string(),
        expected
    );
    assert!(!store.organization_file().exists());
}

// parity: store:27 — leftover atomic-write temps are removed on write.
#[test]
fn write_removes_leftover_temps() {
    let dir = tempfile::tempdir().unwrap();
    let store = SourceOrganizationStore::new(dir.path());
    let leftover = dir
        .path()
        .join("graph/source-organization.json.tmp-deadbeef");
    write_file(&leftover, "old");
    store.write(&empty_source_organization()).unwrap();
    assert!(!leftover.exists());
    assert!(store.organization_file().exists());
}

// Store CRUD round trips through apply_action (server change semantics).
#[test]
fn store_folder_crud() {
    let dir = tempfile::tempdir().unwrap();
    let store = SourceOrganizationStore::new(dir.path());

    let (state, courses) = store.create_folder("  Courses  ", None).unwrap();
    assert!(courses.starts_with("folder_"), "{courses}");
    assert_eq!(state.folder(&courses).unwrap().name, "Courses");

    let (_state, week) = store.create_folder("Week 1", Some(&courses)).unwrap();
    let state = store.rename_folder(&week, "  Renamed  ").unwrap();
    assert_eq!(state.folder(&week).unwrap().name, "Renamed");
    let state = store.move_folder(&week, None).unwrap();
    assert_eq!(state.folder(&week).unwrap().parent_id, None);

    // Cycle refusal message (core:127): a folder cannot move under
    // its own child.
    let (_state, child) = store.create_folder("Child", Some(&courses)).unwrap();
    let err = store.move_folder(&courses, Some(&child)).unwrap_err();
    assert_eq!(
        err.to_string(),
        "A folder cannot be moved into itself or its descendants."
    );

    // Blank names and missing parents refuse with the parse/apply texts.
    assert_eq!(
        store.create_folder("   ", None).unwrap_err().to_string(),
        "Name must be a non-empty string."
    );
    assert_eq!(
        store
            .create_folder("X", Some("missing"))
            .unwrap_err()
            .to_string(),
        "Parent folder no longer exists."
    );
    assert_eq!(
        store.rename_folder("missing", "X").unwrap_err().to_string(),
        "Folder no longer exists."
    );

    // Source assignment + notes rename keep each other's fields.
    let dir_ids = vec!["s1".to_string()];
    let state = store.move_source("s1", Some(&courses), &dir_ids).unwrap();
    assert_eq!(
        placement_of(&state, "s1").unwrap().folder_id.as_deref(),
        Some(courses.as_str())
    );
    assert_eq!(
        store
            .move_source("ghost", None, &dir_ids)
            .unwrap_err()
            .to_string(),
        "Source no longer exists."
    );
    let state = store.rename_source_placement("s1", "  My title  ").unwrap();
    let placement = placement_of(&state, "s1").unwrap();
    assert_eq!(placement.folder_id.as_deref(), Some(courses.as_str()));
    assert_eq!(placement.name.as_deref(), Some("My title"));

    // Non-empty folder refuses deletion; emptied, it deletes.
    assert_eq!(
        store
            .delete_folder(&courses, &dir_ids)
            .unwrap_err()
            .to_string(),
        "Only empty folders can be removed. Move their entries out first."
    );
    store.move_source("s1", None, &dir_ids).unwrap();
    // Child folder still sits under courses; delete it first (empty).
    store.delete_folder(&child, &dir_ids).unwrap();
    let state = store.delete_folder(&courses, &dir_ids).unwrap();
    assert!(state.folder(&courses).is_none());
    assert_eq!(placement_of(&state, "s1").unwrap().folder_id, None);
}

// parity: server registerImport (server/source-organization.ts:56-68)
// at the onAdmitted seam: fresh path builds folders; re-import is a
// no-write; a legacy known source is pinned to root with no folders.
#[test]
fn register_imported_source_flows() {
    let dir = tempfile::tempdir().unwrap();
    let graph = GraphStore::new(dir.path());
    let store = SourceOrganizationStore::with_graph_store(graph.clone());

    let path = "Course/Week 1/notes.md";
    assert!(store.register_imported_source(&graph, path).unwrap());
    let state = store.read().unwrap();
    assert_eq!(
        import_paths(&state),
        [
            Some("Course".to_string()),
            Some("Course/Week 1".to_string())
        ]
    );
    let source_id = notes_source_id(path);
    let week = state.folders()[1].id.clone();
    assert_eq!(
        placement_of(&state, &source_id)
            .unwrap()
            .folder_id
            .as_deref(),
        Some(week.as_str())
    );
    // Idempotent: a second admission writes nothing.
    assert!(!store.register_imported_source(&graph, path).unwrap());
    assert_eq!(store.read().unwrap(), state);

    // Existing placement wins over the folder rebuild.
    store
        .move_source(&source_id, None, std::slice::from_ref(&source_id))
        .unwrap();
    store
        .rename_source_placement(&source_id, "My title")
        .unwrap();
    assert!(!store.register_imported_source(&graph, path).unwrap());
    let placement = placement_of(&store.read().unwrap(), &source_id).unwrap();
    assert_eq!(placement.folder_id, None);
    assert_eq!(placement.name.as_deref(), Some("My title"));
}

#[test]
fn register_imported_source_legacy_known_source_stays_at_root() {
    let dir = tempfile::tempdir().unwrap();
    let graph = GraphStore::new(dir.path());
    let store = SourceOrganizationStore::with_graph_store(graph.clone());
    let path = "Legacy/Old/notes.md";
    let source_id = notes_source_id(path);
    graph
        .upsert_source(&NotesSource {
            id: source_id.clone(),
            file_path: path.to_string(),
            imported_at: "2026-10-30T00:00:00Z".to_string(),
            ..Default::default()
        })
        .unwrap();
    assert!(store.register_imported_source(&graph, path).unwrap());
    let state = store.read().unwrap();
    assert!(state.folders().is_empty());
    assert_eq!(placement_of(&state, &source_id).unwrap().folder_id, None);
    assert!(!store.register_imported_source(&graph, path).unwrap());
}

// Concurrent read-modify-writes serialize (the WRITE_LOCK): four
// threads creating folders must not lose each other's edits.
#[test]
fn concurrent_creates_do_not_lose_edits() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(SourceOrganizationStore::new(dir.path()));
    std::thread::scope(|scope| {
        for i in 0..4 {
            let store = Arc::clone(&store);
            scope.spawn(move || {
                store.create_folder(&format!("F{i}"), None).unwrap();
            });
        }
    });
    let mut names: Vec<String> = store
        .read()
        .unwrap()
        .folders()
        .iter()
        .map(|f| f.name.clone())
        .collect();
    names.sort();
    assert_eq!(names, ["F0", "F1", "F2", "F3"]);
}

// The empty document's compact shape pins version/folders/placements
// key order for the typed writers that build on it.
#[test]
fn empty_document_shape() {
    let empty = empty_source_organization();
    assert_eq!(
        to_ts_json_compact(&empty.to_value()),
        r#"{"version":1,"folders":[],"placements":{}}"#
    );
}
