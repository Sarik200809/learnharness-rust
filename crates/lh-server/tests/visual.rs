//! The visual-maker job: write → render → look → finish (with the
//! unlooked-finish gate), annotation placement, and PDF crop —
//! through the public `App` API with scripted faux runs (no browser:
//! rendering is native resvg; the unavailable quirk is pinned over
//! the factored discovery check in jobs.rs unit tests).
//! Parity: learnharness/src/agent/subagents/visual-maker.ts (the hand
//! loop :286-500, tools :353-469, gate :314-339, crop :422-465,
//! finish :591-601), runner.ts:464-502 — spec 03 §4, design §2.5
//! (Batch V4).

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lh_browser::fake::FakeVerifier;
use lh_core::chat::ChatRecord;
use lh_core::ids::now_iso;
use lh_core::jobs::{CreateJobInit, JobRecord};
use lh_media::pdf::{crop_fraction, CropBox, PdfCrop, PdfFigureSource};
use lh_pi_client::SidecarConfig;
use lh_pi_protocol::{FauxScript, FauxStep};
use lh_server::*;
use serde_json::{json, Value};

const FIXTURE_PDF: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../learnharness/tests/fixtures/sample-3page.pdf"
);

/// A 1×1 PNG (the same bytes the jobs.rs admission tests use).
const PNG_1PX: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

fn tool_call(id: &str, name: &str, args: Value) -> Value {
    json!({"type": "toolCall", "id": id, "name": name, "arguments": args})
}

fn text_content(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn scripted(steps: Vec<Vec<Value>>) -> FauxScript {
    FauxScript {
        steps: steps
            .into_iter()
            .map(|content| FauxStep {
                content,
                ..Default::default()
            })
            .collect(),
    }
}

fn text_step(text: &str) -> FauxScript {
    scripted(vec![vec![text_content(text)]])
}

async fn app_with(
    turn_scripts: Vec<FauxScript>,
    job_scripts: Vec<(&str, Vec<FauxScript>)>,
) -> (App, tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let mut map: HashMap<String, VecDeque<FauxScript>> = HashMap::new();
    for (kind, scripts) in job_scripts {
        map.insert(kind.to_string(), VecDeque::from(scripts));
    }
    let config = AppConfig {
        data_dir: data_dir.clone(),
        auth_file: dir.path().join("auth.json"),
        sidecar: SidecarConfig::discover(),
        faux_scripts: Some(Arc::new(Mutex::new(VecDeque::from(turn_scripts)))),
        job_faux_scripts: Some(Arc::new(Mutex::new(map))),
        enable_compaction: true,
        enable_extraction: true,
        prepare_stages: None,
    };
    let app = App::start(config).await.expect("start");
    app.set_demo_verifier(Arc::new(FakeVerifier::ok()));
    (app, dir, data_dir)
}

fn seed_chat(data_dir: &Path, id: &str) {
    let mut record = ChatRecord::new(id.to_string(), "Test session".into(), now_iso());
    *record.messages_mut() = vec![];
    lh_store::ChatStore::new(data_dir).save(&record).unwrap();
}

fn seed_visual_job(data_dir: &Path, chat_id: &str, input: Value) -> JobRecord {
    lh_store::JobStore::new(data_dir)
        .create_job(CreateJobInit {
            kind: "visual".to_string(),
            chat_id: chat_id.to_string(),
            tool_call_id: format!("call_{chat_id}"),
            input: Some(input),
            activity: None,
            plugin: None,
        })
        .unwrap()
}

fn get_job(data_dir: &Path, job_id: &str) -> Option<JobRecord> {
    lh_store::JobStore::new(data_dir).get_job(job_id)
}

fn chat_messages(app: &App, chat_id: &str) -> Vec<Value> {
    app.load_chat(chat_id)
        .map(|r| r.messages().to_vec())
        .unwrap_or_default()
}

fn delivered(job: &JobRecord) -> bool {
    job.delivery()
        .is_some_and(|d| d.status == lh_core::jobs::DeliveryStatus::Delivered)
}

fn chat_file_json(data_dir: &Path, chat_id: &str) -> Value {
    let text = std::fs::read_to_string(data_dir.join("chats").join(format!("{chat_id}.json")))
        .expect("chat file");
    serde_json::from_str(&text).unwrap()
}

fn stored_snapshot_ids(data_dir: &Path, chat_id: &str) -> Vec<String> {
    let file = chat_file_json(data_dir, chat_id);
    file.get("imageSnapshots")
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default()
}

async fn wait_until<F: Fn() -> bool>(what: &str, pred: F) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while std::time::Instant::now() < deadline {
        if pred() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for {what}");
}

async fn wait_job_settled(app: &App, data_dir: &Path, chat_id: &str, job_id: &str) -> JobRecord {
    let app2 = app.clone();
    let data2 = data_dir.to_path_buf();
    let chat = chat_id.to_string();
    let job = job_id.to_string();
    wait_until("job settled and delivered", move || {
        let steer_in = chat_messages(&app2, &chat)
            .iter()
            .any(|m| m.get("id").and_then(Value::as_str) == Some(format!("steer_{job}").as_str()));
        get_job(&data2, &job).is_some_and(|j| delivered(&j)) && steer_in
    })
    .await;
    get_job(data_dir, job_id).unwrap()
}

fn visual_steer(app: &App, chat_id: &str, job_id: &str) -> Value {
    chat_messages(app, chat_id)
        .into_iter()
        .find(|m| m.get("id").and_then(Value::as_str) == Some(format!("steer_{job_id}").as_str()))
        .expect("delivery steer in record")
}

/// An annotation SVG placing the learner picture once at its natural
/// size (visual-maker.ts IMAGE_INSTRUCTIONS placement law).
fn annotation_svg(width: u32, height: u32) -> String {
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{}\" height=\"{}\"><rect width=\"{}\" height=\"{}\" fill=\"white\"/><image href=\"learner-image\" x=\"10\" y=\"10\" width=\"{width}\" height=\"{height}\"/><circle cx=\"50\" cy=\"40\" r=\"5\" fill=\"red\"/></svg>",
        width + 20,
        height + 20,
        width + 20,
        height + 20
    )
}

