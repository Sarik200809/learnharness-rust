//! Saved plugin-question authority reads. TS: `src/core/plugin-questions.ts`
//! (`readPluginQuestionMessageAnnotation`, `readPluginQuestionAnswer`,
//! `readPluginQuestionCancellation`, `samePluginQuestionOccurrence`,
//! `occurrenceOf`/`identityOf`) and `src/core/plugin-problems.ts`
//! (`readPluginProblemSubmission`), plus the submission-image validation
//! in `src/core/plugin-submissions.ts` those reads depend on. Spec 03 §3.3.
//!
//! B1 scope: only the reads the compaction plan fold and the
//! `toLlmMessages` dangling-call repair consume. Two TS validations are
//! approximated structurally (documented at the sites): JSON-Schema
//! preparation/checking (`preparePluginQuestionSchema`/`checkPluginSchema`)
//! is reduced to shape checks, since saved records always carry schemas
//! the TS writer already prepared; `Date.parse` is reduced to the ISO
//! forms saved data actually contains (`toISOString()` output).

use serde_json::{json, Value};

use crate::citations::is_js_whitespace;

/// `2^53 - 1`: JS `Number.isSafeInteger` bound.
pub const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

fn is_record(v: &Value) -> bool {
    v.is_object()
}

fn own(v: &Value, key: &str) -> bool {
    v.as_object().is_some_and(|o| o.contains_key(key))
}

/// TS `text()`: a string whose trim is non-empty.
fn text_value(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

/// A JS safe non-negative integer held in a JSON number.
fn safe_nonneg_int(v: &Value) -> Option<u64> {
    let n = v.as_f64()?;
    if n.is_finite() && n.fract() == 0.0 && n >= 0.0 && n <= MAX_SAFE_INTEGER as f64 {
        Some(n as u64)
    } else {
        None
    }
}

fn version_ok(v: &Value) -> bool {
    safe_nonneg_int(v).is_some_and(|n| n > 0)
}

/// TS `localId`: `/^[A-Za-z0-9_-]{1,128}$/`.
fn local_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// TS `pluginId`: `/^[a-z0-9]+(?:-[a-z0-9]+)*$/`.
fn plugin_id_ok(s: &str) -> bool {
    !s.is_empty()
        && s.split('-').all(|seg| {
            !seg.is_empty()
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

/// An exact native tool-call occurrence.
/// TS: `PluginQuestionOccurrence` in `src/core/plugin-questions.ts:77-82`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginQuestionOccurrence {
    pub message_id: String,
    pub content_index: usize,
    pub tool_call_id: String,
    pub tool_name: String,
}

/// TS: `occurrenceOf` in `src/core/plugin-questions.ts:422-425`.
pub fn occurrence_of(value: &Value) -> Option<PluginQuestionOccurrence> {
    if !is_record(value) {
        return None;
    }
    let content_index = safe_nonneg_int(value.get("contentIndex")?)?;
    Some(PluginQuestionOccurrence {
        message_id: value.get("messageId")?.as_str()?.to_string(),
        content_index: usize::try_from(content_index).ok()?,
        tool_call_id: value.get("toolCallId")?.as_str()?.to_string(),
        tool_name: value.get("toolName")?.as_str()?.to_string(),
    })
    .filter(|o| {
        text_value(Some(&json!(o.message_id)))
            && text_value(Some(&json!(o.tool_call_id)))
            && text_value(Some(&json!(o.tool_name)))
    })
}

/// Field-wise equality on raw JSON occurrence values (the TS
/// `samePluginQuestionOccurrence` compares fields, tolerating malformed
/// shapes by simply not matching).
fn occurrence_fields_equal(a: &Value, b: &PluginQuestionOccurrence) -> bool {
    a.get("messageId").and_then(Value::as_str) == Some(b.message_id.as_str())
        && safe_nonneg_int(a.get("contentIndex").unwrap_or(&Value::Null))
            == Some(b.content_index as u64)
        && a.get("toolCallId").and_then(Value::as_str) == Some(b.tool_call_id.as_str())
        && a.get("toolName").and_then(Value::as_str) == Some(b.tool_name.as_str())
}

/// TS: `samePluginQuestionOccurrence` in
/// `src/core/plugin-questions.ts:179-181`.
pub fn same_occurrence(a: &PluginQuestionOccurrence, b: &PluginQuestionOccurrence) -> bool {
    a.message_id == b.message_id
        && a.content_index == b.content_index
        && a.tool_call_id == b.tool_call_id
        && a.tool_name == b.tool_name
}

/// The identity recoverable from a possibly-unreadable annotation.
/// TS: the `identity` half of `PluginQuestionAnnotationRead["unreadable"]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginQuestionIdentity {
    pub question_id: String,
    pub occurrence: PluginQuestionOccurrence,
    pub plugin_id: String,
    pub type_id: String,
    pub contract_version: u64,
}

/// A visibility-only annotation (never grants pending authority).
/// TS: `PluginQuestionAttempt` in `src/core/plugin-questions.ts:84-92`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginQuestionAttempt {
    pub protocol_version: u64,
    pub requires_grading: bool,
    pub plugin_id: String,
    pub type_id: String,
    pub label: String,
    pub variant: String,
}

/// A fully readable posed annotation. TS: `PluginQuestionSnapshot` in
/// `src/core/plugin-questions.ts:93-102` (schemas retained verbatim;
/// the B1 seam reads only identity/variant/input/showThinking).
#[derive(Debug, Clone, PartialEq)]
pub struct PluginQuestionSnapshot {
    pub protocol_version: u64,
    pub requires_grading: bool,
    pub plugin_id: String,
    pub type_id: String,
    pub label: String,
    pub variant: String,
    pub question_id: String,
    pub occurrence: PluginQuestionOccurrence,
    pub contract_version: u64,
    pub input: Value,
    pub show_thinking: bool,
    pub requires_answer_refinement: bool,
}

/// TS: `PluginQuestionAnnotationRead` in
/// `src/core/plugin-questions.ts:118-126` (the `binding` arm is not
/// consumed by the B1 seams and is not carried).
#[derive(Debug, Clone, PartialEq)]
pub enum PluginQuestionAnnotationRead {
    Absent,
    Attempt {
        attempt: PluginQuestionAttempt,
    },
    Posed {
        snapshot: PluginQuestionSnapshot,
    },
    Unreadable {
        identity: Option<PluginQuestionIdentity>,
    },
}

/// TS: `identityOf` in `src/core/plugin-questions.ts:426-431`.
fn identity_of(
    value: &Value,
    expected: Option<&PluginQuestionOccurrence>,
) -> Option<PluginQuestionIdentity> {
    if !is_record(value) || !text_value(value.get("questionId")) {
        return None;
    }
    let plugin_id = value.get("pluginId")?.as_str()?;
    if !plugin_id_ok(plugin_id) {
        return None;
    }
    let type_id = value.get("typeId")?.as_str()?;
    if !local_id(type_id) {
        return None;
    }
    if !version_ok(value.get("contractVersion")?) {
        return None;
    }
    let occurrence = occurrence_of(value.get("occurrence")?)?;
    if let Some(expected) = expected {
        if !same_occurrence(&occurrence, expected) {
            return None;
        }
    }
    Some(PluginQuestionIdentity {
        question_id: value["questionId"].as_str()?.to_string(),
        occurrence,
        plugin_id: plugin_id.to_string(),
        type_id: type_id.to_string(),
        contract_version: safe_nonneg_int(&value["contractVersion"])?,
    })
}

const SNAPSHOT_FIELDS: [&str; 8] = [
    "questionId",
    "occurrence",
    "contractVersion",
    "input",
    "questionSchema",
    "answerSchema",
    "showThinking",
    "requiresAnswerRefinement",
];

/// The teach/probe parameters wrapper check (`validateInput` +
/// `parametersFor` in TS): required keys, no extras, `question`/`nodeId`
/// carry a non-whitespace char, teach `type` is predict/check. The
/// payload's own question-schema validation is the documented B1
/// approximation (saved payloads were validated before saving).
fn input_wrapper_ok(input: &Value, variant: &str) -> bool {
    let Some(obj) = input.as_object() else {
        return false;
    };
    let has_non_ws = |v: &Value| {
        v.as_str()
            .is_some_and(|s| s.chars().any(|c| !is_js_whitespace(c)))
    };
    let allowed: &[&str] = if variant == "teach" {
        &["question", "payload", "type", "nodeId"]
    } else {
        &["question", "payload"]
    };
    if obj.keys().any(|k| !allowed.contains(&k.as_str())) {
        return false;
    }
    if !allowed.iter().all(|k| obj.contains_key(*k)) {
        return false;
    }
    let Some(question) = obj.get("question") else {
        return false;
    };
    if !has_non_ws(question) {
        return false;
    }
    if variant == "teach" {
        if !matches!(
            obj.get("type").and_then(Value::as_str),
            Some("predict" | "check")
        ) {
            return false;
        }
        let Some(node_id) = obj.get("nodeId") else {
            return false;
        };
        if !has_non_ws(node_id) {
            return false;
        }
    }
    true
}

/// TS: `readAnnotation` in `src/core/plugin-questions.ts:433-464`.
fn read_annotation(
    value: &Value,
    expected: Option<&PluginQuestionOccurrence>,
) -> PluginQuestionAnnotationRead {
    let identity = identity_of(value, expected);
    let unreadable = || PluginQuestionAnnotationRead::Unreadable {
        identity: identity.clone(),
    };
    if !is_record(value) {
        return unreadable();
    }
    let protocol_version = match safe_nonneg_int(&value["protocolVersion"]) {
        Some(1) => 1,
        Some(2) => 2,
        _ => return unreadable(),
    };
    let plugin_id_ok = value
        .get("pluginId")
        .and_then(Value::as_str)
        .is_some_and(plugin_id_ok);
    let type_id_ok = value
        .get("typeId")
        .and_then(Value::as_str)
        .is_some_and(local_id);
    let variant = value.get("variant").and_then(Value::as_str).unwrap_or("");
    if !plugin_id_ok
        || !type_id_ok
        || !text_value(value.get("label"))
        || !matches!(variant, "probe" | "teach")
    {
        return unreadable();
    }
    let requires_grading = if protocol_version == 2 {
        if value.get("requiresGrading") != Some(&Value::Bool(true)) {
            return unreadable();
        }
        true
    } else {
        if own(value, "requiresGrading") {
            return unreadable();
        }
        false
    };
    let attempt = PluginQuestionAttempt {
        protocol_version,
        requires_grading,
        plugin_id: value["pluginId"].as_str().unwrap_or_default().to_string(),
        type_id: value["typeId"].as_str().unwrap_or_default().to_string(),
        label: value["label"].as_str().unwrap_or_default().to_string(),
        variant: variant.to_string(),
    };
    if !SNAPSHOT_FIELDS.iter().any(|k| own(value, k)) {
        return PluginQuestionAnnotationRead::Attempt { attempt };
    }
    let Some(identity) = &identity else {
        return unreadable();
    };
    let (Some(show_thinking), Some(requires_answer_refinement)) = (
        value.get("showThinking").and_then(Value::as_bool),
        value
            .get("requiresAnswerRefinement")
            .and_then(Value::as_bool),
    ) else {
        return unreadable();
    };
    // Schema preparation (`preparePluginQuestionSchema`) — approximated:
    // both schemas must be present and be a JSON-schema object or boolean.
    let schema_ok = |key: &str| {
        matches!(
            value.get(key),
            Some(Value::Object(_)) | Some(Value::Bool(_))
        )
    };
    if !schema_ok("questionSchema") || !schema_ok("answerSchema") {
        return unreadable();
    }
    if !input_wrapper_ok(&value["input"], variant) {
        return unreadable();
    }
    PluginQuestionAnnotationRead::Posed {
        snapshot: PluginQuestionSnapshot {
            protocol_version: attempt.protocol_version,
            requires_grading: attempt.requires_grading,
            plugin_id: attempt.plugin_id,
            type_id: attempt.type_id,
            label: attempt.label,
            variant: attempt.variant,
            question_id: identity.question_id.clone(),
            occurrence: identity.occurrence.clone(),
            contract_version: identity.contract_version,
            input: value["input"].clone(),
            show_thinking,
            requires_answer_refinement,
        },
    }
}

/// TS: `readPluginQuestionMessageAnnotation` in
/// `src/core/plugin-questions.ts:163-165` over `readMessageAnnotation`
/// at :465-475.
pub fn read_plugin_question_message_annotation(
    message: &Value,
    content_index: usize,
) -> PluginQuestionAnnotationRead {
    let unreadable_none = PluginQuestionAnnotationRead::Unreadable { identity: None };
    if !is_record(message) || !own(message, "lhQuestions") {
        return PluginQuestionAnnotationRead::Absent;
    }
    let map = &message["lhQuestions"];
    if !is_record(map) {
        return unreadable_none;
    }
    let key = content_index.to_string();
    if !own(map, &key) {
        return PluginQuestionAnnotationRead::Absent;
    }
    if message.get("role").and_then(Value::as_str) != Some("assistant")
        || !text_value(message.get("id"))
        || !message.get("content").is_some_and(Value::is_array)
    {
        return unreadable_none;
    }
    let content = message["content"].as_array().unwrap();
    let Some(call) = content.get(content_index) else {
        return unreadable_none;
    };
    if !is_record(call)
        || call.get("type").and_then(Value::as_str) != Some("toolCall")
        || !text_value(call.get("id"))
        || !text_value(call.get("name"))
    {
        return unreadable_none;
    }
    let expected = PluginQuestionOccurrence {
        message_id: message["id"].as_str().unwrap_or_default().to_string(),
        content_index,
        tool_call_id: call["id"].as_str().unwrap_or_default().to_string(),
        tool_name: call["name"].as_str().unwrap_or_default().to_string(),
    };
    match read_annotation(&map[&key], Some(&expected)) {
        PluginQuestionAnnotationRead::Absent => unreadable_none,
        other => other,
    }
}

/// The three learner image channels of a plugin-question answer.
/// TS: `PluginSubmissionImages` in `src/core/plugin-submissions.ts:23-27`
/// (validated/normalized image blocks, empty channels omitted).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PluginSubmissionImages {
    pub answer: Vec<Value>,
    pub thinking: Vec<Value>,
    pub reading_thinking: Vec<Value>,
}

