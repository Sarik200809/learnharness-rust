//! The notes import door end to end: text/PDF files → claim →
//! prepare → readiness → placement + source upsert → chunked
//! extract/audit/merge (notes prompts, stray `messageId` stripped,
//! `sessions.jsonl` checkpoint stamped `foldedAt = importedAt`,
//! per-chunk source usage), per-file refusals, busy/abort outcomes,
//! and the source-directory read merge. Parity:
//! learnharness/src/agent/subagents/extraction.ts:1465-1673
//! (chunkNotes/runNotesExtraction/importNotes),
//! app/api/graph/import/route.ts (per-file outcomes, PDF notices),
//! src/server/source-organization.ts:15-28 (directory read).
//! Spec 04 §2.11/§2.16/§2.17. Temp data dirs + faux queues only
//! (`extractor`/`auditor` queue keys, the same keys the chat door
//! uses — notes stages resolve through the same cheap slot, TS
//! ROLE_SLOT); no network, no real keys.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lh_core::chat::ChatRecord;
use lh_core::graph::{IdentityLink, ProvenancePoint, SessionFindings};
use lh_core::ids::now_iso;
use lh_core::notes_limits::{
    notes_source_id, pdf_import_notice, MAX_IMPORT_BYTES, NOT_PLAIN_TEXT_MESSAGE,
    PDF_OCR_UNSUPPORTED_MESSAGE, TOO_BIG_MESSAGE, UNSAFE_IMPORT_PATH_MESSAGE,
    UNSUPPORTED_TYPE_MESSAGE,
};
use lh_pi_client::SidecarConfig;
use lh_pi_protocol::{FauxScript, FauxStep};
use lh_server::extraction::{AuditorError, ImportOutcome, ImportedFile, NotesImportError};
use lh_server::*;
use serde_json::{json, Value};

fn step(content: Vec<Value>) -> FauxStep {
    FauxStep {
        content,
        ..Default::default()
    }
}

fn tool_call(id: &str, name: &str, args: Value) -> Value {
    json!({"type": "toolCall", "id": id, "name": name, "arguments": args})
}

fn submit_step(call_id: &str, propositions: Value, chains: Value) -> FauxStep {
    step(vec![tool_call(
        call_id,
        "submit_findings",
        json!({"propositions": propositions, "chains": chains}),
    )])
}

/// A notes-door proposition: no `messageId` on the wire (the notes
/// schema has none). `stray` adds one to prove the fill strips it.
fn prop(id: &str, name: &str, statement: &str, stray_message_id: Option<&str>) -> Value {
    let mut p = json!({"id": id, "name": name, "statement": statement});
    if let Some(mid) = stray_message_id {
        p["messageId"] = json!(mid);
    }
    p
}

fn review_script(call_id: &str) -> FauxScript {
    FauxScript {
        steps: vec![step(vec![tool_call(
            call_id,
            "submit_review",
            json!({"links": []}),
        )])],
    }
}

fn extractor_script(call_id: &str, propositions: Value) -> FauxScript {
    FauxScript {
        steps: vec![submit_step(call_id, propositions, json!([]))],
    }
}

async fn app_with(
    job_scripts: Vec<(&str, Vec<FauxScript>)>,
    prepare_stages: Option<PrepareStages>,
    settings_json: Option<&str>,
    configure_cheap: bool,
) -> (App, tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let mut settings: Value = settings_json
        .map(|s| serde_json::from_str(s).expect("settings json"))
        .unwrap_or_else(|| json!({"version": 1}));
    if configure_cheap && settings["models"]["cheap"].is_null() {
        settings["models"]["cheap"] = json!({"model": {"provider": "faux", "id": "faux"}});
    }
    std::fs::write(
        data_dir.join("settings.json"),
        serde_json::to_string(&settings).unwrap(),
    )
    .unwrap();
    let mut map: HashMap<String, VecDeque<FauxScript>> = HashMap::new();
    for (kind, scripts) in job_scripts {
        map.insert(kind.to_string(), VecDeque::from(scripts));
    }
    let config = AppConfig {
        data_dir: data_dir.clone(),
        auth_file: dir.path().join("auth.json"),
        sidecar: SidecarConfig::discover(),
        faux_scripts: Some(Arc::new(Mutex::new(VecDeque::new()))),
        job_faux_scripts: Some(Arc::new(Mutex::new(map))),
        enable_compaction: true,
        enable_extraction: true,
        prepare_stages,
    };
    (App::start(config).await.expect("start"), dir, data_dir)
}

