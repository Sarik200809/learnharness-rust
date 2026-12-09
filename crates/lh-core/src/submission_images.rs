//! Byte-image submission transport types, structural validation and
//! the admission policy key.
//!
//! parity: `learnharness/src/core/plugin-submissions.ts:73-114`
//! (`preparePluginSubmissionImage` / `validatePluginSubmissionImageArray`
//! structural law), `learnharness/src/server/submission-images.ts:12-16`
//! (the policy-key tuple), `learnharness/src/core/native-messages.ts:212-224`
//! (`nativeInlineImageContent` / `nativeAnswerContent` persistence shapes)
//! — spec 03 §1.3 step 10 (submission image preparation).
//!
//! Structural validation only: byte sniffing / resizing belongs to the
//! server admission (`lh-server`), exactly as TS splits
//! `plugin-submissions.ts` (browser-safe) from `submission-images.ts`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// TS `ImageContent` (`@earendil-works/pi-ai`): a native base64 image
/// block. Serialized key order is exactly `type`, `data`, `mimeType`
/// (the order `preparePluginSubmissionImage` mints, plugin-submissions.ts:105).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageContent {
    #[serde(rename = "type")]
    pub kind: String,
    pub data: String,
    #[serde(rename = "mimeType")]
    pub mime_type: String,
}

impl ImageContent {
    pub fn new(data: impl Into<String>, mime_type: impl Into<String>) -> Self {
        Self {
            kind: "image".to_string(),
            data: data.into(),
            mime_type: mime_type.into(),
        }
    }

    /// The block as a JSON value with keys in `type`, `data`, `mimeType`
    /// order (serde_json's `preserve_order` map keeps insertion order).
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("type".to_string(), Value::String(self.kind.clone()));
        m.insert("data".to_string(), Value::String(self.data.clone()));
        m.insert(
            "mimeType".to_string(),
            Value::String(self.mime_type.clone()),
        );
        Value::Object(m)
    }
}

/// TS `imageMimeTypes` (plugin-submissions.ts:74): PNG/JPEG/WebP/GIF
/// only — BMP is sniffable for file reads but never a submission block.
pub const SUBMISSION_IMAGE_MIME_TYPES: [&str; 4] =
    ["image/png", "image/jpeg", "image/webp", "image/gif"];

const BASE64_ALPHABET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn alphabet_index(b: u8) -> Option<u32> {
    BASE64_ALPHABET
        .bytes()
        .position(|c| c == b)
        .map(|i| i as u32)
}

/// The TS regex shape (plugin-submissions.ts:75):
/// `^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$`
/// — whole-string standard alphabet, length a multiple of 4, padding
/// only as a final `==` or `=` (never whitespace, never mid-string).
fn base64_shape_ok(data: &str) -> bool {
    let bytes = data.as_bytes();
    if bytes.len() % 4 != 0 {
        return false;
    }
    let padding = bytes.iter().rev().take_while(|&&b| b == b'=').count();
    if padding > 2 {
        return false;
    }
    bytes[..bytes.len() - padding]
        .iter()
        .all(|&b| alphabet_index(b).is_some())
}

/// TS padding-bits law (plugin-submissions.ts:104): the unused bits of
/// the last full quad character must be zero, so a decode followed by a
/// re-encode reproduces the input exactly (canonical base64).
fn base64_padding_bits_ok(data: &str) -> bool {
    let bytes = data.as_bytes();
    let idx = |i: usize| alphabet_index(bytes[i]).unwrap_or(0);
    if data.ends_with("==") {
        // `data.at(-3)` — a `==` ending implies len >= 4 here (shape-checked).
        bytes.len() >= 3 && (idx(bytes.len() - 3) & 15) == 0
    } else if data.ends_with('=') {
        bytes.len() >= 2 && (idx(bytes.len() - 2) & 3) == 0
    } else {
        true
    }
}