/// Canonical base64 (`preparePluginSubmissionImage`'s regex plus the
/// zero padding-bits rule, `plugin-submissions.ts:98-106`).
fn canonical_base64(data: &str) -> bool {
    let bytes = data.as_bytes();
    if bytes.is_empty() || bytes.len() % 4 != 0 {
        return false;
    }
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let idx = |b: u8| alphabet.iter().position(|&a| a == b);
    let padding = if data.ends_with("==") {
        2
    } else if data.ends_with('=') {
        1
    } else {
        0
    };
    let body = &bytes[..bytes.len() - padding];
    if body.iter().any(|&b| idx(b).is_none()) {
        return false;
    }
    match padding {
        2 => idx(body[body.len() - 1]).is_some_and(|i| i & 15 == 0),
        1 => idx(body[body.len() - 1]).is_some_and(|i| i & 3 == 0),
        _ => true,
    }
}

/// One validated native image block, normalized to
/// `{type, data, mimeType}` key order (TS `preparePluginSubmissionImage`).
fn valid_image(value: &Value) -> Option<Value> {
    let obj = value.as_object()?;
    if obj.len() != 3 {
        return None;
    }
    if value.get("type").and_then(Value::as_str) != Some("image") {
        return None;
    }
    let mime = value.get("mimeType")?.as_str()?;
    if !matches!(
        mime,
        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
    ) {
        return None;
    }
    let data = value.get("data")?.as_str()?;
    if !canonical_base64(data) {
        return None;
    }
    Some(json!({"type": "image", "data": data, "mimeType": mime}))
}

fn image_list(value: &Value) -> Option<Vec<Value>> {
    let items = value.as_array()?;
    items.iter().map(valid_image).collect()
}

/// TS: `preparePluginSubmissionImages` (`plugin-submissions.ts:119-129`):
/// unknown channel keys reject; empty channels are omitted.
pub fn validate_submission_images(value: &Value) -> Option<PluginSubmissionImages> {
    let obj = value.as_object()?;
    if obj
        .keys()
        .any(|k| !matches!(k.as_str(), "answer" | "thinking" | "readingThinking"))
    {
        return None;
    }
    let mut out = PluginSubmissionImages::default();
    if let Some(v) = obj.get("answer") {
        out.answer = image_list(v)?;
    }
    if let Some(v) = obj.get("thinking") {
        out.thinking = image_list(v)?;
    }
    if let Some(v) = obj.get("readingThinking") {
        out.reading_thinking = image_list(v)?;
    }
    Some(out)
}

/// `Date.parse` finiteness for the saved `answeredAt` forms: TS writes
/// `toISOString()`; the date-only and zone-less ISO forms JS also
/// accepts are covered, everything else is the documented approximation.
fn date_parses(s: &str) -> bool {
    chrono::DateTime::parse_from_rfc3339(s).is_ok()
        || chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
        || chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f").is_ok()
        || chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f").is_ok()
}

/// TS: `readAnswer` (`plugin-questions.ts:476-502`) reduced to its
/// boolean verdict — the only thing the B1 seams consume. The final
/// `schemaAccepts(answerSchema, answer)` check is the documented
/// approximation (see module doc).
pub fn plugin_question_answer_reads(
    value: &Value,
    snapshot: Option<&PluginQuestionSnapshot>,
) -> bool {
    if !is_record(value)
        || value.get("kind").and_then(Value::as_str) != Some("plugin-question")
        || !text_value(value.get("questionId"))
        || !value
            .get("pluginId")
            .and_then(Value::as_str)
            .is_some_and(plugin_id_ok)
        || !value
            .get("typeId")
            .and_then(Value::as_str)
            .is_some_and(local_id)
        || !version_ok(value.get("contractVersion").unwrap_or(&Value::Null))
        || !own(value, "answer")
        || !text_value(value.get("answeredAt"))
        || !value
            .get("answeredAt")
            .and_then(Value::as_str)
            .is_some_and(date_parses)
    {
        return false;
    }
    for key in ["thinking", "readingThinking"] {
        if own(value, key) && !value[key].is_string() {
            return false;
        }
    }
    let images = if own(value, "images") {
        match validate_submission_images(&value["images"]) {
            Some(images) => Some(images),
            None => return false,
        }
    } else {
        None
    };
    // Grading shape (protocol v1 answers carry no grading; v2 requires
    // it iff the snapshot froze `requiresGrading`).
    if snapshot.is_none_or(|s| s.protocol_version != 1) {
        if snapshot.is_some_and(|s| s.requires_grading) && !own(value, "grading") {
            return false;
        }
        if own(value, "grading") {
            let grading = &value["grading"];
            let shape_ok = is_record(grading)
                && grading.as_object().is_some_and(|o| o.len() == 1)
                && (own(grading, "result")
                    || (own(grading, "error") && grading["error"].is_string()));
            if !shape_ok {
                return false;
            }
        }
    }
    if let Some(snap) = snapshot {
        if value["questionId"].as_str() != Some(snap.question_id.as_str())
            || value["pluginId"].as_str() != Some(snap.plugin_id.as_str())
            || value["typeId"].as_str() != Some(snap.type_id.as_str())
            || safe_nonneg_int(&value["contractVersion"]) != Some(snap.contract_version)
        {
            return false;
        }
        let teach_check = snap.variant == "teach"
            && snap.input.get("type").and_then(Value::as_str) == Some("check");
        if own(value, "thinking") && !snap.show_thinking {
            return false;
        }
        if own(value, "readingThinking") && !teach_check {
            return false;
        }
        if let Some(images) = &images {
            if !images.thinking.is_empty() && !snap.show_thinking {
                return false;
            }
            if !images.reading_thinking.is_empty() && !teach_check {
                return false;
            }
        }
        // `schemaAccepts(answerSchema, answer)` — see module doc.
    }
    true
}