fn graph(data_dir: &Path) -> lh_store::GraphStore {
    lh_store::GraphStore::new(data_dir)
}

fn source_org(data_dir: &Path) -> lh_store::SourceOrganizationStore {
    lh_store::SourceOrganizationStore::new(data_dir)
}

async fn wait_until<F: Fn() -> bool>(what: &str, pred: F) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while std::time::Instant::now() < deadline {
        if pred() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

fn file(path: &str, bytes: Vec<u8>) -> ImportedFile {
    ImportedFile {
        path: path.to_string(),
        bytes,
    }
}

fn fixture_bytes(name: &str) -> Vec<u8> {
    let path = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../learnharness/tests/fixtures/"
    ))
    .join(name);
    std::fs::read(&path).expect("oracle fixture readable (read-only)")
}

// parity: extraction.ts:1634-1673 (admission order + upsert),
// :295-310 (fillNotesFindings strips a stray messageId), :1540-1585
// (per-chunk merge + checkpoint foldedAt=importedAt), :1185-1208
// (usage to the source log), source-organization.ts:56-68
// (registerImport folders). Spec 04 §2.11.
#[tokio::test]
async fn text_file_imports_end_to_end() {
    let (app, _dir, data_dir) = app_with(
        vec![
            (
                "extractor",
                vec![extractor_script(
                    "c1",
                    json!([prop(
                        "p1",
                        "Alpha",
                        "Alpha is the foundation.",
                        Some("stray-passage-id"),
                    )]),
                )],
            ),
            ("auditor", vec![review_script("r1")]),
        ],
        None,
        None,
        true,
    )
    .await;

    let path = "study/alpha.md";
    let results = app
        .import_notes(vec![file(
            path,
            b"# Alpha\nAlpha is the foundation of everything here.\n".to_vec(),
        )])
        .await
        .expect("batch ok");
    assert_eq!(results.len(), 1);
    let r = &results[0];
    assert_eq!(r.request_index, 0);
    assert_eq!(r.file_path, path);
    assert_eq!(r.outcome, ImportOutcome::Completed);
    assert!(r.ok);
    assert_eq!(r.stats.as_ref().expect("stats").nodes, 1);
    assert_eq!(r.error, None);
    assert_eq!(r.notice, None);

    let src_id = notes_source_id(path);
    assert!(src_id.starts_with("src_"));
    let store = graph(&data_dir);
    let sources = store.read_sources().unwrap();
    assert_eq!(sources.len(), 1);
    let source = &sources[0];
    assert_eq!(source.id, src_id);
    assert_eq!(source.file_path, path);
    assert!(!source.imported_at.is_empty());
    let extractions = source.extractions.as_ref().expect("usage log");
    assert_eq!(extractions.len(), 1, "one chunk job billed");
    assert!(extractions[0].started_at > 0);
    assert!(extractions[0].stats.is_some());

    // Register-import placement: one folder for the directory segment,
    // placement pointing the source into it.
    let org = source_org(&data_dir).read().unwrap();
    let folders = org.folders();
    assert_eq!(folders.len(), 1);
    assert_eq!(folders[0].name, "study");
    let placement = org.placement_of(&src_id).expect("placement");
    assert_eq!(placement.folder_id.as_deref(), Some(folders[0].id.as_str()));

    // Nodes carry source provenance; the stray messageId was stripped
    // at the fill seam (notes provenance stays chat-level).
    let nodes = store.read_nodes().unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].name, "Alpha");
    assert_eq!(nodes[0].provenance[0].chat_id, src_id);
    assert_eq!(
        nodes[0].provenance[0].message_id, "",
        "stray messageId stripped by fill_notes_findings"
    );

    // Whole-file checkpoint stamped with importedAt, not merge time.
    let checkpoints: Vec<_> = store
        .read_checkpoints()
        .unwrap()
        .into_iter()
        .filter(|c| c.chat_id == src_id)
        .collect();
    assert_eq!(checkpoints.len(), 1);
    assert_eq!(checkpoints[0].folded_at, source.imported_at);
    assert!(app.extraction_statuses().is_empty());
}