/// Structural validation of one submitted image block. TS:
/// `preparePluginSubmissionImage` (plugin-submissions.ts:98-106) —
/// exact key set `{type, data, mimeType}`, `type === "image"`, MIME in
/// the PNG/JPEG/WebP/GIF allowlist, non-empty canonical base64 data
/// (regex shape + zero padding bits). Error strings verbatim.
pub fn validate_submission_image(value: &Value) -> Result<ImageContent, String> {
    let item = value.as_object().ok_or("Submission must contain objects")?;
    // TS `keys(item, ["type", "data", "mimeType"])`: any extra or
    // missing key refuses (plugin-submissions.ts:81-83).
    if item.len() != 3
        || !item.contains_key("type")
        || !item.contains_key("data")
        || !item.contains_key("mimeType")
    {
        return Err("Unexpected or missing submission fields".to_string());
    }
    let data = item.get("data").and_then(Value::as_str);
    let mime_type = item.get("mimeType").and_then(Value::as_str);
    let shape_ok = item.get("type").and_then(Value::as_str) == Some("image")
        && mime_type.is_some_and(|m| SUBMISSION_IMAGE_MIME_TYPES.contains(&m))
        && data.is_some_and(|d| !d.is_empty() && base64_shape_ok(d));
    if !shape_ok {
        return Err(
            "Submission images require PNG, JPEG, WebP or GIF native base64 image blocks"
                .to_string(),
        );
    }
    // Shape passed, so `data` is a non-empty string (checked above).
    let data = data.expect("shape check implies string data");
    if !base64_padding_bits_ok(data) {
        return Err("Submission image data must be canonical base64".to_string());
    }
    Ok(ImageContent::new(
        data.to_string(),
        mime_type
            .expect("shape check implies string mimeType")
            .to_string(),
    ))
}

/// TS `validatePluginSubmissionImageArray` (plugin-submissions.ts:112-114):
/// the value must be an array of image blocks.
pub fn validate_submission_image_array(value: &Value) -> Result<Vec<ImageContent>, String> {
    let arr = value
        .as_array()
        .ok_or("Submission images must be an array")?;
    arr.iter().map(validate_submission_image).collect()
}

/// The optional image channels riding an answer submission. TS:
/// `PluginSubmissionImages` (plugin-submissions.ts:23-27) — `answer`,
/// `thinking`, `readingThinking`; empty channels are omitted on write.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmissionImageChannels {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answer: Vec<ImageContent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub thinking: Vec<ImageContent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reading_thinking: Vec<ImageContent>,
}

impl SubmissionImageChannels {
    pub fn is_empty(&self) -> bool {
        self.answer.is_empty() && self.thinking.is_empty() && self.reading_thinking.is_empty()
    }

    /// Non-empty channels in the TS label order (`nativeAnswerContent`,
    /// native-messages.ts:219): answer, thinking, readingThinking.
    pub fn labelled<'a>(&'a self) -> Vec<(&'static str, &'a [ImageContent])> {
        let mut out = Vec::new();
        if !self.answer.is_empty() {
            out.push(("Answer images", self.answer.as_slice()));
        }
        if !self.thinking.is_empty() {
            out.push(("Question thinking images", self.thinking.as_slice()));
        }
        if !self.reading_thinking.is_empty() {
            out.push(("Reading thinking images", self.reading_thinking.as_slice()));
        }
        out
    }
}

/// TS `DEFAULT_OPTIONS` (`resize-core.mjs:12-17`): the resize envelope
/// defaults a model without `inputLimits.images.resize` falls back to.
/// `maxBytes` is `4.5 * 1024 * 1024` of base64 (`resize-core.mjs:11`).
pub const DEFAULT_MAX_WIDTH: u32 = 2000;
pub const DEFAULT_MAX_HEIGHT: u32 = 2000;
pub const DEFAULT_MAX_BYTES_BASE64: u64 = 4_718_592;
pub const DEFAULT_JPEG_QUALITY: u8 = 80;

/// Admission policy for submission images: ONLY the tuple TS captures
/// for the stale recheck (`submissionImagePolicyKey`,
/// submission-images.ts:12-16), never a second model resolver.
/// `None` resize fields mirror TS `undefined` (the resize core's
/// defaults fill them at processing time).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmissionImagePolicy {
    pub provider: String,
    pub id: String,
    pub supports_image: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jpeg_quality: Option<u8>,
}

impl SubmissionImagePolicy {
    pub fn new(provider: impl Into<String>, id: impl Into<String>, supports_image: bool) -> Self {
        Self {
            provider: provider.into(),
            id: id.into(),
            supports_image,
            max_width: None,
            max_height: None,
            max_bytes: None,
            jpeg_quality: None,
        }
    }

    /// The TS key verbatim: `JSON.stringify([provider, id,
    /// input.includes("image"), resize?.maxWidth, resize?.maxHeight,
    /// resize?.maxBytes, resize?.jpegQuality])` — `undefined` slots
    /// serialize as `null` in a JSON array.
    pub fn policy_key(&self) -> String {
        fn slot<T: serde::Serialize>(v: &Option<T>) -> Value {
            match v {
                Some(v) => serde_json::to_value(v).unwrap_or(Value::Null),
                None => Value::Null,
            }
        }
        serde_json::json!([
            self.provider,
            self.id,
            self.supports_image,
            slot(&self.max_width),
            slot(&self.max_height),
            slot(&self.max_bytes),
            slot(&self.jpeg_quality),
        ])
        .to_string()
    }