const DRAW_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100\" height=\"80\"><rect width=\"100\" height=\"80\" fill=\"white\"/><circle cx=\"50\" cy=\"40\" r=\"10\" fill=\"black\"/></svg>";

fn write_png_file(dir: &Path) -> PathBuf {
    let path = dir.join("learner.png");
    std::fs::write(&path, PNG_1PX).unwrap();
    path
}

/// The picture's snapshot identity as the runner computes it
/// (learner-image.ts:80-89): normalize, then sha256 of the stored bytes.
fn expected_snapshot(png: &[u8]) -> (String, u32, u32) {
    let snap = lh_media::normalize_snapshot(png, "image/png").unwrap();
    (lh_media::sha256_hex(&snap.bytes), snap.width, snap.height)
}

// parity: visual-maker.ts:353-420 + runner.ts:493-502 — write → render
// → look → finish in image mode delivers the placeholder SVG (bytes
// embedded only for rendering), saves the snapshot, and steers.
#[tokio::test]
async fn visual_image_look_loop_delivers_annotated_svg() {
    let svg = annotation_svg(1, 1);
    let script = scripted(vec![
        vec![tool_call("w1", "write_svg", json!({"svg": svg}))],
        vec![tool_call("r1", "render_svg", json!({}))],
        vec![text_content("Marked the feature.")],
    ]);
    let (app, dir, data_dir) = app_with(
        vec![text_step("Teaching from the annotated image.")],
        vec![("visual", vec![script])],
    )
    .await;
    let png_path = write_png_file(dir.path());
    let canonical = std::fs::canonicalize(&png_path).unwrap();
    let (expected_id, _, _) = expected_snapshot(PNG_1PX);
    seed_chat(&data_dir, "chat_vlook");
    let job = seed_visual_job(
        &data_dir,
        "chat_vlook",
        json!({"brief": "Mark the dot", "image": png_path.to_string_lossy()}),
    );
    let job_id = job.id().to_string();
    let _ = app.list_jobs("chat_vlook");

    let done = wait_job_settled(&app, &data_dir, "chat_vlook", &job_id).await;
    assert_eq!(done.status(), "done");
    let result = done.result().unwrap().clone();
    assert_eq!(result["svg"], svg, "the stored SVG keeps the placeholder");
    assert!(
        result["svg"].as_str().unwrap().contains("learner-image")
            && !result["svg"].as_str().unwrap().contains("data:"),
        "placeholder retained, no embedded bytes: {result}"
    );
    assert_eq!(result["notes"], "Marked the feature.");
    assert_eq!(result["image"]["path"], canonical.display().to_string());
    assert_eq!(result["image"]["snapshotId"], expected_id);
    assert_eq!(
        stored_snapshot_ids(&data_dir, "chat_vlook"),
        vec![expected_id]
    );
    let steer = visual_steer(&app, "chat_vlook", &job_id);
    let content = steer["content"].as_str().unwrap();
    assert!(
        content.starts_with("The annotated image is drawn"),
        "{content}"
    );
    assert!(content.contains("Marked the feature."), "{content}");
}

