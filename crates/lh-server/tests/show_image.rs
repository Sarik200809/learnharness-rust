//! `show_image` execution end-to-end (practice registry, faux turns
//! through the real Pi sidecar).
//! parity: learnharness/tests/practice-show-image.test.ts,
//! learnharness/tests/learner-image-snapshots.test.ts:38-55,109-118 —
//! spec 02/04. No network, no real keys.

use std::collections::VecDeque;
use std::io::Cursor;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use image::{DynamicImage, ImageBuffer, Rgba};
use lh_pi_client::SidecarConfig;
use lh_pi_protocol::{FauxScript, FauxStep};
use lh_server::*;
use serde_json::{json, Value};

fn tool_call(id: &str, args: Value) -> Value {
    json!({"type": "toolCall", "id": id, "name": "show_image", "arguments": args})
}

fn script_with(calls: Vec<Value>) -> FauxScript {
    let mut steps: Vec<FauxStep> = vec![FauxStep {
        content: calls,
        ..Default::default()
    }];
    steps.push(FauxStep {
        content: vec![json!({"type": "text", "text": "Done."})],
        ..Default::default()
    });
    FauxScript { steps }
}

async fn settled(rx: &mut tokio::sync::broadcast::Receiver<AppEvent>, chat: &str) {
    loop {
        match tokio::time::timeout(Duration::from_secs(30), rx.recv())
            .await
            .expect("turn timed out")
            .unwrap()
        {
            AppEvent::TurnSettled { chat_id, .. } if chat_id == chat => return,
            _ => {}
        }
    }
}

fn png_bytes(width: u32, height: u32) -> Vec<u8> {
    let img = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(
        width,
        height,
        Rgba([0x33, 0xaa, 0xdd, 255]),
    ));
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

fn write_file_access(data_dir: &Path, folders: Option<&[String]>) {
    let file = data_dir.join("settings.json");
    match folders {
        Some(folders) => {
            std::fs::create_dir_all(data_dir).unwrap();
            std::fs::write(
                &file,
                json!({"agent": {"fileAccess": {"restricted": true, "folders": folders}}})
                    .to_string(),
            )
            .unwrap();
        }
        None => {
            let _ = std::fs::remove_file(&file);
        }
    }
}

fn tool_results(app: &App, chat: &str, tool_call_id: &str) -> Vec<Value> {
    app.load_chat(chat)
        .unwrap()
        .messages()
        .iter()
        .filter(|m| {
            m["role"] == "toolResult"
                && m["toolName"] == "show_image"
                && m["toolCallId"] == tool_call_id
        })
        .cloned()
        .collect()
}

