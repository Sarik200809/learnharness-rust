//! Byte-image submission ingress end-to-end (faux turns through the
//! real Pi sidecar): admission preparation + persistence shapes.
//! parity: learnharness/src/server/submission-images.ts:20-55,
//! learnharness/src/core/native-messages.ts:212-224,226-233,
//! learnharness/tests/native-input-images.test.ts — spec 03 §1.3
//! step 10. No network, no real keys.

use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use image::{DynamicImage, ImageBuffer, Rgba};
use lh_core::question::QuestionAnswer;
use lh_core::submission_images::{ImageContent, SubmissionImageChannels};
use lh_pi_client::SidecarConfig;
use lh_pi_protocol::{FauxScript, FauxStep};
use lh_server::*;
use serde_json::{json, Value};

fn step(content: Vec<Value>) -> FauxScript {
    FauxScript {
        steps: vec![FauxStep {
            content,
            ..Default::default()
        }],
    }
}

async fn app_with(scripts: Vec<FauxScript>) -> (App, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let config = AppConfig {
        data_dir: dir.path().join("data"),
        auth_file: dir.path().join("auth.json"),
        sidecar: SidecarConfig::discover(),
        faux_scripts: Some(Arc::new(Mutex::new(VecDeque::from(scripts)))),
        job_faux_scripts: None,
        enable_compaction: true,
        enable_extraction: true,
        prepare_stages: None,
    };
    (App::start(config).await.expect("start"), dir)
}

async fn settled(rx: &mut tokio::sync::broadcast::Receiver<AppEvent>, chat: &str) {
    loop {
        match tokio::time::timeout(Duration::from_secs(30), rx.recv())
            .await
            .expect("turn timed out")
            .unwrap()
        {
            AppEvent::TurnSettled { chat_id, error } if chat_id == chat => {
                assert_eq!(error, None);
                return;
            }
            _ => {}
        }
    }
}

fn saved(dir: &tempfile::TempDir, chat: &str) -> Value {
    let text = std::fs::read_to_string(dir.path().join(format!("data/chats/{chat}.json"))).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn saved_text(dir: &tempfile::TempDir, chat: &str) -> String {
    std::fs::read_to_string(dir.path().join(format!("data/chats/{chat}.json"))).unwrap()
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

fn png_image(width: u32, height: u32) -> ImageContent {
    ImageContent::new(lh_media::b64_encode(&png_bytes(width, height)), "image/png")
}

fn probe_call(id: &str) -> Value {
    json!({"type":"toolCall","id":id,"name":"probe","arguments":{
        "question":"What is 2 + 2?",
        "options":[{"label":"3","value":"three"},{"label":"4","value":"four"}],
        "correctAnswer":"four",
        "explanation":"2 + 2 = 4."
    }})
}

// parity: native-messages.ts:212-214,226-233 — text+images persist as
// blocks; already-fit bytes pass through identical (resize-core fast path).
#[tokio::test]
async fn send_with_images_persists_blocks_and_settles() {
    let (app, dir) = app_with(vec![
        step(vec![json!({"type":"text","text":"Hello."})]),
        step(vec![json!({"type":"text","text":"I see it."})]),
    ])
    .await;
    let mut rx = app.subscribe();
    let chat = app
        .create_chat(false, "Teach me sums".into())
        .await
        .unwrap();
    settled(&mut rx, &chat).await;

    let img = png_image(4, 4);
    app.send_message_with_images(&chat, "look at this".into(), vec![img.clone()])
        .await
        .unwrap();
    settled(&mut rx, &chat).await;

    let rec = saved(&dir, &chat);
    let msgs = rec["messages"].as_array().unwrap();
    let roles: Vec<&str> = msgs.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["user", "assistant", "user", "assistant"]);
    // First user message: legacy bare string (no images) — unchanged.
    assert_eq!(msgs[0]["content"], "Teach me sums");
    // Second: text block + image block, exact key order type,data,mimeType.
    let content = msgs[2]["content"].as_array().unwrap();
    assert_eq!(content.len(), 2);
    assert_eq!(content[0], json!({"type":"text","text":"look at this"}));
    let keys: Vec<&str> = content[1]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, ["type", "data", "mimeType"]);
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["data"], img.data);
    assert_eq!(content[1]["mimeType"], "image/png");
}