// parity: visual-maker.ts:314-339 — finishing on a never-rendered SVG
// renders it, injects UNLOOKED_FINISH_MESSAGE, and loops; only the
// post-look finish delivers.
#[tokio::test]
async fn visual_unlooked_finish_gate_renders_and_continues() {
    let script = scripted(vec![
        vec![tool_call("w1", "write_svg", json!({"svg": DRAW_SVG}))],
        vec![text_content("Done early.")],
        vec![text_content("Looks correct.")],
    ]);
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Teaching with the figure.")],
        vec![("visual", vec![script])],
    )
    .await;
    seed_chat(&data_dir, "chat_vgate");
    let job = seed_visual_job(&data_dir, "chat_vgate", json!({"brief": "Draw a dot"}));
    let job_id = job.id().to_string();
    let _ = app.list_jobs("chat_vgate");

    let done = wait_job_settled(&app, &data_dir, "chat_vgate", &job_id).await;
    assert_eq!(done.status(), "done");
    let result = done.result().unwrap().clone();
    assert_eq!(result["svg"], DRAW_SVG);
    assert_eq!(
        result["notes"], "Looks correct.",
        "the gate forced a look before accepting the finish"
    );
    assert!(result.get("image").is_none(), "draw mode has no image ref");
    let steer = visual_steer(&app, "chat_vgate", &job_id);
    assert_eq!(
        steer["content"],
        "The figure is drawn, verified by inspection, and rendered in the lesson. Maker notes: Looks correct..\nReference its elements as you teach."
    );
}

// parity: visual-maker.ts:367-402 — a multi-occurrence edit is refused
// (exact count string pinned in jobs.rs unit tests); the unique edit
// then applies and is what renders/delivers.
#[tokio::test]
async fn visual_edit_exactly_once() {
    let svg1 = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"120\" height=\"90\"><rect width=\"120\" height=\"90\" fill=\"white\"/><text x=\"10\" y=\"20\">dup and dup</text></svg>";
    let script = scripted(vec![
        vec![tool_call("w1", "write_svg", json!({"svg": svg1}))],
        vec![tool_call(
            "e1",
            "edit_svg",
            json!({"old_text": "dup", "new_text": "XXX"}),
        )],
        vec![tool_call(
            "e2",
            "edit_svg",
            json!({"old_text": "dup and dup", "new_text": "unique"}),
        )],
        vec![tool_call("r1", "render_svg", json!({}))],
        vec![text_content("Edited.")],
    ]);
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Teaching with the edited figure.")],
        vec![("visual", vec![script])],
    )
    .await;
    seed_chat(&data_dir, "chat_vedit");
    let job = seed_visual_job(&data_dir, "chat_vedit", json!({"brief": "A label"}));
    let job_id = job.id().to_string();
    let _ = app.list_jobs("chat_vedit");

    let done = wait_job_settled(&app, &data_dir, "chat_vedit", &job_id).await;
    assert_eq!(done.status(), "done");
    let svg = done.result().unwrap()["svg"].as_str().unwrap();
    assert!(svg.contains(">unique<"), "unique edit applied: {svg}");
    assert!(!svg.contains("XXX"), "multi-occurrence edit refused: {svg}");
    assert!(!svg.contains("dup"), "{svg}");
}