/// A readable plugin-question cancellation.
/// TS: `PluginQuestionCancellation` in `src/core/plugin-questions.ts:128-134`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginQuestionCancellation {
    pub question_id: Option<String>,
    pub occurrence: PluginQuestionOccurrence,
}

/// TS: `readCancellation` in `src/core/plugin-questions.ts:503-512`.
pub fn read_plugin_question_cancellation(
    value: &Value,
    snapshot: Option<&PluginQuestionSnapshot>,
) -> Option<PluginQuestionCancellation> {
    if !is_record(value)
        || value.get("kind").and_then(Value::as_str) != Some("plugin-question-cancelled")
    {
        return None;
    }
    let reason = value.get("reason").and_then(Value::as_str)?;
    if !matches!(reason, "dismissed" | "incompatible" | "unreadable-protocol") {
        return None;
    }
    let occurrence = occurrence_of(value.get("occurrence")?)?;
    let question_id = if own(value, "questionId") {
        if !text_value(value.get("questionId")) {
            return None;
        }
        value
            .get("questionId")
            .and_then(Value::as_str)
            .map(str::to_string)
    } else if reason == "incompatible" {
        return None;
    } else {
        None
    };
    if let Some(snap) = snapshot {
        if !same_occurrence(&occurrence, &snap.occurrence) {
            return None;
        }
        match &question_id {
            Some(q) if *q == snap.question_id => {}
            _ => return None,
        }
    }
    Some(PluginQuestionCancellation {
        question_id,
        occurrence,
    })
}

/// TS: `pluginQuestionResultMatches` in
/// `src/core/native-messages.ts:754-766`.
pub fn plugin_question_result_matches(
    message: &Value,
    occurrence: &PluginQuestionOccurrence,
    annotation: &PluginQuestionAnnotationRead,
) -> bool {
    if message.get("role").and_then(Value::as_str) != Some("toolResult")
        || message.get("isError") == Some(&Value::Bool(true))
        || message.get("toolCallId").and_then(Value::as_str)
            != Some(occurrence.tool_call_id.as_str())
        || message.get("toolName").and_then(Value::as_str) != Some(occurrence.tool_name.as_str())
    {
        return false;
    }
    let snapshot = match annotation {
        PluginQuestionAnnotationRead::Posed { snapshot } => Some(snapshot),
        _ => None,
    };
    let cancellation =
        read_plugin_question_cancellation(message.get("details").unwrap_or(&Value::Null), snapshot);
    if let Some(cancellation) = cancellation {
        if same_occurrence(&cancellation.occurrence, occurrence) {
            return match annotation {
                PluginQuestionAnnotationRead::Unreadable { identity } => match identity {
                    None => true,
                    Some(identity) => {
                        cancellation.question_id.as_deref() == Some(identity.question_id.as_str())
                    }
                },
                _ => true,
            };
        }
    }
    let Some(snapshot) = snapshot else {
        return false;
    };
    let Some(bound) = message.get("lhQuestionOccurrence") else {
        return false;
    };
    if !occurrence_fields_equal(bound, occurrence) {
        return false;
    }
    plugin_question_answer_reads(
        message.get("details").unwrap_or(&Value::Null),
        Some(snapshot),
    )
}

/// The two image channels of a saved plugin-problem submission.
/// TS: `PluginProblemSubmissionImages` in
/// `src/core/plugin-submissions.ts:28-31`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PluginProblemSubmissionImages {
    pub submission: Vec<Value>,
    pub thinking: Vec<Value>,
}

/// A readable plugin-problem submission (only its images reach the
/// model). TS: `readProblemSubmission` in
/// `src/core/plugin-problems.ts:214-228` over
/// `preparePluginProblemSubmissionImages` (`plugin-submissions.ts:130-139`).
#[derive(Debug, Clone, PartialEq)]
pub struct PluginProblemSubmission {
    pub problem_id: String,
    pub plugin_id: String,
    pub type_id: String,
    pub contract_version: u64,
    pub submission: Value,
    pub thinking: String,
    pub submitted_at: String,
    pub images: Option<PluginProblemSubmissionImages>,
}

/// TS: `readPluginProblemSubmission` in
/// `src/core/plugin-problems.ts:211-213`.
pub fn read_plugin_problem_submission(value: &Value) -> Option<PluginProblemSubmission> {
    if !is_record(value)
        || value.get("kind").and_then(Value::as_str) != Some("plugin-problem-submission")
    {
        return None;
    }
    let nonempty_str = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    };
    if !nonempty_str("problemId")
        || !nonempty_str("pluginId")
        || !nonempty_str("typeId")
        || safe_nonneg_int(value.get("contractVersion")?).is_none_or(|v| v < 1)
        || !own(value, "submission")
        || !value.get("thinking").is_some_and(Value::is_string)
        || !value.get("submittedAt").is_some_and(Value::is_string)
    {
        return None;
    }
    let images = if own(value, "images") {
        let obj = value["images"].as_object()?;
        if obj
            .keys()
            .any(|k| !matches!(k.as_str(), "submission" | "thinking"))
        {
            return None;
        }
        let mut images = PluginProblemSubmissionImages::default();
        if let Some(v) = obj.get("submission") {
            images.submission = image_list(v)?;
        }
        if let Some(v) = obj.get("thinking") {
            images.thinking = image_list(v)?;
        }
        Some(images)
    } else {
        None
    };
    if own(value, "processing") {
        let processing = &value["processing"];
        let ok = is_record(processing)
            && processing.as_object().is_some_and(|o| o.len() == 1)
            && (own(processing, "result")
                || (own(processing, "error") && processing["error"].is_string()));
        if !ok {
            return None;
        }
    }
    Some(PluginProblemSubmission {
        problem_id: value["problemId"].as_str().unwrap_or_default().to_string(),
        plugin_id: value["pluginId"].as_str().unwrap_or_default().to_string(),
        type_id: value["typeId"].as_str().unwrap_or_default().to_string(),
        contract_version: safe_nonneg_int(value.get("contractVersion")?).unwrap_or(0),
        submission: value.get("submission").cloned().unwrap_or(Value::Null),
        thinking: value["thinking"].as_str().unwrap_or_default().to_string(),
        submitted_at: value["submittedAt"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        images,
    })
}

/// A readable saved plugin-problem snapshot (the identity + input the
/// side-chat lesson and session markdown read; schemas are retained
/// unread). TS: `PluginProblemSnapshot` in
/// `src/core/plugin-problems.ts:79-91`, read by
/// `readPluginProblemSnapshot` (:162-196). The TS reader also
/// re-validates the input against the plugin's prepared problem
/// schema; that check is the documented structural approximation
/// here (saved records carry inputs the TS writer already validated):
/// the common practice fields (`statement`, `mode`, `modelSolution`,
/// `payload`) must be present with their types.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginProblemSnapshot {
    pub problem_id: String,
    pub plugin_id: String,
    pub type_id: String,
    pub contract_version: u64,
    pub label: String,
    pub input: Value,
}

/// TS: `readPluginProblemSnapshot` in `src/core/plugin-problems.ts:162-196`
/// (structural approximation — see the struct doc).
pub fn read_plugin_problem_snapshot(value: &Value) -> Option<PluginProblemSnapshot> {
    if !is_record(value) || safe_nonneg_int(value.get("protocolVersion")?) != Some(1) {
        return None;
    }
    let problem_id = value.get("problemId")?.as_str()?;
    if !text_value(Some(&json!(problem_id))) {
        return None;
    }
    let plugin_id = value.get("pluginId")?.as_str()?;
    if !plugin_id_ok(plugin_id) {
        return None;
    }
    let type_id = value.get("typeId")?.as_str()?;
    if !local_id(type_id) {
        return None;
    }
    if !text_value(value.get("label")) {
        return None;
    }
    if !version_ok(value.get("contractVersion")?) {
        return None;
    }
    if !matches!(
        value.get("requiresSubmissionRefinement"),
        Some(Value::Bool(_))
    ) || !matches!(value.get("requiresProcessing"), Some(Value::Bool(_)))
    {
        return None;
    }
    let schema_ok = |key: &str| {
        matches!(
            value.get(key),
            Some(Value::Object(_)) | Some(Value::Bool(_))
        )
    };
    if !schema_ok("problemSchema") || !schema_ok("submissionSchema") {
        return None;
    }
    let input = value.get("input")?;
    if !is_record(input) || !input.get("statement").is_some_and(Value::is_string) {
        return None;
    }
    if !matches!(
        input.get("mode").and_then(Value::as_str),
        Some("recall" | "discrimination" | "composition")
    ) || !input.get("modelSolution").is_some_and(Value::is_string)
    {
        return None;
    }
    if !own(input, "payload") {
        return None;
    }
    if let Some(target) = input.get("target") {
        if !target
            .as_array()
            .is_some_and(|items| items.iter().all(Value::is_string))
        {
            return None;
        }
    }
    Some(PluginProblemSnapshot {
        problem_id: problem_id.to_string(),
        plugin_id: plugin_id.to_string(),
        type_id: type_id.to_string(),
        contract_version: safe_nonneg_int(&value["contractVersion"])?,
        label: value["label"].as_str().unwrap_or_default().to_string(),
        input: input.clone(),
    })
}