// parity: route.ts:60-82 + notes-import-queue.ts:74-84 (per-file
// classification: path, extension, size, plain-text heuristic),
// lib/notes-import-limits.ts strings via lh-core; spec 04 §2.16.
#[tokio::test]
async fn per_file_refusals_do_not_block_siblings() {
    let (app, _dir, data_dir) = app_with(
        vec![
            (
                "extractor",
                vec![extractor_script(
                    "c1",
                    json!([prop("p1", "Good", "A good note.", None)]),
                )],
            ),
            ("auditor", vec![review_script("r1")]),
        ],
        None,
        None,
        true,
    )
    .await;

    // The one whole-request refusal: an empty batch.
    let err = app.import_notes(vec![]).await.unwrap_err();
    assert_eq!(err.outcome(), ImportOutcome::Failed);
    assert_eq!(err.message(), "no files");

    let oversize = vec![b'a'; (MAX_IMPORT_BYTES + 1) as usize];
    let results = app
        .import_notes(vec![
            file("../evil.md", b"# Evil\n".to_vec()),
            file("evil.exe", b"# Nope\n".to_vec()),
            file("big.md", oversize),
            file("binary.txt", vec![0x41, 0x00, 0x42]),
            file("good.md", b"# Good\nA good note worth keeping.\n".to_vec()),
        ])
        .await
        .expect("batch ok");

    assert_eq!(results.len(), 5);
    let expect_refusal = |idx: usize, err: &str| {
        let r = &results[idx];
        assert_eq!(r.request_index, idx);
        assert_eq!(r.outcome, ImportOutcome::Failed, "result {idx}: {r:?}");
        assert!(!r.ok);
        assert_eq!(r.error.as_deref(), Some(err), "result {idx}");
        assert!(r.stats.is_none(), "refusals carry no stats: {r:?}");
        assert!(r.code.is_none());
    };
    expect_refusal(0, UNSAFE_IMPORT_PATH_MESSAGE);
    expect_refusal(1, UNSUPPORTED_TYPE_MESSAGE);
    expect_refusal(2, TOO_BIG_MESSAGE);
    expect_refusal(3, NOT_PLAIN_TEXT_MESSAGE);

    let good = &results[4];
    assert_eq!(good.outcome, ImportOutcome::Completed);
    assert!(good.ok);
    assert_eq!(good.stats.as_ref().expect("stats").nodes, 1);

    // Only the good file registered a source / folder / node.
    let store = graph(&data_dir);
    let sources = store.read_sources().unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].file_path, "good.md");
    assert_eq!(store.read_nodes().unwrap().len(), 1);
    assert_eq!(store.read_checkpoints().unwrap().len(), 1);
}