// parity: annotation-svg.ts:24 + visual-maker.ts:359-363,403-407 — a
// <script> annotation write is rejected (nothing saved), the render
// then has nothing to render, and the finish is the never-wrote shape.
#[tokio::test]
async fn visual_placement_reject_then_never_wrote() {
    let bad_svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"21\" height=\"21\"><rect width=\"21\" height=\"21\" fill=\"white\"/><image href=\"learner-image\" x=\"10\" y=\"10\" width=\"1\" height=\"1\"/><script>alert(1)</script></svg>";
    let script = scripted(vec![
        vec![tool_call("w1", "write_svg", json!({"svg": bad_svg}))],
        vec![tool_call("r1", "render_svg", json!({}))],
        vec![text_content("All done.")],
    ]);
    let (app, dir, data_dir) = app_with(
        vec![text_step("Falling back to prose.")],
        vec![("visual", vec![script])],
    )
    .await;
    let png_path = write_png_file(dir.path());
    seed_chat(&data_dir, "chat_vplace");
    let job = seed_visual_job(
        &data_dir,
        "chat_vplace",
        json!({"brief": "Mark it", "image": png_path.to_string_lossy()}),
    );
    let job_id = job.id().to_string();
    let _ = app.list_jobs("chat_vplace");

    let done = wait_job_settled(&app, &data_dir, "chat_vplace", &job_id).await;
    assert_eq!(done.status(), "error");
    let result = done.result().unwrap().clone();
    assert_eq!(result["svg"], "");
    assert_eq!(
        result["notes"],
        "FAILED: the maker never wrote an SVG. (All done.)"
    );
    assert!(
        stored_snapshot_ids(&data_dir, "chat_vplace").is_empty(),
        "no snapshot saved for a failed build"
    );
}

/// Page/crop expectations computed through the public lh-media API
/// (the same snapshot law the runner applies): page snapshot dims,
/// the crop fraction for the test box, and the crop snapshot identity.
fn pdf_expectations() -> ((u32, u32), PdfCrop, (u32, u32), String) {
    let bytes = std::fs::read(FIXTURE_PDF).unwrap();
    let source = PdfFigureSource::open(bytes).unwrap();
    let page_png = source.render_page(1).unwrap();
    let page_snap = lh_media::normalize_snapshot(&page_png, "image/png").unwrap();
    let fraction = crop_fraction(
        &CropBox {
            x: 10.0,
            y: 10.0,
            width: 400.0,
            height: 300.0,
        },
        page_snap.width as f64,
        page_snap.height as f64,
    )
    .unwrap();
    let crop_png = source.render_crop(1, fraction).unwrap();
    let crop_snap = lh_media::normalize_snapshot(&crop_png, "image/png").unwrap();
    let crop_id = lh_media::sha256_hex(&crop_snap.bytes);
    (
        (page_snap.width, page_snap.height),
        fraction,
        (crop_snap.width, crop_snap.height),
        crop_id,
    )
}

// parity: visual-maker.ts:436-460 — a successful crop discards the
// current SVG (and the rendered stamp); finishing right after is the
// never-wrote FAILED shape.
#[tokio::test]
async fn visual_crop_discards_svg_then_never_wrote() {
    let ((page_w, page_h), _, _, _) = pdf_expectations();
    let script = scripted(vec![
        vec![tool_call(
            "w1",
            "write_svg",
            json!({"svg": annotation_svg(page_w, page_h)}),
        )],
        vec![tool_call(
            "c1",
            "crop_page",
            json!({"x": 10, "y": 10, "width": 400, "height": 300}),
        )],
        vec![text_content("cropped.")],
    ]);
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Falling back to prose.")],
        vec![("visual", vec![script])],
    )
    .await;
    seed_chat(&data_dir, "chat_vcropdrop");
    let job = seed_visual_job(
        &data_dir,
        "chat_vcropdrop",
        json!({"brief": "Mark the figure", "pdf": {"path": FIXTURE_PDF, "page": 1}}),
    );
    let job_id = job.id().to_string();
    let _ = app.list_jobs("chat_vcropdrop");

    let done = wait_job_settled(&app, &data_dir, "chat_vcropdrop", &job_id).await;
    assert_eq!(done.status(), "error");
    let result = done.result().unwrap().clone();
    assert_eq!(result["svg"], "");
    assert_eq!(
        result["notes"], "FAILED: the maker never wrote an SVG. (cropped.)",
        "crop discarded the written SVG"
    );
    assert!(stored_snapshot_ids(&data_dir, "chat_vcropdrop").is_empty());
}