    /// Effective resize limits: the model envelope fields over the TS
    /// defaults (`{...DEFAULT_OPTIONS, ...options}`, resize-core.mjs:40).
    pub fn effective_max_width(&self) -> u32 {
        self.max_width.unwrap_or(DEFAULT_MAX_WIDTH)
    }
    pub fn effective_max_height(&self) -> u32 {
        self.max_height.unwrap_or(DEFAULT_MAX_HEIGHT)
    }
    pub fn effective_max_bytes_base64(&self) -> u64 {
        self.max_bytes.unwrap_or(DEFAULT_MAX_BYTES_BASE64)
    }
    pub fn effective_jpeg_quality(&self) -> u8 {
        self.jpeg_quality.unwrap_or(DEFAULT_JPEG_QUALITY)
    }
}

/// TS `nativeInlineImageContent` (native-messages.ts:212-214): legacy
/// text-only storage stays a bare string; explicit images become
/// native blocks (the text block only when the text is non-empty).
pub fn inline_image_content(text: &str, images: &[ImageContent]) -> Value {
    if images.is_empty() {
        return Value::String(text.to_string());
    }
    let mut blocks: Vec<Value> = Vec::with_capacity(images.len() + 1);
    if !text.is_empty() {
        blocks.push(serde_json::json!({ "type": "text", "text": text }));
    }
    blocks.extend(images.iter().map(ImageContent::to_value));
    Value::Array(blocks)
}

/// TS `newUserMessage` (native-messages.ts:226-233) with images: the
/// saved learner message (`{id, role, content, timestamp}`).
pub fn user_message_with_images(
    id: String,
    text: &str,
    images: &[ImageContent],
    timestamp: i64,
) -> Value {
    serde_json::json!({
        "id": id,
        "role": "user",
        "content": inline_image_content(text, images),
        "timestamp": timestamp,
    })
}

