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
        submitted_at: value["submittedAt"].as_str().unwrap_or_default().to_string(),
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
            && result.get("toolName").and_then(Value::as_str)
                == Some(occurrence.tool_name.as_str())
        {
            if result.get("isError") == Some(&Value::Bool(true)) {
                return None;
            }
            let snapshot = result
                .get("details")
                .and_then(|d| d.get("pluginProblem"))?;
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