/// Associate only the actual result batch belonging to this physical
/// call occurrence. TS: `pluginProblemForCall`
/// (`src/core/plugin-problems.ts:242-256`).
pub fn plugin_problem_for_call(
    messages: &[Value],
    occurrence: &PluginQuestionOccurrence,
) -> Option<PluginProblemSnapshot> {
    let mi = messages.iter().position(|m| {
        m.get("id").and_then(Value::as_str) == Some(occurrence.message_id.as_str())
            && m.get("role").and_then(Value::as_str) == Some("assistant")
    })?;
    let owner = &messages[mi];
    let content = owner.get("content")?.as_array()?;
    let call = content.get(occurrence.content_index)?;
    if call.get("type").and_then(Value::as_str) != Some("toolCall")
        || call.get("id").and_then(Value::as_str) != Some(occurrence.tool_call_id.as_str())
        || call.get("name").and_then(Value::as_str) != Some(occurrence.tool_name.as_str())
    {
        return None;
    }
    for result in &messages[mi + 1..] {
        if result.get("role").and_then(Value::as_str) == Some("assistant") {
            break;
        }
        if result.get("role").and_then(Value::as_str) == Some("toolResult")
            && result.get("toolCallId").and_then(Value::as_str)
                == Some(occurrence.tool_call_id.as_str())
            && result.get("toolName").and_then(Value::as_str) == Some(occurrence.tool_name.as_str())
        {
            if result.get("isError") == Some(&Value::Bool(true)) {
                return None;
            }
            let snapshot = result.get("details").and_then(|d| d.get("pluginProblem"))?;
            return read_plugin_problem_snapshot(snapshot);
        }
    }
    None
}

/// The saved snapshot for a problem id, if any call carries it.
/// TS: `pluginProblemById` (`src/core/plugin-problems.ts:230-237`).
pub fn plugin_problem_by_id(messages: &[Value], problem_id: &str) -> Option<PluginProblemSnapshot> {
    for message in messages {
        if message.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(content) = message.get("content").and_then(Value::as_array) else {
            continue;
        };
        for (content_index, call) in content.iter().enumerate() {
            if call.get("type").and_then(Value::as_str) != Some("toolCall") {
                continue;
            }
            let occurrence = PluginQuestionOccurrence {
                message_id: message
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                content_index,
                tool_call_id: call
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                tool_name: call
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            };
            if let Some(snapshot) = plugin_problem_for_call(messages, &occurrence) {
                if snapshot.problem_id == problem_id {
                    return Some(snapshot);
                }
            }
        }
    }
    None
}

/// A readable plugin-question answer's learner-facing fields. TS:
/// `PluginQuestionAnswer` in `src/core/plugin-questions.ts:104-116`,
/// read by `readPluginQuestionAnswer` (:170-172); the opaque `answer`
/// payload rides unread (renderers never print it).
#[derive(Debug, Clone, PartialEq)]
pub struct PluginQuestionAnswer {
    pub answer: Value,
    pub thinking: Option<String>,
    pub reading_thinking: Option<String>,
}