// parity: route.ts:60-82 (PDF magic → convertPdf → joinPages text;
// notice always, plus skipped image-only pages), :71-76 refusal
// strings; spec 04 §2.16. A scanned-ONLY pdf has no text pages, so
// TS refuses it ("OCR not supported yet.") — the skipped-pages
// notice branch needs a mixed PDF (asserted via the lh-core notice
// formula below); D28 covers the pdfium-vs-pdfjs markdown delta.
#[tokio::test]
async fn pdf_imports_as_markdown_and_scanned_only_refuses() {
    assert_eq!(pdf_import_notice(0), "Scanned pages may have errors.");
    assert_eq!(
        pdf_import_notice(1),
        "Scanned pages may have errors. Skipped 1 image-only page; OCR is not supported."
    );
    assert_eq!(
        pdf_import_notice(2),
        "Scanned pages may have errors. Skipped 2 image-only pages; OCR is not supported."
    );

    let (app, _dir, data_dir) = app_with(
        vec![
            (
                "extractor",
                vec![extractor_script(
                    "c1",
                    json!([prop("p1", "Calculus", "Calculus studies change.", None)]),
                )],
            ),
            ("auditor", vec![review_script("r1")]),
        ],
        None,
        None,
        true,
    )
    .await;

    let results = app
        .import_notes(vec![
            file("paper.pdf", fixture_bytes("sample-3page.pdf")),
            file("scan.pdf", fixture_bytes("scanned-ccitt.pdf")),
        ])
        .await
        .expect("batch ok");

    let pdf = &results[0];
    assert_eq!(pdf.outcome, ImportOutcome::Completed, "{pdf:?}");
    assert!(pdf.ok);
    assert_eq!(pdf.stats.as_ref().expect("stats").nodes, 1);
    assert_eq!(
        pdf.notice.as_deref(),
        Some("Scanned pages may have errors.")
    );

    let scan = &results[1];
    assert_eq!(scan.outcome, ImportOutcome::Failed);
    assert_eq!(scan.error.as_deref(), Some(PDF_OCR_UNSUPPORTED_MESSAGE));

    let store = graph(&data_dir);
    let sources = store.read_sources().unwrap();
    assert_eq!(sources.len(), 1, "only the text PDF registered");
    assert_eq!(sources[0].file_path, "paper.pdf");
    let nodes = store.read_nodes().unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].provenance[0].chat_id, notes_source_id("paper.pdf"));
}

// parity: extraction.ts:1636-1638 (busy claim before any write) +
// :1646-1660 (preparation under the same exclusion). Spec 04 §2.11.
#[tokio::test]
async fn busy_second_import_is_typed_while_prepare_blocked() {
    let gate = Arc::new(tokio::sync::Notify::new());
    let gate2 = gate.clone();
    let prepare: PrepareStages = Arc::new(move || {
        let gate = gate2.clone();
        Box::pin(async move {
            gate.notified().await;
            Ok(())
        }) as Pin<Box<dyn Future<Output = Result<(), Aborted>> + Send>>
    });
    let (app, _dir, _data_dir) = app_with(
        vec![
            (
                "extractor",
                vec![extractor_script(
                    "c1",
                    json!([prop("p1", "Alpha", "Alpha is the foundation.", None)]),
                )],
            ),
            ("auditor", vec![review_script("r1")]),
        ],
        Some(prepare),
        None,
        true,
    )
    .await;

    let path = "busy.md";
    let text = "# Alpha\nAlpha is the foundation.\n";
    let src_id = notes_source_id(path);
    let app_spawn = app.clone();
    let first = tokio::spawn(async move {
        app_spawn
            .import_notes(vec![file(path, text.as_bytes().to_vec())])
            .await
    });
    let app2 = app.clone();
    wait_until("queued notes row visible", move || {
        app2.extraction_statuses().iter().any(|r| {
            r.chat_id == src_id
                && r.kind == ExtractionKind::Notes
                && r.phase == ExtractionPhase::Queued
                && r.label.as_deref() == Some(path)
        })
    })
    .await;

    // The single-file door refuses with the typed busy error.
    let err = app
        .import_notes_text(path, text)
        .await
        .expect_err("busy typed");
    assert!(
        matches!(err, NotesImportError::Busy(ref m) if m == "This file is already being imported. Try again when it finishes."),
        "typed busy: {err:?}"
    );
    assert_eq!(err.outcome(), ImportOutcome::Busy);
    assert_eq!(err.to_string(), err.message());

    // The batch door maps the same refusal to a per-file busy result.
    let second = app
        .import_notes(vec![file(path, text.as_bytes().to_vec())])
        .await
        .expect("batch ok");
    assert_eq!(second[0].outcome, ImportOutcome::Busy);
    assert!(!second[0].ok);
    assert_eq!(
        second[0].error.as_deref(),
        Some("This file is already being imported. Try again when it finishes.")
    );
    assert_eq!(second[0].stats.as_ref().expect("stats").nodes, 0);

    gate.notify_one();
    let results = first.await.expect("spawned import").expect("batch ok");
    assert_eq!(results[0].outcome, ImportOutcome::Completed);
    assert_eq!(results[0].stats.as_ref().expect("stats").nodes, 1);
}

