//! `read` tool image binding end-to-end (teacher registry, faux
//! turns through the real Pi sidecar): sniffed images intercept at
//! execute time and return native image content; text, missing and
//! sensitive paths fall through to lh_agent's read unchanged.
//! parity: learnharness/src/agent/tools/read.ts:119-144,
//! src/agent/tool-execute.ts:162-175,
//! learnharness/tests/agent-image-paths.test.ts:137-175 — spec 02.
//! The non-vision note case needs a text-only catalog model (faux
//! always supports images), so it is unit-tested at the shaping fn
//! in turn.rs (`read_image_nonvision_policy_appends_note_and_omits_block`).
//! No network, no real keys.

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
    json!({"type": "toolCall", "id": id, "name": "read", "arguments": args})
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
            AppEvent::TurnSettled {
                chat_id,
                error,
            } if chat_id == chat => {
                assert_eq!(error, None);
                return;
            }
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

fn tool_results(app: &App, chat: &str, tool_call_id: &str) -> Vec<Value> {
    app.load_chat(chat)
        .unwrap()
        .messages()
        .iter()
        .filter(|m| {
            m["role"] == "toolResult"
                && m["toolName"] == "read"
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

fn final_assistant_text(app: &App, chat: &str) -> String {
    app.load_chat(chat)
        .unwrap()
        .messages()
        .iter()
        .filter(|m| m["role"] == "assistant")
        .last()
        .map(|m| {
            m["content"]
                .as_array()
                .map(|blocks| {
                    blocks
                        .iter()
                        .filter(|b| b["type"] == "text")
                        .filter_map(|b| b["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default()
        })
        .unwrap_or_default()
}

fn canonical(p: &Path) -> String {
    std::fs::canonicalize(p)
        .unwrap()
        .display()
        .to_string()
}

#[tokio::test]
async fn read_image_intercept_end_to_end() {
    // Fixtures first so scripted arguments carry real paths.
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let files_dir = dir.path().join("files");
    std::fs::create_dir_all(&files_dir).unwrap();
    let auth_file = dir.path().join("private").join("auth.json");
    std::fs::create_dir_all(auth_file.parent().unwrap()).unwrap();
    std::fs::write(&auth_file, b"{}").unwrap();

    let png = png_bytes(24, 16);
    let png_path = files_dir.join("diagram.png");
    std::fs::write(&png_path, &png).unwrap();
    // Same PNG bytes under a text extension: sniff wins (TS
    // agent-image-paths.test.ts:137-153).
    let txt_png_path = files_dir.join("lecture-notes.txt");
    std::fs::write(&txt_png_path, &png).unwrap();
    // Valid signature/IHDR, missing pixel data (TS :155-166).
    let corrupt_path = files_dir.join("corrupt.png");
    std::fs::write(&corrupt_path, &png[..33]).unwrap();
    let text_path = files_dir.join("plain.txt");
    std::fs::write(&text_path, "alpha\nbeta").unwrap();

    let expected_b64 = lh_media::b64_encode(&png);
    let scripts = vec![
        script_with(vec![tool_call(
            "call_1",
            json!({"path": canonical(&png_path)}),
        )]),
        script_with(vec![tool_call(
            "call_2",
            json!({"path": canonical(&txt_png_path)}),
        )]),
        script_with(vec![tool_call(
            "call_3",
            json!({"path": canonical(&corrupt_path)}),
        )]),
        script_with(vec![tool_call(
            "call_4",
            json!({"path": canonical(&text_path)}),
        )]),
        script_with(vec![tool_call(
            "call_5",
            json!({"path": auth_file.display().to_string()}),
        )]),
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

    // 1: vision faux read of a .png — text line first, then the
    // already-fit image block byte-identical; details null
    // (tool-execute.ts:163-174: read sets no details).
    let chat1 = app.create_chat(false, "read the diagram".into()).await.unwrap();
    settled(&mut rx, &chat1).await;
    let results = tool_results(&app, &chat1, "call_1");
    assert_eq!(results.len(), 1);
    let result = &results[0];
    assert!(result["isError"].as_bool() != Some(true));
    assert_eq!(result["details"], json!(null));
    let content = result["content"].as_array().unwrap();
    assert_eq!(content.len(), 2);
    assert_eq!(
        content[0],
        json!({"type": "text", "text": "Read image file [image/png]"})
    );
    let keys: Vec<&str> = content[1]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, ["type", "data", "mimeType"]);
    assert_eq!(content[1]["mimeType"], "image/png");
    assert_eq!(content[1]["data"], expected_b64);
    assert_eq!(final_assistant_text(&app, &chat1), "Done.");

    // 2: image bytes under .txt still intercept (sniff wins).
    let chat2 = app
        .create_chat(false, "read the notes".into())
        .await
        .unwrap();
    settled(&mut rx, &chat2).await;
    let results = tool_results(&app, &chat2, "call_2");
    assert_eq!(results.len(), 1);
    let content = results[0]["content"].as_array().unwrap();
    assert_eq!(content.len(), 2);
    assert_eq!(
        content[0],
        json!({"type": "text", "text": "Read image file [image/png]"})
    );
    assert_eq!(content[1]["data"], expected_b64);
    assert_eq!(content[1]["mimeType"], "image/png");

    // 3: corrupt recognised image — omission text only, no image
    // block, not an error; the turn continues.
    let chat3 = app.create_chat(false, "read it".into()).await.unwrap();
    settled(&mut rx, &chat3).await;
    let results = tool_results(&app, &chat3, "call_3");
    assert_eq!(results.len(), 1);
    let result = &results[0];
    assert!(result["isError"].as_bool() != Some(true));
    assert_eq!(
        result_text(result),
        "Read image file [image/png]\n[Image omitted: could not be resized below the inline image size limit.]"
    );
    assert_eq!(result["content"].as_array().unwrap().len(), 1);
    assert_eq!(final_assistant_text(&app, &chat3), "Done.");

    // 4: text file falls through to lh_agent's read untouched.
    let chat4 = app.create_chat(false, "read the text".into()).await.unwrap();
    settled(&mut rx, &chat4).await;
    let results = tool_results(&app, &chat4, "call_4");
    assert_eq!(results.len(), 1);
    let result = &results[0];
    assert!(result["isError"].as_bool() != Some(true));
    assert_eq!(
        result["content"],
        json!([{"type": "text", "text": "alpha\nbeta"}])
    );

    // 5: sensitive auth.json falls through to lh_agent's guard —
    // error result, no image, nothing leaked.
    let chat5 = app.create_chat(false, "read it".into()).await.unwrap();
    settled(&mut rx, &chat5).await;
    let results = tool_results(&app, &chat5, "call_5");
    assert_eq!(results.len(), 1);
    let result = &results[0];
    assert_eq!(result["isError"], true);
    assert!(
        result_text(result).contains("Access denied"),
        "{}",
        result_text(result)
    );
    assert!(
        result_text(result).contains("protected location"),
        "{}",
        result_text(result)
    );
    assert_eq!(result["content"].as_array().unwrap().len(), 1);
    assert_eq!(final_assistant_text(&app, &chat5), "Done.");
}