// parity: native-input-images.test.ts:17-32 — image-only input is valid
// and persists with no text block.
#[tokio::test]
async fn image_only_send_persists_image_block_without_text() {
    let (app, dir) = app_with(vec![
        step(vec![json!({"type":"text","text":"Hello."})]),
        step(vec![json!({"type":"text","text":"Noted."})]),
    ])
    .await;
    let mut rx = app.subscribe();
    let chat = app
        .create_chat(false, "Teach me sums".into())
        .await
        .unwrap();
    settled(&mut rx, &chat).await;

    let img = png_image(3, 3);
    app.send_message_with_images(&chat, String::new(), vec![img.clone()])
        .await
        .unwrap();
    settled(&mut rx, &chat).await;

    let rec = saved(&dir, &chat);
    let msgs = rec["messages"].as_array().unwrap();
    assert_eq!(msgs[2]["content"], json!([img.to_value()]));
}

// parity: submission-images.ts:28,38-39,51 — refusals carry the TS
// messages and append nothing (input kept): data mismatch, BMP
// structural refusal, and blank-without-images.
#[tokio::test]
async fn refusals_keep_input_and_leave_chat_unchanged() {
    let (app, dir) = app_with(vec![step(vec![json!({"type":"text","text":"Hello."})])]).await;
    let mut rx = app.subscribe();
    let chat = app
        .create_chat(false, "Teach me sums".into())
        .await
        .unwrap();
    settled(&mut rx, &chat).await;
    let before = saved_text(&dir, &chat);

    // PNG bytes declared as JPEG: sniff != declared.
    let mismatched = ImageContent::new(lh_media::b64_encode(&png_bytes(4, 4)), "image/jpeg");
    let err = app
        .send_message_with_images(&chat, "look".into(), vec![mismatched])
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "Submitted image bytes do not match their declared format"
    );
    assert_eq!(saved_text(&dir, &chat), before, "nothing appended");

    // BMP is not a submission MIME (plugin-submissions.ts:74).
    let bmp = ImageContent::new("Qk0=", "image/bmp");
    let err = app
        .send_message_with_images(&chat, "look".into(), vec![bmp])
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "Submission images require PNG, JPEG, WebP or GIF native base64 image blocks"
    );
    assert_eq!(saved_text(&dir, &chat), before, "nothing appended");

    // Blank text with no images still refuses (existing text-only law).
    let err = app
        .send_message_with_images(&chat, String::new(), Vec::new())
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "empty message");
    assert_eq!(saved_text(&dir, &chat), before, "nothing appended");
    assert!(!app.is_running(&chat));
}

// parity: native-messages.ts:217-224 — the answer toolResult leads with
// the compact answer text, then labelled channel blocks; empty
// channels are omitted from details.images.
#[tokio::test]
async fn answer_with_images_persists_labelled_tool_result() {
    let (app, dir) = app_with(vec![
        step(vec![probe_call("call_q1")]),
        step(vec![json!({"type":"text","text":"Right, it is 4."})]),
    ])
    .await;
    let mut rx = app.subscribe();
    let chat = app
        .create_chat(false, "Teach me arithmetic".into())
        .await
        .unwrap();
    settled(&mut rx, &chat).await;

    let view = app.view(&chat).unwrap();
    let correct = view
        .items
        .iter()
        .find_map(|i| {
            if let ViewItem::Question(q) = i {
                q.options.iter().find(|o| o.label == "4").map(|o| o.index)
            } else {
                None
            }
        })
        .expect("question option");

    let answer_img = png_image(4, 4);
    let reading_img = png_image(2, 2);
    app.answer_question_with_images(
        &chat,
        "call_q1",
        QuestionAnswer {
            selected: vec![correct],
            confidence: Some(80),
            ..Default::default()
        },
        SubmissionImageChannels {
            answer: vec![answer_img.clone()],
            thinking: vec![],
            reading_thinking: vec![reading_img.clone()],
        },
    )
    .await
    .unwrap();
    settled(&mut rx, &chat).await;

    let rec = saved(&dir, &chat);
    let msgs = rec["messages"].as_array().unwrap();
    let roles: Vec<&str> = msgs.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["user", "assistant", "toolResult", "assistant"]);
    let result = &msgs[2];
    let content = result["content"].as_array().unwrap();
    assert_eq!(content.len(), 5);
    // Block 0 is still the compact answer JSON (unchanged by images).
    let compact: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(compact["kind"], "quiz");
    assert_eq!(compact["correct"], true);
    assert_eq!(content[1], json!({"type":"text","text":"Answer images:"}));
    assert_eq!(content[2]["type"], "image");
    assert_eq!(content[2]["data"], answer_img.data);
    assert_eq!(
        content[3],
        json!({"type":"text","text":"Reading thinking images:"})
    );
    assert_eq!(content[4]["data"], reading_img.data);
    // details.images: non-empty channels only, prepared blocks.
    let details_images = &result["details"]["images"];
    assert_eq!(details_images["answer"][0]["data"], answer_img.data);
    assert_eq!(
        details_images["readingThinking"][0]["data"],
        reading_img.data
    );
    assert!(details_images.get("thinking").is_none());
}