// parity: extraction.ts:1646-1660 (preparation abort → aborted,
// "Notes import cancelled before admission.", no writes).
#[tokio::test]
async fn prepare_abort_is_write_free_aborted_outcome() {
    let gate = Arc::new(tokio::sync::Notify::new());
    let gate2 = gate.clone();
    let prepare: PrepareStages = Arc::new(move || {
        let gate = gate2.clone();
        Box::pin(async move {
            gate.notified().await;
            Ok(())
        }) as Pin<Box<dyn Future<Output = Result<(), Aborted>> + Send>>
    });
    let (app, _dir, data_dir) = app_with(vec![], Some(prepare), None, true).await;

    let path = "aborted.md";
    let src_id = notes_source_id(path);
    let app_spawn = app.clone();
    let first = tokio::spawn(async move {
        app_spawn
            .import_notes(vec![file(path, b"# Aborted\nText.\n".to_vec())])
            .await
    });
    let app2 = app.clone();
    let src_wait = src_id.clone();
    wait_until("queued row visible", move || {
        app2.extraction_statuses()
            .iter()
            .any(|r| r.chat_id == src_wait)
    })
    .await;
    assert!(app.abort_extraction(&src_id), "queued import abortable");
    let results = first.await.expect("spawned import").expect("batch ok");
    let r = &results[0];
    assert_eq!(r.outcome, ImportOutcome::Aborted, "{r:?}");
    assert!(!r.ok);
    assert_eq!(
        r.error.as_deref(),
        Some("Notes import cancelled before admission.")
    );
    assert_eq!(r.stats.as_ref().expect("stats").nodes, 0);

    let store = graph(&data_dir);
    assert!(store.read_sources().unwrap().is_empty(), "no source write");
    assert!(store.read_nodes().unwrap().is_empty());
    assert!(store.read_checkpoints().unwrap().is_empty());
    let org = source_org(&data_dir).read().unwrap();
    assert!(org.folders().is_empty(), "no placement folders");
    assert!(org.placement_of(&src_id).is_none());
    assert!(app.extraction_statuses().is_empty());
}