// parity: visual-maker.ts:422-465 + finish :591-601 — crop replaces
// the learner picture; the delivered result references the crop
// snapshot with its 4dp page fractions.
#[tokio::test]
async fn visual_crop_then_annotate_delivers_crop_ref() {
    let (_, fraction, (crop_w, crop_h), crop_id) = pdf_expectations();
    let canonical = std::fs::canonicalize(FIXTURE_PDF).unwrap();
    let script = scripted(vec![
        vec![tool_call(
            "c1",
            "crop_page",
            json!({"x": 10, "y": 10, "width": 400, "height": 300}),
        )],
        vec![tool_call(
            "w1",
            "write_svg",
            json!({"svg": annotation_svg(crop_w, crop_h)}),
        )],
        vec![tool_call("r1", "render_svg", json!({}))],
        vec![text_content("Cropped and marked.")],
    ]);
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Teaching from the cropped figure.")],
        vec![("visual", vec![script])],
    )
    .await;
    seed_chat(&data_dir, "chat_vcrop");
    let job = seed_visual_job(
        &data_dir,
        "chat_vcrop",
        json!({"brief": "Mark the figure", "pdf": {"path": FIXTURE_PDF, "page": 1}}),
    );
    let job_id = job.id().to_string();
    let _ = app.list_jobs("chat_vcrop");

    let done = wait_job_settled(&app, &data_dir, "chat_vcrop", &job_id).await;
    assert_eq!(done.status(), "done");
    let result = done.result().unwrap().clone();
    let svg = result["svg"].as_str().unwrap();
    assert!(
        svg.contains("learner-image") && !svg.contains("data:"),
        "{svg}"
    );
    assert_eq!(result["image"]["path"], canonical.display().to_string());
    assert_eq!(result["image"]["snapshotId"], crop_id);
    assert_eq!(result["image"]["page"], 1);
    assert_eq!(
        result["image"]["crop"],
        json!({
            "x": fraction.x,
            "y": fraction.y,
            "width": fraction.width,
            "height": fraction.height,
        })
    );
    assert_eq!(stored_snapshot_ids(&data_dir, "chat_vcrop"), vec![crop_id]);
    let steer = visual_steer(&app, "chat_vcrop", &job_id);
    assert!(
        steer["content"]
            .as_str()
            .unwrap()
            .starts_with("The annotated image is drawn"),
        "{}",
        steer["content"]
    );
}

// parity: visual-maker.ts:591-597 + runner.ts:499-501 — never writing
// is the FAILED never-wrote shape, and no snapshot is saved.
#[tokio::test]
async fn visual_never_wrote_fails_without_snapshot() {
    let script = scripted(vec![vec![text_content("I cannot mark this feature.")]]);
    let (app, dir, data_dir) = app_with(
        vec![text_step("Falling back to prose.")],
        vec![("visual", vec![script])],
    )
    .await;
    let png_path = write_png_file(dir.path());
    seed_chat(&data_dir, "chat_vnever");
    let job = seed_visual_job(
        &data_dir,
        "chat_vnever",
        json!({"brief": "Mark the missing feature", "image": png_path.to_string_lossy()}),
    );
    let job_id = job.id().to_string();
    let _ = app.list_jobs("chat_vnever");

    let done = wait_job_settled(&app, &data_dir, "chat_vnever", &job_id).await;
    assert_eq!(done.status(), "error");
    let result = done.result().unwrap().clone();
    assert_eq!(result["svg"], "");
    assert_eq!(
        result["notes"],
        "FAILED: the maker never wrote an SVG. (I cannot mark this feature.)"
    );
    assert!(
        stored_snapshot_ids(&data_dir, "chat_vnever").is_empty(),
        "the store has no snapshot for the chat"
    );
    let steer = visual_steer(&app, "chat_vnever", &job_id);
    assert!(
        steer["content"]
            .as_str()
            .unwrap()
            .contains("The figure could not be made"),
        "{}",
        steer["content"]
    );
}