/// TS `nativeAnswerContent` (native-messages.ts:217-224): the compact
/// answer text is always the first block; each non-empty image channel
/// follows under its label text block.
pub fn native_answer_content(answer_text: &str, images: Option<&SubmissionImageChannels>) -> Value {
    let mut content: Vec<Value> = vec![serde_json::json!({ "type": "text", "text": answer_text })];
    if let Some(channels) = images {
        for (label, channel_images) in channels.labelled() {
            content.push(serde_json::json!({ "type": "text", "text": format!("{label}:") }));
            content.extend(channel_images.iter().map(ImageContent::to_value));
        }
    }
    Value::Array(content)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // parity: learnharness/src/core/plugin-submissions.ts:98-106
    #[test]
    fn validate_accepts_canonical_blocks_in_exact_key_order() {
        let img = validate_submission_image(&json!({
            "type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png"
        }))
        .unwrap();
        assert_eq!(img.kind, "image");
        assert_eq!(img.mime_type, "image/png");
        // Serialized keys are exactly type,data,mimeType in that order.
        let v = serde_json::to_value(&img).unwrap();
        let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, ["type", "data", "mimeType"]);
        assert_eq!(
            serde_json::to_string(&img).unwrap(),
            r#"{"type":"image","data":"iVBORw0KGgo=","mimeType":"image/png"}"#
        );
        // to_value agrees with serde.
        assert_eq!(img.to_value(), v);
    }

    // parity: plugin-submissions.ts:74,100-101 — BMP and other MIMEs refuse;
    // extra/missing keys refuse; wrong type refuses.
    #[test]
    fn validate_rejects_bmp_extra_keys_and_wrong_type() {
        let bmp = json!({"type":"image","data":"Qk0=","mimeType":"image/bmp"});
        assert_eq!(
            validate_submission_image(&bmp).unwrap_err(),
            "Submission images require PNG, JPEG, WebP or GIF native base64 image blocks"
        );
        let extra = json!({"type":"image","data":"Qk0=","mimeType":"image/png","url":"x"});
        assert_eq!(
            validate_submission_image(&extra).unwrap_err(),
            "Unexpected or missing submission fields"
        );
        let missing = json!({"type":"image","mimeType":"image/png"});
        assert_eq!(
            validate_submission_image(&missing).unwrap_err(),
            "Unexpected or missing submission fields"
        );
        let wrong_type = json!({"type":"text","data":"Qk0=","mimeType":"image/png"});
        assert!(validate_submission_image(&wrong_type).is_err());
        assert_eq!(
            validate_submission_image(&json!(["not", "object"])).unwrap_err(),
            "Submission must contain objects"
        );
        // Empty data and whitespace/non-alphabet data refuse (regex shape).
        for data in ["", "a b=", "####", "QQ"] {
            let v = json!({"type":"image","data":data,"mimeType":"image/png"});
            assert_eq!(
                validate_submission_image(&v).unwrap_err(),
                "Submission images require PNG, JPEG, WebP or GIF native base64 image blocks",
                "data={data:?}"
            );
        }
    }

    // parity: plugin-submissions.ts:102-104 — padding bits must be zero.
    #[test]
    fn validate_rejects_non_canonical_padding_bits() {
        // "AB==" decodes to one byte 0x00 but B's low 4 bits are 0001:
        // re-encoding would give "AA==", so the input is not canonical.
        let v = json!({"type":"image","data":"AB==","mimeType":"image/png"});
        assert_eq!(
            validate_submission_image(&v).unwrap_err(),
            "Submission image data must be canonical base64"
        );
        // Single `=`: second-from-last char index & 3 must be 0 ("AB=" is
        // shape-invalid; "AAB=" has B=1 -> &3 != 0).
        let v = json!({"type":"image","data":"AAB=","mimeType":"image/png"});
        assert_eq!(
            validate_submission_image(&v).unwrap_err(),
            "Submission image data must be canonical base64"
        );
        // Canonical forms pass: "AA==" (0), "AAA=" (0), unpadded "AAAA".
        for data in ["AA==", "AAA=", "AAAA", "iVBORw0KGgo="] {
            let v = json!({"type":"image","data":data,"mimeType":"image/png"});
            assert!(validate_submission_image(&v).is_ok(), "data={data}");
        }
    }

    // parity: plugin-submissions.ts:107-114 — array law.
    #[test]
    fn validate_array_requires_an_array_of_blocks() {
        assert_eq!(
            validate_submission_image_array(&json!("diagram.png")).unwrap_err(),
            "Submission images must be an array"
        );
        let ok = validate_submission_image_array(&json!([
            {"type":"image","data":"AAAA","mimeType":"image/gif"}
        ]))
        .unwrap();
        assert_eq!(ok.len(), 1);
        assert_eq!(ok[0].mime_type, "image/gif");
    }

    // parity: learnharness/src/server/submission-images.ts:12-16 — the
    // JSON.stringify tuple key, undefined resize slots as null.
    #[test]
    fn policy_key_mirrors_ts_tuple() {
        let bare = SubmissionImagePolicy::new("p", "m", true);
        assert_eq!(bare.policy_key(), r#"["p","m",true,null,null,null,null]"#);
        let mut sized = SubmissionImagePolicy::new("openai", "gpt-x", false);
        sized.max_width = Some(1600);
        sized.max_height = Some(1700);
        sized.max_bytes = Some(2_000_000);
        sized.jpeg_quality = Some(85);
        assert_eq!(
            sized.policy_key(),
            r#"["openai","gpt-x",false,1600,1700,2000000,85]"#
        );
        // Defaults are the resize-core.mjs DEFAULT_OPTIONS.
        assert_eq!(bare.effective_max_width(), 2000);
        assert_eq!(bare.effective_max_height(), 2000);
        assert_eq!(bare.effective_max_bytes_base64(), 4_718_592);
        assert_eq!(bare.effective_jpeg_quality(), 80);
        assert_eq!(sized.effective_max_width(), 1600);
    }

    // parity: native-messages.ts:212-214,217-224 — persistence shapes.
    #[test]
    fn persistence_shapes_match_native_messages() {
        // Text-only stays a bare string (legacy storage unchanged).
        assert_eq!(inline_image_content("hi", &[]), json!("hi"));
        let img = ImageContent::new("AAAA", "image/png");
        // Image-only: no text block.
        assert_eq!(
            inline_image_content("", &[img.clone()]),
            json!([{"type":"image","data":"AAAA","mimeType":"image/png"}])
        );
        // Text + images: text block first.
        assert_eq!(
            inline_image_content("look", &[img.clone()]),
            json!([
                {"type":"text","text":"look"},
                {"type":"image","data":"AAAA","mimeType":"image/png"}
            ])
        );
        // User message envelope.
        let msg = user_message_with_images("msg_1".into(), "", &[img.clone()], 7);
        assert_eq!(msg["role"], "user");
        assert_eq!(msg["id"], "msg_1");
        assert_eq!(msg["timestamp"], 7);
        // Answer content: compact text first, labelled channels after,
        // empty channels omitted.
        let channels = SubmissionImageChannels {
            answer: vec![img.clone()],
            thinking: vec![],
            reading_thinking: vec![img.clone()],
        };
        assert_eq!(
            native_answer_content("compact", Some(&channels)),
            json!([
                {"type":"text","text":"compact"},
                {"type":"text","text":"Answer images:"},
                {"type":"image","data":"AAAA","mimeType":"image/png"},
                {"type":"text","text":"Reading thinking images:"},
                {"type":"image","data":"AAAA","mimeType":"image/png"}
            ])
        );
        assert_eq!(
            native_answer_content("compact", None),
            json!([{"type":"text","text":"compact"}])
        );
    }
}