/// A blocking auditor double (the F2c gate pattern): the first audit
/// parks until the run's cancel token fires.
struct GateAuditor {
    entered: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl Auditor for GateAuditor {
    async fn audit(
        &self,
        _app: &App,
        _job_key: &str,
        _source_id: &str,
        _findings: &SessionFindings,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<Vec<IdentityLink>, AuditorError> {
        self.entered.store(true, Ordering::SeqCst);
        while !cancel.is_cancelled() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Err(AuditorError::Aborted("aborted".to_string()))
    }
}

// parity: extraction.ts:1520-1610 (abort mid-chunk stops the run;
// earlier admission writes stand, aborted chunk merges nothing,
// usage persisted with stats absent).
#[tokio::test]
async fn mid_chunk_abort_keeps_source_without_nodes() {
    let (app, _dir, data_dir) = app_with(
        vec![(
            "extractor",
            vec![extractor_script(
                "c1",
                json!([prop("p1", "Alpha", "Alpha is the foundation.", None)]),
            )],
        )],
        None,
        None,
        true,
    )
    .await;
    let entered = Arc::new(AtomicBool::new(false));
    app.set_auditor(Arc::new(GateAuditor {
        entered: entered.clone(),
    }));

    let path = "midabort.md";
    let src_id = notes_source_id(path);
    let app_spawn = app.clone();
    let import = tokio::spawn(async move {
        app_spawn
            .import_notes(vec![file(
                path,
                b"# Alpha\nAlpha is the foundation.\n".to_vec(),
            )])
            .await
    });
    let app2 = app.clone();
    let src_wait = src_id.clone();
    wait_until("auditing", move || {
        entered.load(Ordering::SeqCst)
            && app2
                .extraction_statuses()
                .iter()
                .any(|r| r.chat_id == src_wait && r.phase == ExtractionPhase::Auditing)
    })
    .await;
    assert!(app.abort_extraction(&src_id));
    let results = import.await.expect("spawned import").expect("batch ok");
    assert_eq!(results[0].outcome, ImportOutcome::Aborted, "{results:?}");

    let store = graph(&data_dir);
    let sources = store.read_sources().unwrap();
    assert_eq!(sources.len(), 1, "admission upsert stands");
    let extractions = sources[0].extractions.as_ref().expect("usage log");
    assert_eq!(extractions.len(), 1, "aborted chunk still billed");
    assert!(extractions[0].stats.is_none(), "stats absent on abort");
    assert!(store.read_nodes().unwrap().is_empty(), "nothing merged");
    assert!(store.read_checkpoints().unwrap().is_empty());
    assert!(app.extraction_statuses().is_empty());
}

// parity: source-organization.ts:15-28 (read merge: chats, notes with
// placement-name label, missing ghosts); spec 04 §2.17.
#[tokio::test]
async fn directory_merges_chats_notes_and_missing() {
    let (app, _dir, data_dir) = app_with(
        vec![
            (
                "extractor",
                vec![extractor_script(
                    "c1",
                    json!([prop("p1", "Alpha", "Alpha is the foundation.", None)]),
                )],
            ),
            ("auditor", vec![review_script("r1")]),
        ],
        None,
        None,
        true,
    )
    .await;

    // A live chat record …
    let mut record = ChatRecord::new("chat_dir".into(), "Directory Chat".into(), now_iso());
    lh_store::ChatStore::new(&data_dir).save(&record).unwrap();
    record.0.insert("title".into(), json!("Directory Chat"));
    // … a ghost node whose chat record is gone …
    graph(&data_dir)
        .append_node(&lh_core::graph::GraphNode {
            id: "n_ghost".into(),
            name: "Ghost".into(),
            statement: "From a deleted session.".into(),
            aliases: vec![],
            created_at: "2026-01-01T00:00:00Z".into(),
            provenance: vec![ProvenancePoint {
                chat_id: "ghost_chat".into(),
                message_id: "m0".into(),
                extra: Default::default(),
            }],
            extra: Default::default(),
        })
        .unwrap();
    // … and an imported notes file, renamed at the placement.
    let results = app
        .import_notes(vec![file(
            "refs/alpha.md",
            b"# Alpha\nAlpha is the foundation.\n".to_vec(),
        )])
        .await
        .expect("batch ok");
    assert_eq!(results[0].outcome, ImportOutcome::Completed);
    let src_id = notes_source_id("refs/alpha.md");
    source_org(&data_dir)
        .rename_source_placement(&src_id, "Renamed Alpha")
        .unwrap();

    let directory = app.source_directory().expect("directory read");
    let find = |id: &str| {
        directory
            .sources
            .iter()
            .find(|s| s.id == id)
            .unwrap_or_else(|| panic!("entry {id}"))
            .clone()
    };
    let chat = find("chat_dir");
    assert_eq!(
        chat.kind,
        lh_store::source_organization::SourceEntryKind::Chat
    );
    assert_eq!(chat.chat_kind.as_deref(), Some("teach"));
    assert_eq!(chat.label.as_deref(), Some("Directory Chat"));
    assert!(chat.created_at.is_some());

    let notes = find(&src_id);
    assert_eq!(
        notes.kind,
        lh_store::source_organization::SourceEntryKind::Notes
    );
    assert_eq!(
        notes.label.as_deref(),
        Some("Renamed Alpha"),
        "placement name wins (placementOf ?? sourceFileLabel)"
    );
    assert_eq!(notes.file_path.as_deref(), Some("refs/alpha.md"));

    let ghost = find("ghost_chat");
    assert_eq!(
        ghost.kind,
        lh_store::source_organization::SourceEntryKind::Missing
    );
    assert_eq!(ghost.label, None);
    assert_eq!(ghost.created_at, None);

    // Merge order: chats, then notes, then missing ghosts.
    let pos = |id: &str| directory.sources.iter().position(|s| s.id == id).unwrap();
    assert!(pos("chat_dir") < pos(&src_id));
    assert!(pos(&src_id) < pos("ghost_chat"));

    assert_eq!(directory.organization.folders().len(), 1);
    assert_eq!(directory.organization.folders()[0].name, "refs");
}

// parity: extraction.ts:927-993 (config refusal passthrough, no
// writes) + §2.11 (graph.enabled does NOT gate the notes door).
#[tokio::test]
async fn admission_refusal_writes_nothing_and_graph_switch_does_not_gate() {
    // No cheap model, no faux queues → models_not_configured.
    let (app, _dir, data_dir) = app_with(vec![], None, None, false).await;
    let err = app
        .import_notes_text("nomodel.md", "# Notes\nBody text.\n")
        .await
        .expect_err("refused");
    match &err {
        NotesImportError::Admission(AdmissionError::ModelsNotConfigured { missing }) => {
            assert_eq!(missing, &vec!["cheap".to_string()]);
        }
        other => panic!("expected models_not_configured, got {other:?}"),
    }
    let results = app
        .import_notes(vec![file("nomodel.md", b"# Notes\nBody.\n".to_vec())])
        .await
        .expect("batch ok");
    let r = &results[0];
    assert_eq!(r.outcome, ImportOutcome::Failed);
    assert_eq!(r.code.as_deref(), Some("models_not_configured"));
    assert_eq!(r.missing, vec!["cheap".to_string()]);
    assert_eq!(
        r.error.as_deref(),
        Some("No model configured — set up your models first")
    );
    assert!(r.stats.is_none());
    let store = graph(&data_dir);
    assert!(store.read_sources().unwrap().is_empty(), "no source write");
    assert!(source_org(&data_dir).read().unwrap().folders().is_empty());

    // Key-missing refusal: configured provider, no key in the auth file.
    let (app2, _dir2, data_dir2) = app_with(
        vec![],
        None,
        Some(r#"{"version":1,"models":{"cheap":{"model":{"provider":"openai","id":"gpt-x"}}}}"#),
        false,
    )
    .await;
    let results = app2
        .import_notes(vec![file("nokey.md", b"# Notes\nBody.\n".to_vec())])
        .await
        .expect("batch ok");
    let r = &results[0];
    assert_eq!(r.code.as_deref(), Some("provider_key_missing"), "{r:?}");
    assert_eq!(r.provider.as_deref(), Some("openai"));
    assert_eq!(r.slots, vec!["cheap".to_string()]);
    assert!(graph(&data_dir2).read_sources().unwrap().is_empty());

    // graph.enabled=false must NOT gate imports (only the trigger).
    let (app3, _dir3, _data3) = app_with(
        vec![
            (
                "extractor",
                vec![extractor_script(
                    "c1",
                    json!([prop("p1", "Alpha", "Alpha is the foundation.", None)]),
                )],
            ),
            ("auditor", vec![review_script("r1")]),
        ],
        None,
        Some(r#"{"version":1,"graph":{"enabled":false}}"#),
        true,
    )
    .await;
    let results = app3
        .import_notes(vec![file(
            "gated.md",
            b"# Alpha\nAlpha is the foundation.\n".to_vec(),
        )])
        .await
        .expect("batch ok");
    assert_eq!(results[0].outcome, ImportOutcome::Completed, "{results:?}");
    assert_eq!(results[0].stats.as_ref().expect("stats").nodes, 1);
}

// parity: extraction.ts:1608-1621 (some fulfilled + some rejected →
// partial with mergedStats; earlier merges kept) + chunkNotes
// (:1465-1480, two over-budget lines → two chunks at budget 500).
#[tokio::test]
async fn multi_chunk_partial_failure_keeps_earlier_merge() {
    let bad = FauxScript {
        steps: vec![FauxStep {
            content: vec![json!({"type": "text", "text": "boom"})],
            stop_reason: Some("error".into()),
            error_message: Some("429 rate limited".into()),
        }],
    };
    let (app, _dir, data_dir) = app_with(
        vec![
            (
                "extractor",
                vec![
                    extractor_script(
                        "c1",
                        json!([prop("p1", "Alpha", "Alpha is the foundation.", None)]),
                    ),
                    bad,
                ],
            ),
            ("auditor", vec![review_script("r1")]),
        ],
        None,
        Some(r#"{"version":1,"graph":{"extractionChunkTokens":500}}"#),
        true,
    )
    .await;

    let line1 = format!("Alpha section. {}", "foundation ".repeat(200));
    let line2 = format!("Beta section. {}", "derivative ".repeat(200));
    let text = format!("{line1}\n{line2}\n");
    let results = app
        .import_notes(vec![file("long.md", text.into_bytes())])
        .await
        .expect("batch ok");
    let r = &results[0];
    assert_eq!(r.outcome, ImportOutcome::Partial, "{r:?}");
    assert!(!r.ok);
    assert_eq!(r.stats.as_ref().expect("partial stats").nodes, 1);
    assert!(
        r.error.as_deref().unwrap_or_default().contains("429"),
        "rejection detail rides the error: {r:?}"
    );

    let src_id = notes_source_id("long.md");
    let store = graph(&data_dir);
    assert_eq!(store.read_nodes().unwrap().len(), 1, "chunk 1 merge kept");
    let checkpoints: Vec<_> = store
        .read_checkpoints()
        .unwrap()
        .into_iter()
        .filter(|c| c.chat_id == src_id)
        .collect();
    assert_eq!(checkpoints.len(), 1, "only the merged chunk checkpointed");
    let sources = store.read_sources().unwrap();
    let extractions = sources[0].extractions.as_ref().expect("usage log");
    assert_eq!(extractions.len(), 2, "one usage entry per chunk job");
    assert!(extractions[0].stats.is_some());
    assert!(extractions[1].stats.is_none(), "failed chunk: stats absent");
}

// parity: extraction.ts:1466-1467 + :1612-1614 (whitespace-only text
// → zero chunks, still a completed import; the source is recorded).
#[tokio::test]
async fn empty_text_completes_and_records_source() {
    let (app, _dir, data_dir) = app_with(vec![], None, None, true).await;
    let results = app
        .import_notes(vec![file("blank.md", b"  \n\n\t \n".to_vec())])
        .await
        .expect("batch ok");
    let r = &results[0];
    assert_eq!(r.outcome, ImportOutcome::Completed, "{r:?}");
    assert_eq!(r.stats.as_ref().expect("stats").nodes, 0);
    assert_eq!(r.stats.as_ref().expect("stats").chains, Some(0));

    let store = graph(&data_dir);
    assert_eq!(store.read_sources().unwrap().len(), 1);
    assert!(store.read_nodes().unwrap().is_empty());
    assert!(
        store.read_checkpoints().unwrap().is_empty(),
        "no chunks, no merge"
    );
}