/// TS: `readPluginQuestionAnswer` (`plugin-questions.ts:170-172`) over
/// the B1-validated [`plugin_question_answer_reads`] verdict.
pub fn read_plugin_question_answer(
    value: &Value,
    snapshot: Option<&PluginQuestionSnapshot>,
) -> Option<PluginQuestionAnswer> {
    if !plugin_question_answer_reads(value, snapshot) {
        return None;
    }
    Some(PluginQuestionAnswer {
        answer: value.get("answer").cloned().unwrap_or(Value::Null),
        thinking: value
            .get("thinking")
            .and_then(Value::as_str)
            .map(str::to_string),
        reading_thinking: value
            .get("readingThinking")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

// ─── schema preparation & checking (P2a additive) ───────────────────────────
// parity: learnharness/src/core/plugin-questions.ts:247-327
// (preparePluginQuestionSchema) and :383-385 (schemaAccepts over
// checkPluginSchema, plugin-validation.ts:76-84). The TS compile step
// (TypeBox→AJV) is approximated by the JSON-Schema subset validator
// below; `lh-agent` adds the malformed-known-keyword shape check
// (`validatePluginSchema`, plugin-validation.ts:30-69) at register
// sites. Ignored-by-design keywords are listed at
// `validate_against_schema`.

/// The TypeBox builtin formats a prepared question schema may name.
/// TS: `builtinFormats` (`plugin-questions.ts:251-260`).
pub const BUILTIN_SCHEMA_FORMATS: [&str; 21] = [
    "date-time",
    "date",
    "duration",
    "email",
    "hostname",
    "idn-email",
    "idn-hostname",
    "ipv4",
    "ipv6",
    "iri-reference",
    "iri",
    "json-pointer-uri-fragment",
    "json-pointer",
    "regex",
    "relative-json-pointer",
    "time",
    "uri-reference",
    "uri-template",
    "uri",
    "url",
    "uuid",
];

const SCHEMA_MAPS: [&str; 5] = [
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
];
const SCHEMA_LISTS: [&str; 4] = ["allOf", "anyOf", "oneOf", "prefixItems"];
const SCHEMA_CHILDREN: [&str; 11] = [
    "additionalProperties",
    "additionalItems",
    "unevaluatedProperties",
    "unevaluatedItems",
    "contains",
    "propertyNames",
    "not",
    "if",
    "then",
    "else",
    "contentSchema",
];
const JSON_SCHEMA_TYPES: [&str; 7] = [
    "object", "array", "boolean", "integer", "number", "null", "string",
];
const FORBIDDEN_SCHEMA_KEYS: [&str; 6] = [
    "$id",
    "$anchor",
    "$dynamicAnchor",
    "$dynamicRef",
    "$recursiveAnchor",
    "$recursiveRef",
];

fn escape_pointer_segment(seg: &str) -> String {
    seg.replace('~', "~0").replace('/', "~1")
}

/// Percent-decode a URI fragment (TS `decodeURIComponent`, :284):
/// malformed escapes or non-UTF-8 results refuse.
fn percent_decode(s: &str) -> Result<String, String> {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = |at: usize| -> Result<u8, String> {
                let pair = bytes
                    .get(at..at + 2)
                    .ok_or_else(|| "Malformed plugin question schema reference".to_string())?;
                let hi = char::from(pair[0]).to_digit(16);
                let lo = char::from(pair[1]).to_digit(16);
                match (hi, lo) {
                    (Some(h), Some(l)) => Ok((h * 16 + l) as u8),
                    _ => Err("Malformed plugin question schema reference".to_string()),
                }
            };
            out.push(hex(i + 1)?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "Malformed plugin question schema reference".to_string())
}

/// TS `pointerTarget` (`plugin-questions.ts:281-296`), returning the
/// canonical (escaped-segment) JSON Pointer of the target.
fn schema_pointer_target(root: &Value, reference: &Value) -> Result<String, String> {
    let Some(reference) = reference.as_str() else {
        return Err(
            "Plugin question schemas require self-contained local JSON Pointer references"
                .to_string(),
        );
    };
    if !reference.starts_with('#') {
        return Err(
            "Plugin question schemas require self-contained local JSON Pointer references"
                .to_string(),
        );
    }
    let path = percent_decode(&reference[1..])?;
    if path.is_empty() {
        return Ok(String::new());
    }
    if !path.starts_with('/') {
        return Err("Plugin question schema anchors are not supported".to_string());
    }
    let mut current = root;
    let mut canonical = String::new();
    for part in path[1..].split('/') {
        // `~` must be followed by 0 or 1.
        let mut chars = part.chars();
        while let Some(c) = chars.next() {
            if c == '~' && !matches!(chars.next(), Some('0') | Some('1')) {
                return Err("Malformed plugin question JSON Pointer".to_string());
            }
        }
        let key = part.replace("~1", "/").replace("~0", "~");
        let next = match current {
            Value::Object(map) => map.get(&key),
            Value::Array(items) => key
                .parse::<usize>()
                .ok()
                .filter(|i| key == i.to_string())
                .and_then(|i| items.get(i)),
            _ => None,
        };
        let Some(next) = next else {
            return Err("Unresolved plugin question schema reference".to_string());
        };
        canonical.push('/');
        canonical.push_str(&escape_pointer_segment(&key));
        current = next;
    }
    if !current.is_object() && !current.is_boolean() {
        return Err("Plugin question schema reference must target a schema".to_string());
    }
    Ok(canonical)
}

/// TS `walkSchema` (`plugin-questions.ts:262-280`): collect every
/// schema node with its JSON Pointer, validating map/list shapes.
fn collect_schema_nodes<'a>(
    value: &'a Value,
    pointer: &str,
    nodes: &mut Vec<(&'a Value, String)>,
) -> Result<(), String> {
    if value.is_boolean() {
        return Ok(());
    }
    let Some(obj) = value.as_object() else {
        return Err("Plugin question schema must be a JSON schema".to_string());
    };
    nodes.push((value, pointer.to_string()));
    for (key, child) in obj {
        let child_pointer = format!("{pointer}/{}", escape_pointer_segment(key));
        if SCHEMA_MAPS.contains(&key.as_str()) || key == "dependencies" {
            let Some(map) = child.as_object() else {
                return Err("Malformed plugin question schema map".to_string());
            };
            for (name, entry) in map {
                if key == "dependencies"
                    && entry
                        .as_array()
                        .is_some_and(|items| items.iter().all(Value::is_string))
                {
                    continue;
                }
                collect_schema_nodes(
                    entry,
                    &format!("{child_pointer}/{}", escape_pointer_segment(name)),
                    nodes,
                )?;
            }
        } else if SCHEMA_LISTS.contains(&key.as_str()) || (key == "items" && child.is_array()) {
            let Some(list) = child.as_array() else {
                return Err("Malformed plugin question schema list".to_string());
            };
            for (i, entry) in list.iter().enumerate() {
                collect_schema_nodes(entry, &format!("{child_pointer}/{i}"), nodes)?;
            }
        } else if SCHEMA_CHILDREN.contains(&key.as_str()) || key == "items" {
            collect_schema_nodes(child, &child_pointer, nodes)?;
        }
    }
    Ok(())
}

fn finite_json(value: &Value) -> Result<(), String> {
    match value {
        Value::Number(n) => {
            if n.as_f64().is_some_and(|f| f.is_finite()) {
                Ok(())
            } else {
                Err("Plugin question data must be finite JSON".to_string())
            }
        }
        Value::Array(items) => items.iter().try_for_each(finite_json),
        Value::Object(map) => map.values().try_for_each(finite_json),
        _ => Ok(()),
    }
}

/// TS `preparePluginQuestionSchema` (`plugin-questions.ts:299-327`):
/// the exact persistable representation of a question/problem schema —
/// finite JSON, schema-position walk, forbidden `$id`/`$anchor`/…
/// keys refused, JSON types and builtin formats only, and every local
/// `$ref` must resolve to a schema position in the same document.
/// The TS `preparePluginSchema` compile tail is approximated: the
/// register sites run `lh-agent`'s malformed-keyword shape check.
pub fn prepare_plugin_question_schema(schema: &Value) -> Result<Value, String> {
    finite_json(schema)?;
    let mut nodes: Vec<(&Value, String)> = Vec::new();
    collect_schema_nodes(schema, "", &mut nodes)?;
    let pointers: std::collections::HashSet<&str> = nodes.iter().map(|(_, p)| p.as_str()).collect();
    for (node, _) in &nodes {
        let obj = node.as_object().unwrap();
        for forbidden in FORBIDDEN_SCHEMA_KEYS {
            if obj.contains_key(forbidden) {
                return Err(format!(
                    "Plugin question schema does not support {forbidden}"
                ));
            }
        }
        if let Some(ty) = obj.get("type") {
            let types: Vec<&Value> = match ty {
                Value::Array(items) => items.iter().collect(),
                other => vec![other],
            };
            if types.is_empty()
                || types
                    .iter()
                    .any(|t| !t.as_str().is_some_and(|s| JSON_SCHEMA_TYPES.contains(&s)))
            {
                return Err("Plugin question schemas support JSON types only".to_string());
            }
        }
        if let Some(format) = obj.get("format") {
            if !format
                .as_str()
                .is_some_and(|f| BUILTIN_SCHEMA_FORMATS.contains(&f))
            {
                return Err("Unsupported plugin question schema format".to_string());
            }
        }
        if let Some(reference) = obj.get("$ref") {
            let target = schema_pointer_target(schema, reference)?;
            if !pointers.contains(target.as_str()) {
                return Err("Plugin question references must target schema positions".to_string());
            }
        }
    }
    Ok(schema.clone())
}

/// Rebase every schema-position `$ref` in `schema` from `#…` to
/// `#/properties/payload…` (TS `buildParameters`,
/// `plugin-questions.ts:365-369`): the prepared schema becomes the
/// `payload` subschema of the host-built parameter wrapper, so its
/// self-references must address the wrapper document.
pub fn rebase_schema_refs_for_payload(schema: &Value) -> Value {
    fn walk(value: &mut Value) {
        if let Value::Object(obj) = value {
            if let Some(Value::String(reference)) = obj.get_mut("$ref") {
                if let Some(rest) = reference.strip_prefix('#') {
                    *reference = format!("#/properties/payload{rest}");
                }
            }
            for (key, child) in obj.iter_mut() {
                if SCHEMA_MAPS.contains(&key.as_str()) || key == "dependencies" {
                    if let Value::Object(map) = child {
                        for entry in map.values_mut() {
                            walk(entry);
                        }
                    }
                } else if SCHEMA_LISTS.contains(&key.as_str())
                    || (key == "items" && child.is_array())
                {
                    if let Value::Array(list) = child {
                        for entry in list.iter_mut() {
                            walk(entry);
                        }
                    }
                } else if SCHEMA_CHILDREN.contains(&key.as_str()) || key == "items" {
                    walk(child);
                }
            }
        } else if let Value::Array(_) = value {
            // Not a schema position (tuple items ride `items` inside an
            // object node); element schemas are visited by the parent.
        }
    }
    let mut out = schema.clone();
    walk(&mut out);
    out
}

// ─── JSON-Schema subset validator ───────────────────────────────────────────

fn schema_type_matches(value: &Value, ty: &str) -> bool {
    match ty {
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        "number" => value.is_number(),
        "integer" => value
            .as_f64()
            .is_some_and(|f| f.is_finite() && f.fract() == 0.0),
        _ => true,
    }
}

fn resolve_local_ref<'a>(root: &'a Value, reference: &str) -> Option<&'a Value> {
    let path = percent_decode(reference.strip_prefix('#')?).ok()?;
    if path.is_empty() {
        return Some(root);
    }
    if !path.starts_with('/') {
        return None;
    }
    let mut current = root;
    for part in path[1..].split('/') {
        let key = part.replace("~1", "/").replace("~0", "~");
        current = match current {
            Value::Object(map) => map.get(&key)?,
            Value::Array(items) => items.get(key.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(current)
}

fn hostname_ok(s: &str) -> bool {
    let s = s.strip_suffix('.').unwrap_or(s);
    if s.is_empty() || s.len() > 253 {
        return false;
    }
    s.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    })
}

fn email_ok(s: &str) -> bool {
    let mut parts = s.split('@');
    let (Some(local), Some(domain), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !local.is_empty()
        && local.len() <= 64
        && !local.chars().any(|c| c.is_whitespace() || c.is_control())
        && hostname_ok(domain)
}

fn uuid_ok(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

fn time_ok(s: &str) -> bool {
    // HH:MM:SS[.frac][Z|±HH:MM|±HHMM]
    let main = s.split(['Z', 'z', '+', '-']).next().unwrap_or(s);
    let mut parts = main.split(':');
    let (Some(h), Some(m), Some(sec), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let sec_digits = sec.split('.').next().unwrap_or(sec);
    let digits = |t: &str, len: usize| t.len() == len && t.bytes().all(|b| b.is_ascii_digit());
    digits(h, 2)
        && digits(m, 2)
        && digits(sec_digits, 2)
        && h.parse::<u32>().is_ok_and(|v| v <= 23)
        && m.parse::<u32>().is_ok_and(|v| v <= 59)
        && sec_digits.parse::<u32>().is_ok_and(|v| v <= 60)
}

fn duration_ok(s: &str) -> bool {
    // ISO 8601 duration subset: P[nY][nM][nW][nD][T[nH][nM][n(.f)S]].
    let Some(rest) = s.strip_prefix('P') else {
        return false;
    };
    let (date, time) = match rest.split_once('T') {
        Some((d, t)) => (d, Some(t)),
        None => (rest, None),
    };
    let scan = |part: &str, units: &[char]| -> Option<usize> {
        let bytes = part.as_bytes();
        let mut i = 0;
        let mut any = false;
        while i < bytes.len() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            if i == start || i >= bytes.len() || !units.contains(&(bytes[i] as char)) {
                return None;
            }
            any = true;
            i += 1;
        }
        if part.is_empty() {
            Some(0)
        } else if any {
            Some(i)
        } else {
            None
        }
    };
    let mut ok = scan(date, &['Y', 'M', 'W', 'D']).is_some();
    if let Some(time) = time {
        ok = ok && scan(time, &['H', 'M', 'S']).is_some() && !time.is_empty();
        ok = ok && (date.is_empty() || scan(date, &['Y', 'M', 'W', 'D']).is_some());
    }
    ok && (!date.is_empty() || time.is_some_and(|t| !t.is_empty()))
}

fn relative_json_pointer_ok(s: &str) -> bool {
    let digits: usize = s.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || (digits > 1 && s.starts_with('0')) {
        return false;
    }
    let rest = &s[digits..];
    rest.is_empty() || rest == "#" || rest.starts_with('/')
}

fn format_ok(format: &str, value: &str) -> bool {
    match format {
        "uuid" => uuid_ok(value),
        "ipv4" => value
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.to_string() == value),
        "ipv6" => value.parse::<std::net::Ipv6Addr>().is_ok(),
        "email" | "idn-email" => email_ok(value),
        "hostname" | "idn-hostname" => hostname_ok(value),
        "date" => value.len() == 10 && chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").is_ok(),
        "date-time" => {
            chrono::DateTime::parse_from_rfc3339(value).is_ok()
                || chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S%.f").is_ok()
        }
        "time" => time_ok(value),
        "duration" => duration_ok(value),
        "uri-reference" | "iri-reference" => {
            !value.chars().any(|c| c.is_whitespace() || c.is_control())
        }
        "uri" | "url" | "iri" => {
            let valid_scheme = value.split(':').next().is_some_and(|scheme| {
                !scheme.is_empty()
                    && scheme
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphabetic())
                    && scheme
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
            });
            valid_scheme && !value.chars().any(|c| c.is_whitespace() || c.is_control())
        }
        "uri-template" => {
            let mut depth = 0i32;
            for c in value.chars() {
                match c {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth < 0 {
                            return false;
                        }
                    }
                    _ => {
                        if c.is_whitespace() {
                            return false;
                        }
                    }
                }
            }
            depth == 0
        }
        "json-pointer" => value.is_empty() || value.starts_with('/'),
        "json-pointer-uri-fragment" => value == "#" || value.starts_with("#/"),
        "relative-json-pointer" => relative_json_pointer_ok(value),
        "regex" => regex::Regex::new(value).is_ok(),
        _ => true,
    }
}

fn validate_at(
    root: &Value,
    schema: &Value,
    value: &Value,
    path: &str,
    depth: usize,
) -> Result<(), String> {
    if depth > 1000 {
        return Err(format!("{path}: schema validation too deep"));
    }
    match schema {
        Value::Bool(true) => return Ok(()),
        Value::Bool(false) => return Err(format!("{path}: rejected by schema")),
        Value::Object(_) => {}
        _ => return Err(format!("{path}: schema must be an object")),
    }
    let s = schema.as_object().unwrap();
    if let Some(Value::String(reference)) = s.get("$ref") {
        let Some(target) = resolve_local_ref(root, reference) else {
            return Err(format!("{path}: unsupported schema reference"));
        };
        validate_at(root, target, value, path, depth + 1)?;
    }
    if let Some(c) = s.get("const") {
        if value != c {
            return Err(format!("{path}: must equal {c}"));
        }
    }
    if let Some(Value::Array(options)) = s.get("enum") {
        if !options.iter().any(|o| o == value) {
            return Err(format!("{path}: not an allowed enum value"));
        }
    }
    if let Some(ty) = s.get("type") {
        let ok = match ty {
            Value::String(t) => schema_type_matches(value, t),
            Value::Array(ts) => ts
                .iter()
                .filter_map(Value::as_str)
                .any(|t| schema_type_matches(value, t)),
            _ => true,
        };
        if !ok {
            return Err(format!("{path}: wrong type"));
        }
    }
    if let Some(Value::Array(subs)) = s.get("allOf") {
        for sub in subs {
            validate_at(root, sub, value, path, depth + 1)?;
        }
    }
    if let Some(Value::Array(subs)) = s.get("anyOf") {
        if !subs
            .iter()
            .any(|sub| validate_at(root, sub, value, path, depth + 1).is_ok())
        {
            return Err(format!("{path}: matches no anyOf schema"));
        }
        return Ok(());
    }
    if let Some(Value::Array(subs)) = s.get("oneOf") {
        let hits = subs
            .iter()
            .filter(|sub| validate_at(root, sub, value, path, depth + 1).is_ok())
            .count();
        if hits != 1 {
            return Err(format!("{path}: must match exactly one oneOf schema"));
        }
        return Ok(());
    }
    if let Some(not) = s.get("not") {
        if validate_at(root, not, value, path, depth + 1).is_ok() {
            return Err(format!("{path}: must not match the not schema"));
        }
    }
    if s.contains_key("if") {
        let cond = validate_at(root, &s["if"], value, path, depth + 1).is_ok();
        if cond {
            if let Some(then) = s.get("then") {
                validate_at(root, then, value, path, depth + 1)?;
            }
        } else if let Some(els) = s.get("else") {
            validate_at(root, els, value, path, depth + 1)?;
        }
    }
    if let Some(n) = value.as_f64() {
        let exclusive_min = s.get("exclusiveMinimum");
        let exclusive_max = s.get("exclusiveMaximum");
        if let Some(min) = s.get("minimum").and_then(Value::as_f64) {
            let bad = if matches!(exclusive_min, Some(Value::Bool(true))) {
                n <= min
            } else {
                n < min
            };
            if bad {
                return Err(format!("{path}: below minimum"));
            }
        }
        if let Some(max) = s.get("maximum").and_then(Value::as_f64) {
            let bad = if matches!(exclusive_max, Some(Value::Bool(true))) {
                n >= max
            } else {
                n > max
            };
            if bad {
                return Err(format!("{path}: above maximum"));
            }
        }
        if let Some(min) = exclusive_min.and_then(Value::as_f64) {
            if n <= min {
                return Err(format!("{path}: at or below exclusiveMinimum"));
            }
        }
        if let Some(max) = exclusive_max.and_then(Value::as_f64) {
            if n >= max {
                return Err(format!("{path}: at or above exclusiveMaximum"));
            }
        }
        if let Some(m) = s.get("multipleOf").and_then(Value::as_f64) {
            if m > 0.0 {
                let q = n / m;
                if (q - q.round()).abs() > 1e-9 {
                    return Err(format!("{path}: not a multipleOf"));
                }
            }
        }
    }
    if let Some(text) = value.as_str() {
        // Code-point count (AJV counts UTF-16 units; equal off the
        // astral plane — the core schemas' text is BMP).
        let len = text.chars().count() as i64;
        if let Some(min) = s.get("minLength").and_then(Value::as_i64) {
            if len < min {
                return Err(format!("{path}: shorter than minLength"));
            }
        }
        if let Some(max) = s.get("maxLength").and_then(Value::as_i64) {
            if len > max {
                return Err(format!("{path}: longer than maxLength"));
            }
        }
        if let Some(pattern) = s.get("pattern").and_then(Value::as_str) {
            let compiled = regex::Regex::new(pattern)
                .map_err(|_| format!("{path}: invalid schema pattern"))?;
            if !compiled.is_match(text) {
                return Err(format!("{path}: does not match pattern"));
            }
        }
        if let Some(format) = s.get("format").and_then(Value::as_str) {
            if BUILTIN_SCHEMA_FORMATS.contains(&format) && !format_ok(format, text) {
                return Err(format!("{path}: does not match format {format}"));
            }
        }
    }
    if let Some(items) = value.as_array() {
        if let Some(min) = s.get("minItems").and_then(Value::as_i64) {
            if (items.len() as i64) < min {
                return Err(format!("{path}: fewer than minItems"));
            }
        }
        if let Some(max) = s.get("maxItems").and_then(Value::as_i64) {
            if (items.len() as i64) > max {
                return Err(format!("{path}: more than maxItems"));
            }
        }
        if s.get("uniqueItems").and_then(Value::as_bool) == Some(true) {
            for i in 0..items.len() {
                for j in i + 1..items.len() {
                    if items[i] == items[j] {
                        return Err(format!("{path}: duplicate items"));
                    }
                }
            }
        }
        let prefix: &[Value] = match s.get("prefixItems") {
            Some(Value::Array(list)) => list,
            _ => &[],
        };
        for (i, (item, sub)) in items.iter().zip(prefix.iter()).enumerate() {
            validate_at(root, sub, item, &format!("{path}[{i}]"), depth + 1)?;
        }
        match s.get("items") {
            Some(Value::Array(tuple)) => {
                for (i, (item, sub)) in items.iter().zip(tuple.iter()).enumerate() {
                    validate_at(root, sub, item, &format!("{path}[{i}]"), depth + 1)?;
                }
                if items.len() > tuple.len() {
                    match s.get("additionalItems") {
                        Some(Value::Bool(false)) => {
                            return Err(format!("{path}: too many items"));
                        }
                        Some(sub @ (Value::Object(_) | Value::Bool(_))) => {
                            for (i, item) in items.iter().enumerate().skip(tuple.len()) {
                                validate_at(root, sub, item, &format!("{path}[{i}]"), depth + 1)?;
                            }
                        }
                        _ => {}
                    }
                }
            }
            Some(sub) if !prefix.is_empty() => {
                for (i, item) in items.iter().enumerate().skip(prefix.len()) {
                    validate_at(root, sub, item, &format!("{path}[{i}]"), depth + 1)?;
                }
            }
            Some(sub) => {
                for (i, item) in items.iter().enumerate() {
                    validate_at(root, sub, item, &format!("{path}[{i}]"), depth + 1)?;
                }
            }
            None => {}
        }
        if let Some(contains) = s.get("contains") {
            let hits = items
                .iter()
                .filter(|item| validate_at(root, contains, item, path, depth + 1).is_ok())
                .count() as i64;
            let min_contains = s.get("minContains").and_then(Value::as_i64).unwrap_or(1);
            if hits < min_contains {
                return Err(format!("{path}: fewer than minContains"));
            }
            if let Some(max_contains) = s.get("maxContains").and_then(Value::as_i64) {
                if hits > max_contains {
                    return Err(format!("{path}: more than maxContains"));
                }
            }
        }
    }
    if let Some(obj) = value.as_object() {
        if let Some(min) = s.get("minProperties").and_then(Value::as_i64) {
            if (obj.len() as i64) < min {
                return Err(format!("{path}: fewer than minProperties"));
            }
        }
        if let Some(max) = s.get("maxProperties").and_then(Value::as_i64) {
            if (obj.len() as i64) > max {
                return Err(format!("{path}: more than maxProperties"));
            }
        }
        if let Some(Value::Array(required)) = s.get("required") {
            for key in required.iter().filter_map(Value::as_str) {
                if !obj.contains_key(key) {
                    return Err(format!("{path}: missing required property `{key}`"));
                }
            }
        }
        if let Some(Value::Object(dependent_required)) = s.get("dependentRequired") {
            for (key, needed) in dependent_required {
                if obj.contains_key(key) {
                    if let Value::Array(needed) = needed {
                        for need in needed.iter().filter_map(Value::as_str) {
                            if !obj.contains_key(need) {
                                return Err(format!("{path}: missing required property `{need}`"));
                            }
                        }
                    }
                }
            }
        }
        let properties = s.get("properties").and_then(Value::as_object);
        if let Some(props) = properties {
            for (key, sub) in props {
                if let Some(v) = obj.get(key) {
                    validate_at(root, sub, v, &format!("{path}.{key}"), depth + 1)?;
                }
            }
        }
        let pattern_properties: Vec<(regex::Regex, &str, &Value)> = match s.get("patternProperties")
        {
            Some(Value::Object(map)) => map
                .iter()
                .filter_map(|(pattern, sub)| {
                    regex::Regex::new(pattern)
                        .ok()
                        .map(|re| (re, pattern.as_str(), sub))
                })
                .collect(),
            _ => Vec::new(),
        };
        let matched_extra =
            |key: &str| -> bool { pattern_properties.iter().any(|(re, _, _)| re.is_match(key)) };
        for (pattern_re, _, sub) in &pattern_properties {
            for (key, v) in obj {
                if pattern_re.is_match(key) {
                    validate_at(root, sub, v, &format!("{path}.{key}"), depth + 1)?;
                }
            }
        }
        if let Some(property_names) = s.get("propertyNames") {
            for key in obj.keys() {
                validate_at(
                    root,
                    property_names,
                    &Value::String(key.clone()),
                    &format!("{path}.{key}"),
                    depth + 1,
                )
                .map_err(|_| format!("{path}: invalid property name `{key}`"))?;
            }
        }
        let allowed = |key: &str| -> bool {
            properties.is_some_and(|p| p.contains_key(key)) || matched_extra(key)
        };
        match s.get("additionalProperties") {
            Some(Value::Bool(false)) => {
                for key in obj.keys() {
                    if !allowed(key) {
                        return Err(format!(
                            "{path}: additional property `{key}` is not allowed"
                        ));
                    }
                }
            }
            Some(sub) => {
                for (key, v) in obj {
                    if !allowed(key) {
                        validate_at(root, sub, v, &format!("{path}.{key}"), depth + 1)?;
                    }
                }
            }
            None => {}
        }
        if let Some(Value::Object(deps)) = s.get("dependencies") {
            for (key, dep) in deps {
                if !obj.contains_key(key) {
                    continue;
                }
                match dep {
                    Value::Array(needed) => {
                        for need in needed.iter().filter_map(Value::as_str) {
                            if !obj.contains_key(need) {
                                return Err(format!("{path}: missing required property `{need}`"));
                            }
                        }
                    }
                    Value::Object(_) | Value::Bool(_) => {
                        validate_at(root, dep, value, path, depth + 1)?;
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

/// Validate `value` against a JSON-Schema subset, sufficient for the
/// core plugins' schemas and the host-built parameter wrappers:
/// local `$ref`, `type` (all seven JSON types), `const`/`enum`,
/// numeric bounds/`multipleOf`, string bounds/`pattern`/builtin
/// `format`, array `items`/`prefixItems`/`contains`/bounds/
/// `uniqueItems`, object `properties`/`patternProperties`/
/// `additionalProperties`/`required`/`propertyNames`/
/// `dependentRequired`/`dependencies`/bounds, and
/// `allOf`/`anyOf`/`oneOf`/`not`/`if`/`then`/`else`. Errors read
/// `{path}: {message}` with `$` the root (TS TypeBox/AJV messages are
/// not reproduced; callers that pin TS wording map the verdict).
/// Keywords outside this subset (`unevaluatedProperties`, `content*`,
/// `dependentSchemas`, `$dynamicRef` chains, JS-only regex dialect
/// corners) are permissive — deviation candidates, not silent wins:
/// `prepare_plugin_question_schema` still refuses the `$dynamic*`/
/// `$recursive*` reference family outright.
pub fn validate_against_schema(schema: &Value, value: &Value) -> Result<(), String> {
    validate_at(schema, schema, value, "$", 0)
}

/// Boolean verdict of [`validate_against_schema`]. TS:
/// `checkPluginSchema` (`plugin-validation.ts:84`).
pub fn check_plugin_schema(schema: &Value, value: &Value) -> bool {
    validate_against_schema(schema, value).is_ok()
}

// ─── plugin-question compatibility reconcile (REC) ──────────────────────────
// parity: learnharness/src/server/plugin-questions.ts:166-187,217-225
// (`cancellation`, `unreadablePending`, `pluginQuestionCompatibilityAppends`)
// — the pure classification half of `reconcilePluginQuestionCompatibility`
// (:228-241; store execution + emission live in lh-server `turn.rs`). TS
// returns the appended `LhMessage`s (id/timestamp minted by `nativeResult`,
// :35-41); here the plan is the cancellation's identity triple and
// lh-server stamps the bytes with its existing `plugin_cancellation_result`.

/// The resolver-status half of TS `QuestionTypeResolution`
/// (`src/server/plugin-questions.ts:16-18`): compatibility reconcile
/// reads only the status, never the definition or its signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginQuestionTypeStatus {
    Available,
    Incompatible,
    Unavailable,
}

/// One compatibility cancellation to append. TS:
/// `PluginQuestionCancellation` (`src/core/plugin-questions.ts:128-134`)
/// as produced by `cancellation()` with reason `incompatible` or
/// `unreadable-protocol` (`src/server/plugin-questions.ts:166-172,221,224`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginQuestionCompatibilityAppend {
    pub occurrence: PluginQuestionOccurrence,
    pub question_id: Option<String>,
    /// `"incompatible"` | `"unreadable-protocol"` (the TS reason strings).
    pub reason: &'static str,
}

/// The raw saved annotation at one call occurrence, verified against
/// the actual toolCall block (message id, content index, call id,
/// tool name) — the lookup `readMessageAnnotation` binds
/// (`src/core/plugin-questions.ts:465-475`).
fn raw_annotation_at<'a>(
    messages: &'a [Value],
    occurrence: &PluginQuestionOccurrence,
) -> Option<&'a Value> {
    messages.iter().find_map(|m| {
        if m.get("role").and_then(Value::as_str) != Some("assistant")
            || m.get("id").and_then(Value::as_str) != Some(occurrence.message_id.as_str())
        {
            return None;
        }
        let call = m
            .get("content")?
            .as_array()?
            .get(occurrence.content_index)?;
        if call.get("type").and_then(Value::as_str) != Some("toolCall")
            || call.get("id").and_then(Value::as_str) != Some(occurrence.tool_call_id.as_str())
            || call.get("name").and_then(Value::as_str) != Some(occurrence.tool_name.as_str())
        {
            return None;
        }
        m.pointer(&format!("/lhQuestions/{}", occurrence.content_index))
    })
}

/// TS `unreadablePending` (`src/server/plugin-questions.ts:175-187`):
/// the first unreadable call, its recovered questionId, and whether a
/// quiet (host-initiated) cancellation is eligible. Eligibility needs
/// the embedded binding — the annotation's own `occurrence` naming
/// the actual call (`plugin-questions.ts:437-439`) — never metadata
/// alone; a malformed `lhQuestions` map binds nothing. The Rust
/// annotation read does not carry the binding arm, so it is
/// recomputed from the raw saved annotation here.
fn unreadable_pending(
    messages: &[Value],
) -> Option<(PluginQuestionOccurrence, Option<String>, bool)> {
    let calls = crate::messages::plugin_question_calls_of(messages);
    let call = calls
        .iter()
        .find(|c| c.status == crate::messages::PluginQuestionCallStatus::Unreadable)?;
    let identity_question_id = match &call.annotation {
        PluginQuestionAnnotationRead::Unreadable { identity } => {
            identity.as_ref().map(|i| i.question_id.clone())
        }
        _ => None,
    };
    let Some(raw) = raw_annotation_at(messages, &call.occurrence) else {
        return Some((call.occurrence.clone(), identity_question_id, false));
    };
    let embedded = raw.get("occurrence").and_then(occurrence_of);
    let binding = embedded
        .as_ref()
        .filter(|e| same_occurrence(e, &call.occurrence));
    let binding_question_id = if binding.is_some() && text_value(raw.get("questionId")) {
        raw.get("questionId").and_then(Value::as_str).map(str::to_string)
    } else {
        None
    };
    // TS: `binding?.questionId ?? identity?.questionId` (:179).
    let question_id = binding_question_id.or(identity_question_id);
    Some((call.occurrence.clone(), question_id, binding.is_some()))
}

/// The reconcile entry gate (`src/server/plugin-questions.ts:231`):
/// true when a pending (answerable) question or any unreadable call
/// is present — including a malformed map that can never authorize a
/// quiet append. No pending/unreadable ⇒ reconcile writes nothing.
pub fn plugin_question_compatibility_pending(messages: &[Value]) -> bool {
    let calls = crate::messages::plugin_question_calls_of(messages);
    calls.iter().any(|c| {
        matches!(
            c.status,
            crate::messages::PluginQuestionCallStatus::Answerable
                | crate::messages::PluginQuestionCallStatus::Unreadable
        )
    })
}

/// TS `pluginQuestionCompatibilityAppends`
/// (`src/server/plugin-questions.ts:217-225`): at most one
/// cancellation. A pending question appends only when the live
/// resolver declares its saved contract `incompatible` (available and
/// unavailable both keep it pending); with no pending question, the
/// first unreadable call appends its quiet `unreadable-protocol`
/// cancellation iff the embedded binding makes it eligible. Once the
/// append is saved, the call resolves (`pluginQuestionResultMatches`)
/// and a second pass plans nothing — reconcile is idempotent.
pub fn plugin_question_compatibility_appends(
    messages: &[Value],
    resolve: impl Fn(&str, &str, u64) -> PluginQuestionTypeStatus,
) -> Vec<PluginQuestionCompatibilityAppend> {
    let calls = crate::messages::plugin_question_calls_of(messages);
    if let Some(pending) = calls
        .iter()
        .find(|c| c.status == crate::messages::PluginQuestionCallStatus::Answerable)
    {
        let Some(snapshot) = &pending.snapshot else {
            return Vec::new();
        };
        return if resolve(
            &snapshot.plugin_id,
            &snapshot.type_id,
            snapshot.contract_version,
        ) == PluginQuestionTypeStatus::Incompatible
        {
            vec![PluginQuestionCompatibilityAppend {
                occurrence: pending.occurrence.clone(),
                question_id: Some(snapshot.question_id.clone()),
                reason: "incompatible",
            }]
        } else {
            Vec::new()
        };
    }
    match unreadable_pending(messages) {
        Some((occurrence, question_id, true)) => vec![PluginQuestionCompatibilityAppend {
            occurrence,
            question_id,
            reason: "unreadable-protocol",
        }],
        _ => Vec::new(),
    }
}

/// Compact answer text is the sole text authority; labels identify
/// image channels. TS: `nativeAnswerContent` in
/// `src/core/native-messages.ts:217-224`.
pub fn native_answer_content(
    answer_text: &str,
    images: Option<&PluginSubmissionImages>,
) -> Vec<Value> {
    let mut content = vec![json!({"type": "text", "text": answer_text})];
    if let Some(images) = images {
        for (label, channel) in [
            ("Answer images", &images.answer),
            ("Question thinking images", &images.thinking),
            ("Reading thinking images", &images.reading_thinking),
        ] {
            if channel.is_empty() {
                continue;
            }
            content.push(json!({"type": "text", "text": format!("{label}:")}));
            content.extend(channel.iter().cloned());
        }
    }
    content
}

#[cfg(test)]
mod reconcile_tests {
    use super::*;
    use crate::messages::plugin_question_calls_of;

    // parity: learnharness/tests/plugin-question-native.test.ts:159-192
    // — spec 03 §3.3 / plugin-questions.ts:217-225. Fixtures mirror the
    // canonical posed snapshot from that test (nativePose).

    fn occurrence_json() -> Value {
        json!({
            "messageId": "pose", "contentIndex": 0,
            "toolCallId": "call~2", "toolName": "plugin_code"
        })
    }

    fn snapshot_json() -> Value {
        json!({
            "protocolVersion": 1, "pluginId": "fixture", "typeId": "code",
            "label": "Code answer", "variant": "probe", "questionId": "q-1",
            "occurrence": occurrence_json(), "contractVersion": 1,
            "input": {"question": "Write a value.\n", "payload": {"privateReference": "SECRET"}},
            "questionSchema": {"type": "object"},
            "answerSchema": {"anyOf": [{"type": "string"}]},
            "showThinking": true, "requiresAnswerRefinement": false
        })
    }

    fn canonical() -> Vec<Value> {
        vec![
            json!({"id": "u1", "role": "user", "content": [{"type": "text", "text": "Start"}], "timestamp": 1}),
            json!({
                "id": "pose", "role": "assistant", "stopReason": "toolUse", "timestamp": 2,
                "content": [{"type": "toolCall", "id": "call~2", "name": "plugin_code", "arguments": {"question": "Write a value.\n", "payload": {"privateReference": "SECRET"}}}],
                "lhQuestions": {"0": snapshot_json()}
            }),
        ]
    }

    /// The saved cancellation `plugin_cancellation_result` (lh-server)
    /// would mint for a plan entry, reduced to the fields the result
    /// match reads.
    fn cancellation_message(plan: &PluginQuestionCompatibilityAppend) -> Value {
        let mut details = serde_json::Map::new();
        details.insert("kind".into(), json!("plugin-question-cancelled"));
        if let Some(q) = &plan.question_id {
            details.insert("questionId".into(), json!(q));
        }
        details.insert(
            "occurrence".into(),
            json!({
                "messageId": plan.occurrence.message_id,
                "contentIndex": plan.occurrence.content_index,
                "toolCallId": plan.occurrence.tool_call_id,
                "toolName": plan.occurrence.tool_name,
            }),
        );
        details.insert("reason".into(), json!(plan.reason));
        json!({
            "id": "cancel-1", "role": "toolResult",
            "toolCallId": plan.occurrence.tool_call_id,
            "toolName": plan.occurrence.tool_name,
            "content": [{"type": "text", "text": "cancelled"}],
            "details": Value::Object(details),
            "lhQuestionOccurrence": json!({
                "messageId": plan.occurrence.message_id,
                "contentIndex": plan.occurrence.content_index,
                "toolCallId": plan.occurrence.tool_call_id,
                "toolName": plan.occurrence.tool_name,
            }),
            "isError": false, "timestamp": 3
        })
    }

    // parity: plugin-question-native.test.ts:164-168 — unavailable and
    // available keep the pending question; explicit incompatibility
    // plans the honest silent cancellation.
    #[test]
    fn incompatible_plans_cancellation_and_second_pass_is_noop() {
        let messages = canonical();
        assert!(plugin_question_compatibility_pending(&messages));
        for status in [
            PluginQuestionTypeStatus::Unavailable,
            PluginQuestionTypeStatus::Available,
        ] {
            assert!(
                plugin_question_compatibility_appends(&messages, |_, _, _| status).is_empty(),
                "{status:?} keeps the question pending"
            );
        }
        let seen = std::cell::RefCell::new(Vec::new());
        let plan = plugin_question_compatibility_appends(&messages, |p, t, v| {
            seen.borrow_mut().push((p.to_string(), t.to_string(), v));
            PluginQuestionTypeStatus::Incompatible
        });
        assert_eq!(
            seen.into_inner(),
            vec![("fixture".to_string(), "code".to_string(), 1)]
        );
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].reason, "incompatible");
        assert_eq!(plan[0].question_id.as_deref(), Some("q-1"));
        assert_eq!(plan[0].occurrence.tool_call_id, "call~2");
        assert_eq!(plan[0].occurrence.message_id, "pose");
        assert_eq!(plan[0].occurrence.content_index, 0);
        assert_eq!(plan[0].occurrence.tool_name, "plugin_code");

        // Idempotence: once the cancellation is saved, the call
        // resolves and the next reconcile plans (and writes) nothing.
        let mut settled = messages.clone();
        settled.push(cancellation_message(&plan[0]));
        assert!(plugin_question_calls_of(&settled).is_empty());
        assert!(!plugin_question_compatibility_pending(&settled));
        assert!(plugin_question_compatibility_appends(&settled, |_, _, _| {
            PluginQuestionTypeStatus::Incompatible
        })
        .is_empty());
    }

    // parity: plugin-question-native.test.ts:174-188 — quiet
    // cancellation requires the embedded binding; forged/malformed
    // metadata authorizes nothing.
    #[test]
    fn unreadable_quiet_cancellation_requires_binding() {
        let canonical = canonical();

        // Malformed map (`lhQuestions: null`): unreadable, but the
        // gate still opens and no quiet target is authorized.
        let mut malformed = canonical.clone();
        malformed[1]
            .as_object_mut()
            .unwrap()
            .insert("lhQuestions".into(), Value::Null);
        assert!(plugin_question_compatibility_pending(&malformed));
        assert!(plugin_question_compatibility_appends(&malformed, |_, _, _| {
            PluginQuestionTypeStatus::Unavailable
        })
        .is_empty());

        // Unknown protocol with the embedded occurrence binding but
        // no questionId: quiet append, no questionId carried.
        let mut unknown_ann = snapshot_json();
        unknown_ann
            .as_object_mut()
            .unwrap()
            .insert("protocolVersion".into(), json!(99));
        unknown_ann.as_object_mut().unwrap().remove("questionId");
        let mut unknown = canonical.clone();
        unknown[1]["lhQuestions"] = json!({"0": unknown_ann});
        assert!(plugin_question_compatibility_pending(&unknown));
        let plan = plugin_question_compatibility_appends(&unknown, |_, _, _| {
            PluginQuestionTypeStatus::Unavailable
        });
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].reason, "unreadable-protocol");
        assert_eq!(plan[0].question_id, None);
        assert_eq!(plan[0].occurrence.tool_call_id, "call~2");

        // Idempotence holds for the quiet append too.
        let mut settled = unknown.clone();
        settled.push(cancellation_message(&plan[0]));
        assert!(plugin_question_calls_of(&settled).is_empty());
        assert!(!plugin_question_compatibility_pending(&settled));
        assert!(plugin_question_compatibility_appends(&settled, |_, _, _| {
            PluginQuestionTypeStatus::Unavailable
        })
        .is_empty());
    }

    // parity: plugin-questions.ts:231 — a chat with no plugin
    // questions never enters reconcile's write path.
    #[test]
    fn no_plugin_questions_is_noop() {
        let messages = vec![
            json!({"id": "u1", "role": "user", "content": [{"type": "text", "text": "hi"}], "timestamp": 1}),
            json!({"id": "a1", "role": "assistant", "content": [{"type": "text", "text": "hello"}], "timestamp": 2}),
        ];
        assert!(!plugin_question_compatibility_pending(&messages));
        assert!(plugin_question_compatibility_appends(&messages, |_, _, _| {
            PluginQuestionTypeStatus::Incompatible
        })
        .is_empty());
        assert!(!plugin_question_compatibility_pending(&[]));
    }
}