fn result_text(result: &Value) -> String {
    result["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

fn snapshots(app: &App, chat: &str) -> serde_json::Map<String, Value> {
    app.load_chat(chat)
        .unwrap()
        .0
        .get("imageSnapshots")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

#[tokio::test]
async fn show_image_end_to_end() {
    // Create fixtures first so scripted arguments carry real paths.
    // (App start only needs the dirs; create them under a temp root
    // that the AppConfig then shares.)
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let allowed_dir = dir.path().join("allowed");
    std::fs::create_dir_all(&allowed_dir).unwrap();
    let auth_file = dir.path().join("private").join("auth.json");
    std::fs::create_dir_all(auth_file.parent().unwrap()).unwrap();
    std::fs::write(&auth_file, b"{}").unwrap();

    let image_path = allowed_dir.join("diagram.png");
    std::fs::write(&image_path, png_bytes(32, 24)).unwrap();
    let canonical = std::fs::canonicalize(&image_path).unwrap();
    let path_str = canonical.display().to_string();
    let allowed_str = allowed_dir.display().to_string();

    let oversize_path = allowed_dir.join("oversize.png");
    {
        let file = std::fs::File::create(&oversize_path).unwrap();
        file.set_len(lh_media::MAX_LEARNER_IMAGE_BYTES + 1).unwrap();
    }
    let oversize_str = std::fs::canonicalize(&oversize_path)
        .unwrap()
        .display()
        .to_string();

    let mut huge = png_bytes(40, 30);
    huge[16..20].copy_from_slice(&9000u32.to_be_bytes());
    let huge_path = allowed_dir.join("huge-header.png");
    std::fs::write(&huge_path, &huge).unwrap();
    let huge_str = std::fs::canonicalize(&huge_path)
        .unwrap()
        .display()
        .to_string();

    let scripts = vec![
        // 1: allow + caption trim (restricted, folder allowed)
        script_with(vec![tool_call(
            "call_1",
            json!({"path": path_str, "caption": "  Reference diagram  "}),
        )]),
        // 2: dedupe — two calls same file, distinct captions
        script_with(vec![
            tool_call(
                "call_2a",
                json!({"path": path_str, "caption": "First explanation"}),
            ),
            tool_call(
                "call_2b",
                json!({"path": path_str, "caption": "Later explanation"}),
            ),
        ]),
        // 3: restricted with no folders → deny
        script_with(vec![tool_call("call_3", json!({"path": path_str}))]),
        // 4: sensitive auth.json → deny (unrestricted again)
        script_with(vec![tool_call(
            "call_4",
            json!({"path": auth_file.display().to_string()}),
        )]),
        // 5: oversize → reject
        script_with(vec![tool_call("call_5", json!({"path": oversize_str}))]),
        // 6: dimension cap → reject
        script_with(vec![tool_call("call_6", json!({"path": huge_str}))]),
    ];
    let config = AppConfig {
        data_dir: data_dir.clone(),
        auth_file: auth_file.clone(),
        sidecar: SidecarConfig::discover(),
        faux_scripts: Some(Arc::new(Mutex::new(VecDeque::from(scripts)))),
        job_faux_scripts: None,
        enable_compaction: true,
        enable_extraction: true,
        prepare_stages: None,
    };
    let app = App::start(config).await.expect("start");
    let mut rx = app.subscribe();

    // 1: allow under restricted+folder, caption trimmed, exact details.
    write_file_access(&data_dir, Some(std::slice::from_ref(&allowed_str)));
    let chat1 = app.create_chat(true, "show this".into()).await.unwrap();
    settled(&mut rx, &chat1).await;
    let results = tool_results(&app, &chat1, "call_1");
    assert_eq!(results.len(), 1);
    let result = &results[0];
    assert!(result["isError"].as_bool() != Some(true));
    assert_eq!(
        result_text(result),
        format!("Shown to the learner: {path_str} (32×24).")
    );
    let details = result["details"].as_object().unwrap();
    let keys: Vec<&str> = details.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        [
            "path",
            "caption",
            "mimeType",
            "snapshotId",
            "width",
            "height"
        ]
    );
    assert_eq!(details["path"], path_str);
    assert_eq!(details["caption"], "Reference diagram");
    assert_eq!(details["mimeType"], "image/png");
    assert_eq!(details["width"], 32);
    assert_eq!(details["height"], 24);
    let snapshot_id = details["snapshotId"].as_str().unwrap().to_string();
    assert_eq!(snapshot_id.len(), 64);
    let snaps = snapshots(&app, &chat1);
    assert_eq!(snaps.len(), 1);
    let stored = &snaps[&snapshot_id];
    let decoded = lh_media::b64_decode(stored["data"].as_str().unwrap()).unwrap();
    assert_eq!(lh_media::sha256_hex(&decoded), snapshot_id);
    assert!(!details.contains_key("data"));

    // 2: dedupe across calls in one turn; per-call captions kept.
    let chat2 = app.create_chat(true, "show again".into()).await.unwrap();
    settled(&mut rx, &chat2).await;
    let a = tool_results(&app, &chat2, "call_2a");
    let b = tool_results(&app, &chat2, "call_2b");
    assert_eq!(a.len(), 1);
    assert_eq!(b.len(), 1);
    assert_eq!(a[0]["details"]["snapshotId"], b[0]["details"]["snapshotId"]);
    assert_eq!(a[0]["details"]["caption"], "First explanation");
    assert_eq!(b[0]["details"]["caption"], "Later explanation");
    assert_eq!(snapshots(&app, &chat2).len(), 1);

    // 3: restricted with no folders → Access denied, nothing saved.
    write_file_access(&data_dir, Some(&[]));
    let chat3 = app.create_chat(true, "show".into()).await.unwrap();
    settled(&mut rx, &chat3).await;
    let denied = tool_results(&app, &chat3, "call_3");
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0]["isError"], true);
    assert!(
        result_text(&denied[0]).contains("Access denied"),
        "{}",
        result_text(&denied[0])
    );
    assert_eq!(denied[0]["details"], json!({}));
    assert!(snapshots(&app, &chat3).is_empty());

    // 4: auth.json is sensitive even unrestricted.
    write_file_access(&data_dir, None);
    let chat4 = app.create_chat(true, "show".into()).await.unwrap();
    settled(&mut rx, &chat4).await;
    let denied = tool_results(&app, &chat4, "call_4");
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0]["isError"], true);
    assert!(result_text(&denied[0]).contains("Access denied"));
    assert!(snapshots(&app, &chat4).is_empty());

    // 5: oversize sparse file rejected by the stat check.
    write_file_access(&data_dir, Some(&[allowed_str]));
    let chat5 = app.create_chat(true, "show".into()).await.unwrap();
    settled(&mut rx, &chat5).await;
    let over = tool_results(&app, &chat5, "call_5");
    assert_eq!(over.len(), 1);
    assert_eq!(over[0]["isError"], true);
    assert!(
        result_text(&over[0]).contains("image exceeds 25 MiB; provide a smaller image"),
        "{}",
        result_text(&over[0])
    );
    assert!(snapshots(&app, &chat5).is_empty());

    // 6: header-crafted 9000px PNG rejected by the dimension cap.
    let chat6 = app.create_chat(true, "show".into()).await.unwrap();
    settled(&mut rx, &chat6).await;
    let huge_res = tool_results(&app, &chat6, "call_6");
    assert_eq!(huge_res.len(), 1);
    assert_eq!(huge_res[0]["isError"], true);
    assert!(
        result_text(&huge_res[0]).contains(
            "Image exceeds 16 megapixels or 8192 pixels per side; provide a smaller image"
        ),
        "{}",
        result_text(&huge_res[0])
    );
    assert!(snapshots(&app, &chat6).is_empty());
}
