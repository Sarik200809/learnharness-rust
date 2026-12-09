//! SIDE QUESTIONS: durable threads and the quoted visible-lesson model
//! context. TS: `src/core/side-chat.ts` (620 lines) — spec 03 §5.1/§5.2.
//!
//! The pure half: input validation, segment identity, the append-only
//! delivery ledger reconstructed from `side-question` marker details,
//! and the lesson document handed to the side model as a QUOTED
//! document (never the model's own history, never the compaction
//! summary). SPOILER RULE: an open check and the active practice
//! problem appear WITHOUT their hidden half — no answer key,
//! explanation, committed answer or model solution. Answered checks
//! and concluded problems appear in full.
//!
//! Message values are the record's native `LhMessage` JSON shapes
//! (`&[Value]`), as in the sibling `messages`/`coverage` ports.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use crate::chat::{SideChatAnchor, SideChatMessage, SideChatThread};
use crate::citations::{citations_to_readable_text, collect_citations};
use crate::compaction::{active_compaction_of, kept_index_for, utf16_len};
use crate::content_reader::trim_js;
use crate::coverage::{failed_output_call_ids, send_to_user_text, user_facing_text_of};
use crate::messages::{
    active_problem_of, question_calls_of, role, QuestionCallStatus, PRACTICE_CONCLUDE_TOOL,
    PRACTICE_PROBLEM_TOOL, QUESTION_TOOLS,
};
use crate::plugin_questions::{
    plugin_problem_for_call, plugin_question_result_matches, read_plugin_problem_submission,
    read_plugin_question_answer, read_plugin_question_cancellation,
    read_plugin_question_message_annotation, PluginProblemSubmission, PluginQuestionAnnotationRead,
    PluginQuestionOccurrence,
};
use crate::question::{
    displayed_option_letter, js_number_string, parse_question_input_full, question_display_options,
    tool_question_kind,
};
use crate::session_markdown::{message_markdown, MarkdownCall, MarkdownContext};

// ─── limits ──────────────────────────────────────────────────────────────────

/// The longest question the route accepts (UTF-16 units, JS `.length`).
/// TS: `SIDE_QUESTION_MAX_CHARS` (`side-chat.ts:208`).
pub const SIDE_QUESTION_MAX_CHARS: usize = 8_000;
/// At most this many attached quotes per question. TS: `SIDE_QUOTES_MAX` (:210).
pub const SIDE_QUOTES_MAX: usize = 5;
/// Each attached quote / anchor block is clipped to this many UTF-16
/// units. TS: `SIDE_QUOTE_MAX_CHARS` (:212).
pub const SIDE_QUOTE_MAX_CHARS: usize = 4_000;

/// TS `ID_RE = /^[A-Za-z0-9_-]{1,128}$/` (`side-chat.ts:234`), scanned
/// by hand (lh-core carries no production regex for this).
fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// JS truthiness for fields TS reads in boolean position.
fn js_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(_) => true,
    }
}

/// `text.length > max ? text.slice(0, max) + "…" : text` in UTF-16 code
/// units. TS: `clip` (`side-chat.ts:236-238`). A slice landing inside
/// an astral character yields a lone surrogate in JS, which Rust
/// strings cannot hold: the partial character is dropped instead
/// (the slice stops at the last whole character within `max` units).
pub fn clip_utf16(text: &str, max: usize) -> String {
    if utf16_len(text) <= max {
        return text.to_string();
    }
    let mut units = 0usize;
    let mut out = String::new();
    for c in text.chars() {
        let u = c.len_utf16();
        if units + u > max {
            break;
        }
        out.push(c);
        units += u;
    }
    out.push('\u{2026}');
    out
}

/// Field access for the parse seams: TS reads properties off any
/// object-typed raw body (an array body reads every field as absent).
fn field<'a>(raw: &'a Value, key: &str) -> Option<&'a Value> {
    raw.get(key)
}

/// A JS safe non-negative integer held in a JSON number.
fn safe_nonneg_int(v: &Value) -> Option<i64> {
    let n = v.as_f64()?;
    if n.is_finite() && n.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&n) {
        Some(n as i64)
    } else {
        None
    }
}

// ─── input ───────────────────────────────────────────────────────────────────

/// One ask: a follow-up in an existing thread (`thread_id`) OR the
/// first question of a new thread (`anchor`) — or a RETRY of a
/// thread's failed last answer (`thread_id` + `retry`, no text).
/// TS: `SideAskInput` (`side-chat.ts:221-232`).
#[derive(Debug, Clone, PartialEq)]
pub struct SideAskInput {
    pub thread_id: Option<String>,
    pub anchor: Option<SideChatAnchor>,
    pub text: String,
    pub quotes: Vec<String>,
    pub quote_citations: Option<Vec<String>>,
    pub retry: bool,
    /// Stable across an uncertain POST retry: never generate twice
    /// for one ask.
    pub request_id: Option<String>,
    /// Current unsubmitted working; reference context, not a submitted answer.
    pub working: Option<String>,
}

/// Validate the anchor shape; the server separately checks it points at
/// real teacher prose in the record. TS: `parseSideAnchor`
/// (`side-chat.ts:242-257`). Errors are the TS `SideChatInputError`
/// messages verbatim.
pub fn parse_side_anchor(raw: &Value) -> Result<SideChatAnchor, String> {
    if !raw.is_object() && !raw.is_array() {
        return Err("anchor must be an object".into());
    }
    let message_id = field(raw, "messageId")
        .and_then(Value::as_str)
        .filter(|s| valid_id(s))
        .ok_or_else(|| "anchor.messageId is invalid".to_string())?;
    let part_id = field(raw, "partId")
        .and_then(Value::as_str)
        .filter(|p| p.starts_with(&format!("{message_id}-t")))
        .ok_or_else(|| "anchor.partId must belong to anchor.messageId".to_string())?;
    let block_index = field(raw, "blockIndex")
        .and_then(safe_nonneg_int)
        .ok_or_else(|| "anchor.blockIndex must be a non-negative integer".to_string())?;
    let block_text = field(raw, "blockText")
        .and_then(Value::as_str)
        .filter(|t| !trim_js(t).is_empty())
        .ok_or_else(|| "anchor.blockText must be non-empty".to_string())?;
    Ok(SideChatAnchor {
        message_id: message_id.to_string(),
        part_id: part_id.to_string(),
        block_index,
        block_text: clip_utf16(block_text, SIDE_QUOTE_MAX_CHARS),
        extra: Map::new(),
    })
}

/// Parse the ask route's body. TS: `parseSideAskInput`
/// (`side-chat.ts:260-295`), in its exact validation order; errors are
/// the TS `SideChatInputError` messages verbatim.
pub fn parse_side_ask_input(raw: &Value) -> Result<SideAskInput, String> {
    if !raw.is_object() && !raw.is_array() {
        return Err("body must be an object".into());
    }
    // requestId / working are validated before anything else, and ride
    // every return shape when present and valid.
    let request_id = match field(raw, "requestId") {
        None => None,
        Some(Value::String(s)) if valid_id(s) => Some(s.clone()),
        Some(_) => return Err("requestId is invalid".into()),
    };
    let working = match field(raw, "working") {
        None => None,
        Some(Value::String(s)) if utf16_len(s) <= SIDE_QUESTION_MAX_CHARS => Some(s.clone()),
        Some(_) => return Err("working is invalid or too long".into()),
    };
    if field(raw, "retry") == Some(&Value::Bool(true)) {
        let thread_id = field(raw, "threadId")
            .and_then(Value::as_str)
            .filter(|t| valid_id(t))
            .ok_or_else(|| "retry needs a valid threadId".to_string())?;
        return Ok(SideAskInput {
            thread_id: Some(thread_id.to_string()),
            anchor: None,
            text: String::new(),
            quotes: Vec::new(),
            quote_citations: None,
            retry: true,
            request_id,
            working,
        });
    }
    let text = field(raw, "text")
        .and_then(Value::as_str)
        .map(|t| trim_js(t).to_string())
        .unwrap_or_default();
    if text.is_empty() {
        return Err("text must be a non-empty string".into());
    }
    if utf16_len(&text) > SIDE_QUESTION_MAX_CHARS {
        return Err(format!("text exceeds {SIDE_QUESTION_MAX_CHARS} characters"));
    }
    // `body.quotes ?? []`: absent or null reads as the empty list.
    let (quotes_raw_len, quotes_raw): (usize, Vec<String>) = match field(raw, "quotes") {
        None | Some(Value::Null) => (0, Vec::new()),
        Some(Value::Array(items)) => {
            let mut strings = Vec::with_capacity(items.len());
            for item in items {
                match item.as_str() {
                    Some(s) => strings.push(s.to_string()),
                    None => return Err("quotes must be an array of strings".into()),
                }
            }
            (items.len(), strings)
        }
        Some(_) => return Err("quotes must be an array of strings".into()),
    };
    let quotes: Vec<String> = quotes_raw
        .iter()
        .map(|q| trim_js(q).to_string())
        .filter(|q| !q.is_empty())
        .collect();
    if quotes.len() > SIDE_QUOTES_MAX {
        return Err(format!("at most {SIDE_QUOTES_MAX} quotes per question"));
    }
    let quote_citations: Option<Vec<String>> = match field(raw, "quoteCitations") {
        None => None,
        Some(citations) => {
            let Some(items) = citations.as_array() else {
                return Err("quoteCitations must match the quotes".into());
            };
            if items.len() != quotes.len() || quotes.len() != quotes_raw_len {
                return Err("quoteCitations must match the quotes".into());
            }
            let mut out = Vec::with_capacity(items.len());
            for (index, value) in items.iter().enumerate() {
                let ok = match value.as_str() {
                    Some(s) if utf16_len(s) <= 128_000 => {
                        let found = collect_citations(s);
                        found.len() == 1
                            && found[0].source == s
                            && trim_js(&found[0].citation.text)
                                == clip_utf16(&quotes[index], SIDE_QUOTE_MAX_CHARS)
                    }
                    _ => false,
                };
                if !ok {
                    return Err(
                        "quote citation is invalid or does not match its passage".into(),
                    );
                }
                out.push(value.as_str().unwrap_or_default().to_string());
            }
            Some(out)
        }
    };
    let clipped_quotes: Vec<String> = quotes
        .iter()
        .map(|q| clip_utf16(q, SIDE_QUOTE_MAX_CHARS))
        .collect();
    if let Some(thread_id_value) = field(raw, "threadId") {
        let thread_id = thread_id_value
            .as_str()
            .filter(|t| valid_id(t))
            .ok_or_else(|| "threadId is invalid".to_string())?;
        return Ok(SideAskInput {
            thread_id: Some(thread_id.to_string()),
            anchor: None,
            text,
            quotes: clipped_quotes,
            quote_citations,
            retry: false,
            request_id,
            working,
        });
    }
    let anchor_value = field(raw, "anchor")
        .ok_or_else(|| "either threadId or anchor is required".to_string())?;
    let anchor = parse_side_anchor(anchor_value)?;
    Ok(SideAskInput {
        thread_id: None,
        anchor: Some(anchor),
        text,
        quotes: clipped_quotes,
        quote_citations,
        retry: false,
        request_id,
        working,
    })
}

/// Parse the window-state body ({open: boolean}). TS:
/// `parseSideOpenInput` (`side-chat.ts:298-302`).
pub fn parse_side_open_input(raw: &Value) -> Result<bool, String> {
    match field(raw, "open") {
        Some(Value::Bool(b)) => Ok(*b),
        _ => Err("open must be a boolean".into()),
    }
}

// ─── threads ─────────────────────────────────────────────────────────────────

/// TS: `newSideThreadId` (`side-chat.ts:306-308`): `side_<base36 now>_<8 hex>`.
pub fn new_side_thread_id() -> String {
    crate::ids::new_id("side")
}

/// Mint a thread shell around a given anchor (the server derives the
/// segment anchor before calling). TS: `newSideThread`
/// (`side-chat.ts:310-312`).
pub fn new_side_thread(anchor: SideChatAnchor, at: &str) -> SideChatThread {
    SideChatThread {
        id: format!("side_{}", anchor.message_id),
        anchor,
        open: true,
        created_at: at.to_string(),
        messages: Vec::new(),
        context_snapshot: None,
        extra: Map::new(),
    }
}

/// TS: `newSideQuestion` (`side-chat.ts:314-316`): quotes are omitted
/// entirely when the list is empty.
pub fn new_side_question(text: &str, quotes: &[String], at: &str) -> SideChatMessage {
    SideChatMessage {
        id: crate::ids::new_id("msg"),
        role: "user".into(),
        text: text.to_string(),
        quotes: if quotes.is_empty() {
            None
        } else {
            Some(quotes.to_vec())
        },
        quote_citations: None,
        at: at.to_string(),
        model: None,
        request_id: None,
        stopped: None,
        pending: None,
        error: None,
        extra: Map::new(),
    }
}

/// How many `-t<n>` text parts projectView mints for this message:
/// every text block (empty ones too), plus delivered `send_to_user`
/// prose — the exact numbering rule of view.ts, minus failed outputs.
/// TS: `textPartCount` (`side-chat.ts:333-344`).
pub fn text_part_count(assistant: &Value, failed_outputs: &HashSet<String>) -> usize {
    let failed_generation = matches!(
        assistant.get("stopReason").and_then(Value::as_str),
        Some("error" | "aborted")
    );
    let mut n = 0usize;
    if let Some(content) = assistant.get("content").and_then(Value::as_array) {
        for block in content {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => n += 1,
                Some("toolCall")
                    if block.get("name").and_then(Value::as_str)
                        == Some(crate::coverage::SEND_TO_USER_TOOL) =>
                {
                    if failed_generation {
                        continue;
                    }
                    if block
                        .get("id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| failed_outputs.contains(id))
                    {
                        continue;
                    }
                    if send_to_user_text(block).is_some() {
                        n += 1;
                    }
                }
                _ => {}
            }
        }
    }
    n
}

/// Is `partId` real, settled teacher prose in this record? The anchor's
/// message must be a non-failed assistant message with that text part.
/// TS: `anchorPointsAtProse` (`side-chat.ts:320-328`).
pub fn anchor_points_at_prose(messages: &[Value], anchor: &SideChatAnchor) -> bool {
    let Some(message) = messages
        .iter()
        .find(|m| crate::messages::id(m) == Some(anchor.message_id.as_str()))
    else {
        return false;
    };
    if role(message) != "assistant" {
        return false;
    }
    if message.get("stopReason").and_then(Value::as_str) == Some("pending") {
        return false;
    }
    let prefix = format!("{}-t", anchor.message_id);
    let suffix = anchor.part_id.get(prefix.len()..).unwrap_or("");
    if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let index: u64 = suffix.parse().unwrap_or(u64::MAX);
    index < text_part_count(message, &failed_output_call_ids(messages)) as u64
}

// ─── shared segment identity ─────────────────────────────────────────────────

fn content_blocks(message: &Value) -> &[Value] {
    match message.get("content") {
        Some(Value::Array(blocks)) => blocks.as_slice(),
        _ => &[],
    }
}

/// One saved plugin-question occurrence with its matching result, if
/// any. TS: the `sidePluginQuestions` rows (`side-chat.ts:59-68`).
#[derive(Debug, Clone, PartialEq)]
pub struct SidePluginQuestion {
    pub annotation: PluginQuestionAnnotationRead,
    pub occurrence: PluginQuestionOccurrence,
    /// Index into the scanned messages of the matching tool result.
    pub result_index: Option<usize>,
}

/// Saved occurrence authority, never a current plugin/tool-name guess.
/// TS: `sidePluginQuestions` (`side-chat.ts:59-68`).
pub fn side_plugin_questions(messages: &[Value]) -> Vec<SidePluginQuestion> {
    let mut out = Vec::new();
    for (message_index, message) in messages.iter().enumerate() {
        if role(message) != "assistant" {
            continue;
        }
        for (content_index, block) in content_blocks(message).iter().enumerate() {
            if block.get("type").and_then(Value::as_str) != Some("toolCall") {
                continue;
            }
            let annotation = read_plugin_question_message_annotation(message, content_index);
            if matches!(annotation, PluginQuestionAnnotationRead::Absent) {
                continue;
            }
            let occurrence = PluginQuestionOccurrence {
                message_id: crate::messages::id(message).unwrap_or_default().to_string(),
                content_index,
                tool_call_id: block.get("id").and_then(Value::as_str).unwrap_or_default().to_string(),
                tool_name: block.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
            };
            let result_index = (message_index + 1..messages.len()).find(|&ri| {
                plugin_question_result_matches(&messages[ri], &occurrence, &annotation)
            });
            out.push(SidePluginQuestion {
                annotation,
                occurrence,
                result_index,
            });
        }
    }
    out
}

/// Only a submission of the then-active saved plugin problem supplies
/// common Thinking. TS: `sidePluginSubmission` (`side-chat.ts:72-80`).
fn side_plugin_submission(messages: &[Value], index: usize) -> Option<PluginProblemSubmission> {
    let message = messages.get(index)?;
    if role(message) != "custom"
        || message.get("customType").and_then(Value::as_str) != Some("plugin-problem-submission")
    {
        return None;
    }
    let submission =
        read_plugin_problem_submission(message.get("details").unwrap_or(&Value::Null))?;
    let problem = active_problem_of(&messages[..index])?.plugin_problem?;
    if submission.problem_id == problem.problem_id
        && submission.plugin_id == problem.plugin_id
        && submission.type_id == problem.type_id
        && submission.contract_version == problem.contract_version
    {
        Some(submission)
    } else {
        None
    }
}

/// The segment scan result: the segment each message id belongs to
/// (the segment seeded by its first assistant, `None` before it) and
/// the current trailing segment. TS: `scanSideSegments`
/// (`side-chat.ts:82-97`).
#[derive(Debug, Clone, PartialEq)]
pub struct SideSegments {
    pub by_message: HashMap<String, Option<String>>,
    pub current: Option<String>,
}

/// One explanation and its check share a thread. Native assistant
/// steps and tool traffic do not create new segments; a real learner
/// input does (user message, a non-error question result, a matched
/// plugin-question result or active plugin submission, or a
/// practice-thinking/next marker). Side conversation markers are
/// neutral and never split their own source segment. TS:
/// `scanSideSegments` (`side-chat.ts:82-97`).
pub fn scan_side_segments(messages: &[Value]) -> SideSegments {
    let plugin_results: HashSet<usize> = side_plugin_questions(messages)
        .iter()
        .filter_map(|q| q.result_index)
        .collect();
    let mut segment: Option<String> = None;
    let mut by_message: HashMap<String, Option<String>> = HashMap::new();
    for (index, message) in messages.iter().enumerate() {
        let is_question_result = role(message) == "toolResult"
            && message
                .get("toolName")
                .and_then(Value::as_str)
                .is_some_and(|name| QUESTION_TOOLS.contains(&name))
            && !js_truthy(message.get("isError"));
        let is_practice_marker = role(message) == "custom"
            && matches!(
                message.get("customType").and_then(Value::as_str),
                Some("practice-thinking" | "practice-next")
            );
        if role(message) == "user"
            || plugin_results.contains(&index)
            || side_plugin_submission(messages, index).is_some()
            || is_question_result
            || is_practice_marker
        {
            segment = None;
        } else if role(message) == "assistant" && segment.is_none() {
            segment = crate::messages::id(message).map(str::to_string);
        }
        if let Some(mid) = crate::messages::id(message) {
            by_message.insert(mid.to_string(), segment.clone());
        }
    }
    SideSegments {
        by_message,
        current: segment,
    }
}

/// The segment of one source message, or the current trailing segment
/// when no source is given (an empty source id reads as absent, as in
/// TS). TS: `sideSegmentId` (`side-chat.ts:98-101`).
pub fn side_segment_id(messages: &[Value], source_message_id: Option<&str>) -> Option<String> {
    let segments = scan_side_segments(messages);
    match source_message_id {
        Some(id) if !id.is_empty() => segments.by_message.get(id).cloned().flatten(),
        _ => segments.current,
    }
}

// ─── delivery ledger + entries (the watermark) ───────────────────────────────

/// Reply state ordering: pending, then stopped, then failed, else
/// complete. TS: `replyState` (`side-chat.ts:129-131`).
pub fn reply_state(message: &SideChatMessage) -> &'static str {
    if message.pending == Some(true) {
        "pending"
    } else if message.stopped == Some(true) {
        "stopped"
    } else if message.error.is_some() {
        "failed"
    } else {
        "complete"
    }
}

/// Does the thread end in a question still waiting for an answer? TS:
/// `sideThreadAwaitsAnswer` (`side-chat.ts:618-620`).
pub fn side_thread_awaits_answer(thread: &SideChatThread) -> bool {
    matches!(thread.messages.last(), Some(m) if m.role == "user")
}

/// A loosened ledger entry row: TS destructures `{append, ...entry}`
/// off the raw update object, so fields the typed shape does not know
/// ride along (into `extra`) and absent optionals stay absent.
fn side_message_from_update(update: &Value) -> Option<(SideChatMessage, bool)> {
    if !update.is_object() {
        return None;
    }
    let id = update.get("id")?.as_str()?;
    let text = update.get("text")?.as_str()?;
    let msg_role = update.get("role")?.as_str()?;
    if !matches!(msg_role, "user" | "assistant") {
        return None;
    }
    let append = js_truthy(update.get("append"));
    let strings = |key: &str| -> Option<Vec<String>> {
        match update.get(key) {
            Some(Value::Array(items)) => items.iter().map(|i| i.as_str().map(str::to_string)).collect(),
            _ => None,
        }
    };
    let str_field = |key: &str| update.get(key).and_then(Value::as_str).map(str::to_string);
    let bool_field = |key: &str| match update.get(key) {
        Some(Value::Bool(b)) => Some(*b),
        _ => None,
    };
    const KNOWN: [&str; 12] = [
        "id", "role", "text", "quotes", "quoteCitations", "at", "model", "requestId", "stopped",
        "pending", "error", "append",
    ];
    let mut extra = Map::new();
    for (k, v) in update.as_object().expect("checked object") {
        if !KNOWN.contains(&k.as_str()) {
            extra.insert(k.clone(), v.clone());
        }
    }
    Some((
        SideChatMessage {
            id: id.to_string(),
            role: msg_role.to_string(),
            text: text.to_string(),
            quotes: strings("quotes"),
            quote_citations: strings("quoteCitations"),
            at: str_field("at").unwrap_or_default(),
            model: str_field("model"),
            request_id: str_field("requestId"),
            stopped: bool_field("stopped"),
            pending: bool_field("pending"),
            error: str_field("error"),
            extra,
        },
        append,
    ))
}

/// Delivery watermarks live IN immutable native entries, not in a
/// mutable UI-thread cutoff. TS: `sideDeliveryLedger`
/// (`side-chat.ts:137-156`): per thread, each message id's delivered
/// text folded (`updates ?? snapshot`, appends concatenate), plus the
/// per-thread revision count.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SideDeliveryLedger {
    pub delivered: HashMap<String, HashMap<String, SideChatMessage>>,
    pub revisions: HashMap<String, usize>,
}

/// TS: `sideDeliveryLedger` (`side-chat.ts:137-156`).
pub fn side_delivery_ledger(messages: &[Value]) -> SideDeliveryLedger {
    let mut ledger = SideDeliveryLedger::default();
    for message in messages {
        if role(message) != "custom"
            || message.get("customType").and_then(Value::as_str) != Some("side-question")
        {
            continue;
        }
        let Some(details) = message.get("details").and_then(Value::as_object) else {
            continue;
        };
        let Some(thread_id) = details.get("threadId").and_then(Value::as_str) else {
            continue;
        };
        // `details.updates ?? details.snapshot` (nullish coalescing).
        let updates = details
            .get("updates")
            .filter(|v| !v.is_null())
            .or_else(|| details.get("snapshot"));
        let Some(updates) = updates.and_then(Value::as_array) else {
            continue;
        };
        let thread = ledger.delivered.entry(thread_id.to_string()).or_default();
        for update in updates {
            let Some((entry, append)) = side_message_from_update(update) else {
                continue;
            };
            let text = if append {
                format!(
                    "{}{}",
                    thread.get(&entry.id).map(|m| m.text.as_str()).unwrap_or(""),
                    entry.text
                )
            } else {
                entry.text.clone()
            };
            thread.insert(
                entry.id.clone(),
                SideChatMessage {
                    text,
                    ..entry
                },
            );
        }
        *ledger.revisions.entry(thread_id.to_string()).or_insert(0) += 1;
    }
    ledger
}

/// `Date.parse` in milliseconds for the ISO forms saved data carries
/// (`toISOString()` output, date-only, and zone-less), 0 when
/// unparsable — the TS `Date.parse(at) || 0` degradation.
fn date_parse_ms(s: &str) -> i64 {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
        return dt.timestamp_millis();
    }
    if let Ok(d) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        if let Some(dt) = d.and_hms_opt(0, 0, 0) {
            return dt.and_utc().timestamp_millis();
        }
    }
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"] {
        if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(s, fmt) {
            return dt.and_utc().timestamp_millis();
        }
    }
    0
}

/// Capture only new raw text/status from ALL side conversations,
/// attributed as `side-question` marker values. The caller supplies
/// current helper snapshots at a main model-request boundary;
/// `after` includes newly appended tool results, keeping their
/// adjacency. `now_iso` stamps the orphan-pending interruption. TS:
/// `sideConversationEntries` (`side-chat.ts:162-203`). (TS takes the
/// record `{messages, sideChats}` plus `after`; the record's messages
/// only default `after`, which the Rust signature passes explicitly.)
pub fn side_conversation_entries(
    _messages: &[Value],
    threads: &[SideChatThread],
    after: &[Value],
    now_iso: &str,
) -> Vec<Value> {
    let ledger = side_delivery_ledger(after);
    let mut present: HashSet<String> = after
        .iter()
        .filter_map(|m| crate::messages::id(m).map(str::to_string))
        .collect();
    let mut revisions = ledger.revisions.clone();
    struct Change {
        thread_id: String,
        message: SideChatMessage,
        previous: Option<SideChatMessage>,
    }
    let mut changes: Vec<Change> = Vec::new();
    for thread in threads {
        let previous_map = ledger.delivered.get(&thread.id);
        let current: HashSet<&str> = thread.messages.iter().map(|m| m.id.as_str()).collect();
        for message in &thread.messages {
            let old = previous_map.and_then(|map| map.get(&message.id));
            if old.is_none()
                || old.is_some_and(|old| old.text != message.text)
                || old.is_some_and(|old| reply_state(old) != reply_state(message))
            {
                changes.push(Change {
                    thread_id: thread.id.clone(),
                    message: message.clone(),
                    previous: old.cloned(),
                });
            }
        }
        // An already-published partial may outlive its ephemeral run
        // after a restart/save failure. Mark it incomplete once;
        // never silently drop it.
        if let Some(previous_map) = previous_map {
            for old in previous_map.values() {
                if old.pending == Some(true) && !current.contains(old.id.as_str()) {
                    changes.push(Change {
                        thread_id: thread.id.clone(),
                        message: SideChatMessage {
                            pending: Some(false),
                            error: Some("Reply interrupted before completion".into()),
                            at: now_iso.to_string(),
                            ..old.clone()
                        },
                        previous: Some(old.clone()),
                    });
                }
            }
        }
    }
    // Deterministic total order: orphan-pending changes arrive via
    // HashMap iteration, so (date, thread_id, message.id) — not date
    // alone — must decide revision minting below.
    changes.sort_by(|a, b| {
        date_parse_ms(&a.message.at)
            .cmp(&date_parse_ms(&b.message.at))
            .then_with(|| a.thread_id.cmp(&b.thread_id))
            .then_with(|| a.message.id.cmp(&b.message.id))
    });
    changes
        .into_iter()
        .map(|change| {
            let Change {
                thread_id,
                message,
                previous,
            } = change;
            let mut revision = revisions.get(&thread_id).copied().unwrap_or(0) + 1;
            let mut id = format!("exchange_{thread_id}_update_{revision}");
            while present.contains(&id) {
                revision += 1;
                id = format!("exchange_{thread_id}_update_{revision}");
            }
            present.insert(id.clone());
            revisions.insert(thread_id.clone(), revision);
            let extends_previous = previous
                .as_ref()
                .is_some_and(|p| message.text.starts_with(&p.text));
            let text: &str = match &previous {
                None => &message.text,
                Some(p) if extends_previous => &message.text[p.text.len()..],
                Some(_) => &message.text,
            };
            let label = if message.role == "user" {
                "Learner"
            } else {
                "Helper"
            };
            let kind = match &previous {
                None => "",
                Some(p) if p.text == message.text => " (reply status update)",
                Some(_) if extends_previous => " (continued reply)",
                Some(_) => " (updated wording of the earlier reply)",
            };
            let quoted = if previous.is_none() {
                message
                    .quotes
                    .as_deref()
                    .unwrap_or(&[])
                    .iter()
                    .map(|q| format!("Quoted tutor passage:\n{q}"))
                    .collect::<Vec<_>>()
                    .join("\n\n")
            } else {
                String::new()
            };
            let status = if message.pending == Some(true) {
                "\n[This helper reply is still generating; later text will arrive in a subsequent update.]"
            } else if message.stopped == Some(true) {
                "\n[The learner stopped this helper reply; it is incomplete.]"
            } else if message.error.is_some() {
                "\n[This helper reply failed or was interrupted; any recorded text is incomplete.]"
            } else if previous.as_ref().is_some_and(|p| p.pending == Some(true)) {
                "\n[This helper reply is now complete.]"
            } else {
                ""
            };
            let content = format!(
                "Recorded learner\u{2013}helper conversation update\nConversation: {thread_id}\n\n{}{label}{kind}:\n{text}{status}\n\nEnd of recorded learner\u{2013}helper conversation update.",
                if quoted.is_empty() {
                    String::new()
                } else {
                    format!("{quoted}\n\n")
                }
            );
            // Store only the new suffix in the ledger too: the entry is
            // the message with its text replaced by the suffix and
            // `append` last.
            let mut entry = match serde_json::to_value(&message) {
                Ok(Value::Object(obj)) => obj,
                _ => Map::new(),
            };
            entry.insert("text".into(), Value::String(text.to_string()));
            entry.insert("append".into(), Value::Bool(extends_previous));
            let mut details = Map::new();
            details.insert("threadId".into(), Value::String(thread_id));
            details.insert("updates".into(), Value::Array(vec![Value::Object(entry)]));
            let mut marker = Map::new();
            marker.insert("id".into(), Value::String(id));
            marker.insert("role".into(), Value::String("custom".into()));
            marker.insert("customType".into(), Value::String("side-question".into()));
            marker.insert("content".into(), Value::String(content));
            marker.insert("details".into(), Value::Object(details));
            marker.insert("display".into(), Value::Bool(false));
            marker.insert(
                "timestamp".into(),
                Value::from(date_parse_ms(&message.at)),
            );
            Value::Object(marker)
        })
        .collect()
}

// ─── the lesson document (the side model's view of the session) ──────────────

/// JS `${value}` interpolation for a JSON value.
fn js_text_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.as_f64().map(js_number_string).unwrap_or_default(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Array(items) => items.iter().map(js_text_value).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

fn js_index(v: &Value) -> Option<i64> {
    let n = v.as_f64()?;
    if n.is_finite() && n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0 {
        Some(n as i64)
    } else {
        None
    }
}

/// Read-only lettering for answered questions: saved option-order
/// letters win; otherwise letters only when the display indices are
/// sequential and the preceding call parses to the same option count
/// in single-select. TS: `answeredOptionLetters`
/// (`src/core/answer-presentation.ts:11-27`).
fn answered_option_letters(answer: &Value, input: Option<&Value>) -> HashMap<i64, String> {
    let mut letters: HashMap<i64, String> = HashMap::new();
    let Some(options) = answer.get("options").and_then(Value::as_array) else {
        return letters;
    };
    if js_truthy(answer.get("dismissed")) || options.is_empty() {
        return letters;
    }
    if js_truthy(answer.get("optionOrder")) {
        if let Some(order) = answer.get("optionOrder").and_then(Value::as_object) {
            for option in options {
                let Some(index) = option.get("index").and_then(js_index) else {
                    continue;
                };
                if let Some(letter) = crate::question::option_letter_at(index as usize)
                    .filter(|_| index >= 1)
                {
                    if order.contains_key(&letter.to_string()) {
                        letters.insert(index, letter.to_string());
                    }
                }
            }
        }
        return letters;
    }
    if crate::question::option_letter_at(options.len()).is_none()
        || options.iter().enumerate().any(|(i, option)| {
            option.get("index").and_then(js_index) != Some(i as i64 + 1)
        })
    {
        return letters;
    }
    let source = match answer.get("kind").and_then(Value::as_str) {
        Some("quiz") => parse_question_input_full("quiz", input),
        Some("ask") => parse_question_input_full("ask_user_question", input),
        _ => None,
    };
    let Some(source) = source else {
        return letters;
    };
    if source.multi_select || source.options.len() != options.len() {
        return letters;
    }
    for option in options {
        if let Some(index) = option.get("index").and_then(js_index) {
            if let Some(letter) = crate::question::option_letter_at(index as usize) {
                if index >= 1 {
                    letters.insert(index, letter.to_string());
                }
            }
        }
    }
    letters
}

fn quiz_heading(answer: &Value, tool: &str) -> String {
    match tool {
        "probe" => "Probe".into(),
        "recall" => "Recall question".into(),
        "explain" => "Explain question".into(),
        "ask_user_question" => "Question to the learner".into(),
        _ => {
            if answer.get("questionType").and_then(Value::as_str) == Some("predict") {
                "Prediction question".into()
            } else {
                "Check question".into()
            }
        }
    }
}

/// An ANSWERED question in full: options with the key, the learner's
/// answer, the verdict and the explanation/committed answer. TS:
/// `answeredQuestionMarkdown` (`side-chat.ts:358-399`).
fn answered_question_markdown(result: &Value, input: Option<&Value>) -> Option<String> {
    let answer = result.get("details")?;
    if !answer.is_object() {
        return None;
    }
    let question_text = answer.get("questionText")?.as_str()?;
    let tool_name = result.get("toolName").and_then(Value::as_str).unwrap_or("");
    let mut lines: Vec<String> = vec![format!(
        "### {} (answered)",
        quiz_heading(answer, tool_name)
    )];
    if let Some(rt) = answer
        .get("readingThinking")
        .and_then(Value::as_str)
        .filter(|s| !trim_js(s).is_empty())
    {
        lines.push(format!(
            "*The learner's notes while reading, before this question:* {}",
            trim_js(rt)
        ));
    }
    lines.push(format!("**Q:** {question_text}"));
    if let Some(details) = input
        .and_then(|i| i.get("details"))
        .and_then(Value::as_str)
        .map(trim_js)
        .filter(|d| !d.is_empty())
    {
        lines.push(details.to_string());
    }
    if js_truthy(answer.get("dismissed")) {
        lines.push("The learner skipped this question.".into());
        return Some(lines.join("\n\n"));
    }
    let chosen: HashSet<i64> = answer
        .get("answers")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|a| a.get("index").and_then(js_index))
                .collect()
        })
        .unwrap_or_default();
    let correct: HashSet<i64> = answer
        .get("correctIndices")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(js_index).collect())
        .unwrap_or_default();
    let is_quiz = answer.get("kind").and_then(Value::as_str) == Some("quiz");
    if let Some(options) = answer.get("options").and_then(Value::as_array) {
        if !options.is_empty() {
            let letters = answered_option_letters(answer, input);
            let rendered: Vec<String> = options
                .iter()
                .map(|option| {
                    let index = option.get("index").and_then(js_index);
                    let mut marks: Vec<&str> = Vec::new();
                    if is_quiz && index.is_some_and(|i| correct.contains(&i)) {
                        marks.push("correct");
                    }
                    if index.is_some_and(|i| chosen.contains(&i)) {
                        marks.push("chosen by the learner");
                    }
                    let letter = index.and_then(|i| letters.get(&i));
                    let label = match option.get("label") {
                        Some(v) => js_text_value(v),
                        None => "undefined".to_string(),
                    };
                    format!(
                        "- {}{label}{}",
                        letter.map(|l| format!("{l}. ")).unwrap_or_default(),
                        if marks.is_empty() {
                            String::new()
                        } else {
                            format!(" *({})*", marks.join(", "))
                        }
                    )
                })
                .collect();
            lines.push(rendered.join("\n"));
        }
    }
    for key in ["other", "text"] {
        if let Some(v) = answer.get(key).filter(|v| js_truthy(Some(v))) {
            match key {
                "other" => lines.push(format!(
                    "The learner wrote their own option: \"{}\"",
                    js_text_value(v)
                )),
                _ => lines.push(format!(
                    "The learner answered: \"{}\"",
                    js_text_value(v)
                )),
            }
        }
    }
    if js_truthy(answer.get("dontKnow")) {
        lines.push("The learner answered \"I don't know\".".into());
    }
    if is_quiz
        && !js_truthy(answer.get("dontKnow"))
        && matches!(answer.get("correct"), Some(Value::Bool(_)))
    {
        lines.push(format!(
            "Verdict: {}.",
            if answer.get("correct") == Some(&Value::Bool(true)) {
                "correct"
            } else {
                "incorrect"
            }
        ));
    }
    if let Some(confidence) = answer.get("confidence").and_then(Value::as_f64) {
        lines.push(format!(
            "The learner's stated confidence: {}%.",
            js_number_string(confidence)
        ));
    }
    // `answer.thinking ?? answer.note` (nullish coalescing).
    let thinking = answer
        .get("thinking")
        .filter(|v| !v.is_null())
        .or_else(|| answer.get("note"));
    if let Some(thinking) = thinking
        .and_then(Value::as_str)
        .filter(|t| !trim_js(t).is_empty())
    {
        lines.push(format!("*The learner's notes:* {}", trim_js(thinking)));
    }
    if let Some(v) = answer.get("explanation").filter(|v| js_truthy(Some(v))) {
        lines.push(format!(
            "**Explanation shown to the learner:** {}",
            js_text_value(v)
        ));
    }
    if let Some(v) = answer.get("committed").filter(|v| js_truthy(Some(v))) {
        lines.push(format!(
            "**The teacher's committed answer, shown to the learner:** {}",
            js_text_value(v)
        ));
    }
    Some(lines.join("\n\n"))
}

/// An OPEN question: the learner-visible half only — never the key.
/// TS: `openQuestionMarkdown` (`side-chat.ts:402-423`).
fn open_question_markdown(
    tool: &str,
    input: Option<&Value>,
    tool_call_id: &str,
) -> Option<String> {
    let input = input?;
    if !input.is_object() {
        return None;
    }
    let question = input
        .get("question")
        .and_then(Value::as_str)
        .map(trim_js)
        .filter(|q| !q.is_empty())?;
    let mut lines: Vec<String> = vec![
        "### OPEN question — the learner has not answered it yet (its answer key is hidden from you)"
            .into(),
        format!("**Q:** {question}"),
    ];
    if let Some(details) = input
        .get("details")
        .and_then(Value::as_str)
        .map(trim_js)
        .filter(|d| !d.is_empty())
    {
        lines.push(details.to_string());
    }
    if tool != "explain" && tool != "recall" {
        // Saved calls can contain encoded fields (e.g. multiSelect:
        // "true"). Interpret the options and selection mode exactly
        // as the dock does.
        if let Some(parsed) = parse_question_input_full(tool, Some(input)) {
            let display = question_display_options(
                &parsed.options,
                tool_question_kind(tool),
                parsed.multi_select,
                tool_call_id,
            );
            if !display.options.is_empty() {
                let rendered: Vec<String> = display
                    .options
                    .iter()
                    .enumerate()
                    .map(|(index, option)| {
                        match displayed_option_letter(display.option_order.as_deref(), index + 1) {
                            Some(letter) => format!("- {letter}. {}", option.label),
                            None => format!("{}. {}", index + 1, option.label),
                        }
                    })
                    .collect();
                lines.push(rendered.join("\n"));
            }
        }
    }
    Some(lines.join("\n\n"))
}

/// The plugin renderer's answer and grading are opaque, even after
/// submission. The helper gets only the host's common prompt and
/// plain-text Thinking. TS: `sidePluginQuestionMarkdown`
/// (`side-chat.ts:427-440`).
fn side_plugin_question_markdown(
    question: &SidePluginQuestion,
    messages: &[Value],
) -> Option<String> {
    let snapshot = match &question.annotation {
        PluginQuestionAnnotationRead::Posed { snapshot } => snapshot,
        _ => return None,
    };
    let snapshot_question = snapshot
        .input
        .get("question")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let Some(result_index) = question.result_index else {
        let input = serde_json::json!({ "question": snapshot_question });
        return open_question_markdown("recall", Some(&input), &question.occurrence.tool_call_id);
    };
    let result = &messages[result_index];
    let details = result.get("details").cloned().unwrap_or(Value::Null);
    let mut lines: Vec<String> = vec![
        "### Question (answered)".into(),
        format!("**Q:** {snapshot_question}"),
    ];
    if read_plugin_question_cancellation(&details, Some(snapshot)).is_some() {
        lines.push("The learner skipped this question.".into());
    } else if let Some(answer) = read_plugin_question_answer(&details, Some(snapshot)) {
        if let Some(rt) = answer
            .reading_thinking
            .as_deref()
            .filter(|s| !trim_js(s).is_empty())
        {
            lines.push(format!(
                "*The learner's notes while reading, before this question:* {}",
                trim_js(rt)
            ));
        }
        if let Some(t) = answer
            .thinking
            .as_deref()
            .filter(|s| !trim_js(s).is_empty())
        {
            lines.push(format!("*The learner's notes:* {}", trim_js(t)));
        }
    }
    Some(lines.join("\n\n"))
}

/// The practice pose: statement only. Open ⇔ it is the active problem.
/// TS: `problemMarkdown` (`side-chat.ts:443-449`).
fn problem_markdown(args: Option<&Value>, open: bool) -> Option<String> {
    let statement = args
        .and_then(|a| a.get("statement"))
        .and_then(Value::as_str)
        .map(trim_js)
        .filter(|s| !s.is_empty())?;
    if open {
        Some(format!(
            "### OPEN problem — the learner is working on it now (its solution is hidden from you)\n\n{statement}"
        ))
    } else {
        Some(format!("### Problem\n\n{statement}"))
    }
}

/// The lesson as one markdown document for the side model. Honors the
/// active compaction cut (retained tail, never its private summary).
/// An open assessment is preserved even before the cut. TS:
/// `sideChatLessonDocument` (`side-chat.ts:458-570`).
pub fn side_chat_lesson_document(messages: &[Value]) -> String {
    let mut blocks: Vec<String> = Vec::new();
    let mut start = 0usize;
    if let Some(marker) = active_compaction_of(messages) {
        let kept = kept_index_for(messages, marker);
        if kept >= 0 {
            start = kept as usize;
            // A model-private summary may contain the open assessment's key.
            blocks.push(
                "### Earlier session history\n\nEarlier history is omitted after compaction; its private summary is not supplied to the helper."
                    .into(),
            );
        }
    }
    let mut calls: HashMap<String, MarkdownCall> = HashMap::new();
    let mut answered_inputs: HashMap<usize, Value> = HashMap::new();
    for (index, m) in messages.iter().enumerate() {
        if role(m) == "assistant" {
            for block in content_blocks(m) {
                if block.get("type").and_then(Value::as_str) == Some("toolCall") {
                    if let Some(id) = block.get("id").and_then(Value::as_str) {
                        calls.insert(
                            id.to_string(),
                            MarkdownCall {
                                name: block
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string(),
                                args: block.get("arguments").cloned(),
                            },
                        );
                    }
                }
            }
        } else if role(m) == "toolResult"
            && !js_truthy(m.get("isError"))
            && m.get("toolName")
                .and_then(Value::as_str)
                .is_some_and(|t| QUESTION_TOOLS.contains(&t))
        {
            // Pair the answer with the preceding call, not the last
            // reuse of its ID in the whole session.
            let call_id = m.get("toolCallId").and_then(Value::as_str).unwrap_or_default();
            let tool_name = m.get("toolName").and_then(Value::as_str).unwrap_or_default();
            if let Some(call) = calls.get(call_id) {
                if call.name == tool_name {
                    if let Some(args) = &call.args {
                        answered_inputs.insert(index, args.clone());
                    }
                }
            }
        }
    }
    let plugin_questions = side_plugin_questions(messages);
    let mut plugin_results: HashMap<usize, usize> = HashMap::new();
    for (qi, q) in plugin_questions.iter().enumerate() {
        if let Some(ri) = q.result_index {
            plugin_results.insert(ri, qi);
        }
    }
    let mut plugin_problems: HashMap<usize, crate::plugin_questions::PluginProblemSnapshot> =
        HashMap::new();
    for (message_index, message) in messages.iter().enumerate() {
        if role(message) != "assistant" {
            continue;
        }
        for (content_index, block) in content_blocks(message).iter().enumerate() {
            if block.get("type").and_then(Value::as_str) != Some("toolCall") {
                continue;
            }
            let occurrence = PluginQuestionOccurrence {
                message_id: crate::messages::id(message).unwrap_or_default().to_string(),
                content_index,
                tool_call_id: block.get("id").and_then(Value::as_str).unwrap_or_default().to_string(),
                tool_name: block.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
            };
            let Some(snapshot) = plugin_problem_for_call(messages, &occurrence) else {
                continue;
            };
            let block_id = block.get("id").and_then(Value::as_str).unwrap_or_default();
            let block_name = block.get("name").and_then(Value::as_str).unwrap_or_default();
            let tail = &messages[message_index + 1..];
            let region_len = tail
                .iter()
                .position(|r| role(r) == "assistant")
                .unwrap_or(tail.len());
            let found = tail[..region_len].iter().position(|r| {
                role(r) == "toolResult"
                    && !js_truthy(r.get("isError"))
                    && r.get("toolCallId").and_then(Value::as_str) == Some(block_id)
                    && r.get("toolName").and_then(Value::as_str) == Some(block_name)
            });
            if let Some(found) = found {
                plugin_problems.insert(message_index + 1 + found, snapshot);
            }
        }
    }
    let open_questions: HashSet<String> = question_calls_of(messages)
        .into_iter()
        .filter(|c| c.status == QuestionCallStatus::Answerable)
        .map(|c| c.tool_call_id)
        .collect();
    let active_problem = active_problem_of(messages).map(|p| p.tool_call_id);
    let failed_outputs = failed_output_call_ids(messages);
    // An assessment can outlive the retained tail: keep its visible
    // question or statement without recovering the private summary or
    // answer key.
    for question in &plugin_questions {
        if question.result_index.is_none()
            && messages[..start]
                .iter()
                .any(|m| crate::messages::id(m) == Some(question.occurrence.message_id.as_str()))
        {
            if let Some(md) = side_plugin_question_markdown(question, messages) {
                blocks.push(md);
            }
        }
    }
    for (pre_index, m) in messages[..start].iter().enumerate() {
        if role(m) == "assistant" {
            for block in content_blocks(m) {
                if block.get("type").and_then(Value::as_str) == Some("toolCall") {
                    let block_id = block.get("id").and_then(Value::as_str).unwrap_or_default();
                    if open_questions.contains(block_id) {
                        let open = open_question_markdown(
                            block.get("name").and_then(Value::as_str).unwrap_or_default(),
                            block.get("arguments"),
                            block_id,
                        );
                        if let Some(open) = open {
                            blocks.push(open);
                        }
                    }
                }
            }
        }
        if role(m) == "toolResult"
            && m.get("toolCallId").and_then(Value::as_str).is_some_and(|id| Some(id) == active_problem.as_deref())
            && !js_truthy(m.get("isError"))
        {
            let problem = problem_markdown(
                plugin_problems
                    .get(&pre_index)
                    .map(|snapshot| &snapshot.input)
                    .or_else(|| {
                        calls
                            .get(m.get("toolCallId").and_then(Value::as_str).unwrap_or_default())
                            .and_then(|call| call.args.as_ref())
                    }),
                true,
            );
            if let Some(problem) = problem {
                blocks.push(problem);
            }
        }
    }

    let markdown_ctx = MarkdownContext {
        messages,
        calls,
        failed_output_calls: failed_outputs.clone(),
        learner_record: false,
        answered_inputs: HashMap::new(),
    };
    // The lesson's own call map was moved into the context; recover
    // the two lookups it served (answered inputs were resolved during
    // the first pass; problem statements read through the context).
    let calls_ref = &markdown_ctx.calls;
    for (offset, m) in messages[start..].iter().enumerate() {
        let index = start + offset;
        match role(m) {
            "user" => {
                for text in user_facing_text_of(m.get("content"), None) {
                    blocks.push(format!("### Learner\n\n{}", trim_js(&text)));
                }
            }
            "assistant" => {
                for text in user_facing_text_of(m.get("content"), Some(&failed_outputs)) {
                    blocks.push(format!("### Teacher\n\n{}", trim_js(&text)));
                }
                let mid = crate::messages::id(m).unwrap_or_default();
                for question in plugin_questions
                    .iter()
                    .filter(|q| q.occurrence.message_id == mid && q.result_index.is_none())
                {
                    if let Some(md) = side_plugin_question_markdown(question, messages) {
                        blocks.push(md);
                    }
                }
                for block in content_blocks(m) {
                    if block.get("type").and_then(Value::as_str) == Some("toolCall") {
                        let block_id =
                            block.get("id").and_then(Value::as_str).unwrap_or_default();
                        if open_questions.contains(block_id) {
                            let open = open_question_markdown(
                                block.get("name").and_then(Value::as_str).unwrap_or_default(),
                                block.get("arguments"),
                                block_id,
                            );
                            if let Some(open) = open {
                                blocks.push(open);
                            }
                        }
                    }
                }
            }
            "toolResult" => {
                if js_truthy(m.get("isError")) {
                    continue;
                }
                let tool_name = m.get("toolName").and_then(Value::as_str).unwrap_or_default();
                let tool_call_id = m
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if let Some(&qi) = plugin_results.get(&index) {
                    if let Some(md) =
                        side_plugin_question_markdown(&plugin_questions[qi], messages)
                    {
                        blocks.push(md);
                    }
                } else if let Some(snapshot) = plugin_problems.get(&index) {
                    if let Some(md) =
                        problem_markdown(Some(&snapshot.input), Some(tool_call_id) == active_problem.as_deref())
                    {
                        blocks.push(md);
                    }
                } else if QUESTION_TOOLS.contains(&tool_name) {
                    if let Some(md) =
                        answered_question_markdown(m, answered_inputs.get(&index))
                    {
                        blocks.push(md);
                    }
                } else if tool_name == PRACTICE_PROBLEM_TOOL {
                    let md = problem_markdown(
                        calls_ref
                            .get(tool_call_id)
                            .and_then(|call| call.args.as_ref()),
                        Some(tool_call_id) == active_problem.as_deref(),
                    );
                    if let Some(md) = md {
                        blocks.push(md);
                    }
                } else if tool_name == PRACTICE_CONCLUDE_TOOL {
                    // Concluded: the shared engine reveals the committed solution.
                    let mid = crate::messages::id(m).unwrap_or_default();
                    if let Some(md) = message_markdown(m, mid, false, Some(&markdown_ctx)) {
                        blocks.push(md);
                    }
                }
            }
            "custom" => {
                let custom_type = m.get("customType").and_then(Value::as_str).unwrap_or("");
                if custom_type == "plugin-problem-submission" {
                    if let Some(submission) = side_plugin_submission(messages, index) {
                        if !trim_js(&submission.thinking).is_empty() {
                            blocks.push(format!(
                                "### Learner (notes on the problem)\n\n{}",
                                trim_js(&submission.thinking)
                            ));
                        }
                    }
                } else if custom_type == "practice-thinking" {
                    if let Some(text) = m
                        .get("details")
                        .and_then(|d| d.get("text"))
                        .and_then(Value::as_str)
                        .filter(|t| !trim_js(t).is_empty())
                    {
                        blocks.push(format!(
                            "### Learner (notes on the problem)\n\n{}",
                            trim_js(text)
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    citations_to_readable_text(&blocks.join("\n\n"))
}

// ─── the model turns ─────────────────────────────────────────────────────────

/// One text turn for the side model (the agent layer maps these onto
/// native user/assistant messages). TS: `SideModelTurn`
/// (`side-chat.ts:576-579`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SideModelTurn {
    pub role: String,
    pub text: String,
}

fn quote_blocks(quotes: Option<&[String]>) -> String {
    quotes
        .unwrap_or(&[])
        .iter()
        .map(|q| format!("<quote>\n{q}\n</quote>"))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The full turn list for answering the thread's LAST (unanswered)
/// user message. The lesson document and the anchor passage ride the
/// first user turn; earlier answers replay as assistant turns (a
/// failed or stopped answer keeps its partial text plus a note, so
/// roles alternate). TS: `sideChatModelTurns` (`side-chat.ts:591-615`).
pub fn side_chat_model_turns(thread: &SideChatThread, lesson_document: &str) -> Vec<SideModelTurn> {
    let mut turns: Vec<SideModelTurn> = Vec::new();
    for (i, message) in thread.messages.iter().enumerate() {
        if message.role == "user" {
            let mut parts: Vec<String> = Vec::new();
            if i == 0 {
                parts.push(format!(
                    "<lesson>\n{}\n</lesson>",
                    if lesson_document.is_empty() {
                        "(The session has no teaching content yet.)"
                    } else {
                        lesson_document
                    }
                ));
                parts.push(format!(
                    "The learner opened this side question on the following passage of the lesson:\n\n<passage>\n{}\n</passage>",
                    thread.anchor.block_text
                ));
            }
            let quotes = quote_blocks(message.quotes.as_deref());
            if !quotes.is_empty() {
                parts.push(format!("The learner highlighted:\n\n{quotes}"));
            }
            parts.push(format!("Side question: {}", message.text));
            turns.push(SideModelTurn {
                role: "user".into(),
                text: parts.join("\n\n"),
            });
        } else {
            let mut notes: Vec<&str> = Vec::new();
            if message.stopped == Some(true) {
                notes.push("(The learner stopped this answer here.)");
            }
            if message.error.as_deref().is_some_and(|e| !e.is_empty()) {
                notes.push("(This answer failed before it finished.)");
            }
            let text = std::iter::once(trim_js(&message.text).to_string())
                .chain(notes.iter().map(|n| n.to_string()))
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
            turns.push(SideModelTurn {
                role: "assistant".into(),
                text: if text.is_empty() {
                    "(No answer was produced.)".into()
                } else {
                    text
                },
            });
        }
    }
    turns
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::ChatRecord;
    use serde_json::json;

    const NOW: &str = "2026-11-05T00:00:10Z";

    fn anchor() -> SideChatAnchor {
        SideChatAnchor {
            message_id: "msg_1".into(),
            part_id: "msg_1-t0".into(),
            block_index: 2,
            block_text: "A paragraph.".into(),
            extra: Map::new(),
        }
    }

    fn quiz_args() -> Value {
        json!({
            "type": "check",
            "nodeId": "limits",
            "question": "Which limit defines the derivative?",
            "options": [
                {"label": "Difference quotient as h→0", "value": "dq"},
                {"label": "Area under the curve", "value": "area"}
            ],
            "explanation": "SECRET-EXPLANATION the slope is the limit of secants",
            "correctAnswer": "dq"
        })
    }

    fn text_block(t: &str) -> Value {
        json!({"type": "text", "text": t})
    }

    fn call_block(id: &str, name: &str, args: Value) -> Value {
        json!({"type": "toolCall", "id": id, "name": name, "arguments": args})
    }

    fn assistant_msg(id: &str, content: Vec<Value>) -> Value {
        json!({"id": id, "role": "assistant", "stopReason": "toolUse", "content": content, "timestamp": 1})
    }

    fn result_msg(
        id: &str,
        tool_call_id: &str,
        tool_name: &str,
        details: Value,
        is_error: bool,
    ) -> Value {
        json!({
            "id": id, "role": "toolResult", "toolCallId": tool_call_id, "toolName": tool_name,
            "content": [{"type": "text", "text": "ok"}], "details": details,
            "isError": is_error, "timestamp": 2
        })
    }

    fn user_msg(id: &str, text: &str) -> Value {
        json!({"id": id, "role": "user", "content": text, "timestamp": 1})
    }

    fn answered_quiz() -> Value {
        json!({
            "kind": "quiz",
            "tool": "quiz",
            "questionText": "What is 2+2?",
            "options": [{"index": 1, "label": "3"}, {"index": 2, "label": "4"}],
            "dontKnow": false,
            "answers": [{"index": 1, "label": "3", "value": "3"}],
            "correct": false,
            "correctIndices": [2],
            "explanation": "Two pairs make four.",
            "confidence": 70,
            "thinking": "I counted wrong",
            "answeredAt": "2026-11-02T12:00:00.000Z"
        })
    }

    // parity: learnharness/tests/side-chat.test.ts:88-122 — spec 03 §5.1
    #[test]
    fn parse_side_ask_input_accepts_and_refuses() {
        let a = anchor();
        let input = parse_side_ask_input(&json!({
            "anchor": {"messageId": "msg_1", "partId": "msg_1-t0", "blockIndex": 2, "blockText": "A paragraph."},
            "text": "  why?  ", "quotes": ["  q1 ", ""]
        }))
        .unwrap();
        assert_eq!(input.text, "why?");
        assert_eq!(input.quotes, ["q1"]);
        assert_eq!(input.anchor.as_ref().unwrap().block_index, 2);
        let _ = &a;

        let follow = parse_side_ask_input(&json!({"threadId": "side_x", "text": "more"})).unwrap();
        assert_eq!(follow.thread_id.as_deref(), Some("side_x"));
        let retry = parse_side_ask_input(&json!({"threadId": "side_x", "retry": true})).unwrap();
        assert!(retry.retry);
        assert_eq!(retry.text, "");

        let good_anchor = json!({"messageId": "msg_1", "partId": "msg_1-t0", "blockIndex": 2, "blockText": "A paragraph."});
        let bad_part = {
            let mut v = good_anchor.clone();
            v["partId"] = json!("other-t0");
            v
        };
        let bad_index = {
            let mut v = good_anchor.clone();
            v["blockIndex"] = json!(-1);
            v
        };
        for bad in [
            json!(null),
            json!({"text": "", "anchor": good_anchor}),
            json!({"text": "q"}),
            json!({"text": "q", "anchor": bad_part}),
            json!({"text": "q", "anchor": bad_index}),
            json!({"text": "q", "anchor": good_anchor, "quotes": "nope"}),
            json!({"text": "q", "anchor": good_anchor, "quotes": ["1", "2", "3", "4", "5", "6"]}),
            json!({"retry": true}),
            json!({"text": "x".repeat(8_001), "anchor": good_anchor}),
            json!({"text": "q", "anchor": good_anchor, "requestId": "bad id!"}),
            json!({"text": "q", "anchor": good_anchor, "working": "x".repeat(8_001)}),
            json!({"text": "q", "anchor": good_anchor, "threadId": "bad id!"}),
            json!({"text": "q", "threadId": "side_x", "anchor": good_anchor, "quotes": ["a"], "quoteCitations": []}),
        ] {
            assert!(parse_side_ask_input(&bad).is_err(), "{bad}");
        }
        assert_eq!(
            parse_side_ask_input(&json!(null)),
            Err("body must be an object".into())
        );
        assert_eq!(
            parse_side_ask_input(&json!({"text": "q"})),
            Err("either threadId or anchor is required".into())
        );
        assert!(parse_side_open_input(&json!({})).is_err());
        assert_eq!(parse_side_open_input(&json!({"open": false})), Ok(false));
    }

    // parity: learnharness/src/core/side-chat.ts:279-286 — citation must
    // collect exactly once and match its passage.
    #[test]
    fn parse_side_ask_input_validates_quote_citations() {
        use crate::citations::{serialize_citation, TutorCitation};
        let link = serialize_citation(&TutorCitation {
            text: "Selected prose".into(),
            start: 0,
            end: 14,
            prefix: String::new(),
            suffix: String::new(),
            chat_id: "chat_1".into(),
            message_id: "msg_1".into(),
            comment: None,
        });
        let good_anchor = json!({"messageId": "msg_1", "partId": "msg_1-t0", "blockIndex": 0, "blockText": "x"});
        let input = parse_side_ask_input(&json!({
            "anchor": good_anchor, "text": "Clarify", "quotes": ["Selected prose"],
            "quoteCitations": [link]
        }))
        .unwrap();
        assert_eq!(input.quote_citations, Some(vec![link.clone()]));

        assert_eq!(
            parse_side_ask_input(&json!({
                "anchor": good_anchor, "text": "Clarify", "quotes": ["Different prose"],
                "quoteCitations": [link]
            })),
            Err("quote citation is invalid or does not match its passage".into())
        );
        // A blank raw quote makes the counts disagree before matching.
        assert_eq!(
            parse_side_ask_input(&json!({
                "anchor": good_anchor, "text": "Clarify", "quotes": ["Selected prose", ""],
                "quoteCitations": [link]
            })),
            Err("quoteCitations must match the quotes".into())
        );
    }

    #[test]
    fn clip_utf16_counts_units_and_stops_on_char_boundaries() {
        // parity: learnharness/src/core/side-chat.ts:236-238 (JS slice
        // semantics; the astral-boundary degradation is the documented
        // deviation — a lone surrogate cannot exist in a Rust String).
        assert_eq!(clip_utf16("abc", 3), "abc");
        assert_eq!(clip_utf16("abcdef", 3), "abc\u{2026}");
        // 😀 is 2 UTF-16 units: max 2 would split the pair in JS.
        assert_eq!(clip_utf16("a\u{1f600}bcdef", 2), "a\u{2026}");
        assert_eq!(clip_utf16("a\u{1f600}bcdef", 3), "a\u{1f600}\u{2026}");
        // Length checks are UTF-16 too: 4001 emoji = 8002 units > 8000.
        let good_anchor = json!({"messageId": "msg_1", "partId": "msg_1-t0", "blockIndex": 0, "blockText": "x"});
        assert!(parse_side_ask_input(&json!({
            "text": "\u{1f600}".repeat(4_001), "anchor": good_anchor
        }))
        .is_err());
    }

    // parity: learnharness/tests/side-chat.test.ts:127-145 — spec 03 §5.1
    #[test]
    fn lesson_renders_prose_learner_and_answered_checks_in_full() {
        let mut args = quiz_args();
        args["question"] = json!("What is 2+2?");
        args["correctAnswer"] = json!("4");
        args["options"] = json!([{"label": "4", "value": "4"}, {"label": "3", "value": "3"}]);
        let doc = side_chat_lesson_document(&[
            user_msg("u1", "I want to learn arithmetic"),
            assistant_msg(
                "a1",
                vec![text_block("Addition combines counts."), call_block("q1", "quiz", args)],
            ),
            result_msg("r1", "q1", "quiz", answered_quiz(), false),
        ]);
        assert!(doc.contains("### Learner\n\nI want to learn arithmetic"), "{doc}");
        assert!(doc.contains("### Teacher\n\nAddition combines counts."), "{doc}");
        assert!(doc.contains("Check question (answered)"), "{doc}");
        assert!(doc.contains("- A. 3 *(chosen by the learner)*"), "{doc}");
        assert!(doc.contains("- B. 4 *(correct)*"), "{doc}");
        assert!(doc.contains("Verdict: incorrect"), "{doc}");
        assert!(doc.contains("Two pairs make four"), "{doc}");
        assert!(doc.contains("confidence: 70%"), "{doc}");
        assert!(doc.contains("*The learner's notes:* I counted wrong"), "{doc}");
    }

    // parity: learnharness/tests/side-chat.test.ts:160-171 — spoiler rule
    #[test]
    fn lesson_shows_open_check_without_its_key() {
        let explain = json!({
            "type": "check", "nodeId": "n", "question": "Explain the slope.",
            "correctAnswer": "SECRET-COMMITTED"
        });
        let doc = side_chat_lesson_document(&[assistant_msg(
            "a1",
            vec![
                text_block("Derivatives measure change."),
                call_block("q2", "quiz", quiz_args()),
                call_block("q3", "explain", explain),
            ],
        )]);
        assert!(doc.contains("OPEN question"), "{doc}");
        assert!(doc.contains("Which limit defines the derivative?"), "{doc}");
        assert!(
            doc.contains("- A. Difference quotient as h\u{2192}0")
                || doc.contains("- B. Difference quotient as h\u{2192}0"),
            "{doc}"
        );
        assert!(doc.contains("Explain the slope."), "{doc}");
        assert!(!doc.contains("SECRET-EXPLANATION"), "{doc}");
        assert!(!doc.contains("SECRET-COMMITTED"), "{doc}");
        assert!(!doc.contains("correctAnswer"), "{doc}");
        assert!(!doc.contains("\"dq\""), "{doc}");
    }

    fn answered_details_for(
        kind: &str,
        tool: &str,
        question: &str,
        parsed: &crate::question::ParsedQuestion,
        call_id: &str,
        chosen_display_index: usize,
        correct_value: Option<&str>,
    ) -> Value {
        // Mirrors TS buildAnswer's saved shape for the lesson folds.
        let display =
            crate::question::question_display_options(&parsed.options, kind, parsed.multi_select, call_id);
        let options: Vec<Value> = display
            .options
            .iter()
            .enumerate()
            .map(|(i, o)| json!({"index": i + 1, "label": o.label}))
            .collect();
        let mut details = Map::new();
        details.insert("kind".into(), json!(kind));
        details.insert("tool".into(), json!(tool));
        details.insert("questionText".into(), json!(question));
        details.insert("options".into(), Value::Array(options));
        if let Some(order) = &display.option_order {
            details.insert(
                "optionOrder".into(),
                Value::Object(
                    order
                        .iter()
                        .map(|(l, p)| (l.to_string(), json!(p)))
                        .collect(),
                ),
            );
        }
        details.insert("dontKnow".into(), json!(false));
        let chosen = &display.options[chosen_display_index - 1];
        details.insert(
            "answers".into(),
            json!([{"label": chosen.label, "value": chosen.value, "index": chosen_display_index}]),
        );
        if kind == "quiz" {
            let correct_indices: Vec<usize> = display
                .options
                .iter()
                .enumerate()
                .filter(|(_, o)| Some(o.value.as_str()) == correct_value)
                .map(|(i, _)| i + 1)
                .collect();
            details.insert("correctIndices".into(), json!(correct_indices));
            details.insert("explanation".into(), json!("SECRET-EXPLANATION the slope is the limit of secants"));
            details.insert(
                "correct".into(),
                json!(correct_value.is_some_and(|v| chosen.value == v)),
            );
        }
        details.insert("answeredAt".into(), json!("2026-11-02T12:00:00.000Z"));
        Value::Object(details)
    }

    // parity: learnharness/tests/side-chat.test.ts:173-192 — same letters
    // before and after answering, no spoiler while open.
    #[test]
    fn lesson_letters_agree_across_open_and_answered_probe() {
        let id = "lettered-probe";
        let posed = assistant_msg("a1", vec![call_block(id, "probe", quiz_args())]);
        let parsed = crate::question::parse_question_input_full("probe", Some(&quiz_args())).unwrap();
        let display = crate::question::question_display_options(&parsed.options, "quiz", false, id);
        let open = side_chat_lesson_document(std::slice::from_ref(&posed));
        assert!(!open.contains("SECRET-EXPLANATION"), "{open}");
        assert!(!open.contains("chosen by the learner"), "{open}");
        assert!(!open.contains("*(correct)*"), "{open}");
        let answer = answered_details_for("quiz", "probe", "Which limit defines the derivative?", &parsed, id, 2, Some("dq"));
        let answered = side_chat_lesson_document(&[
            posed,
            result_msg("r1", id, "probe", answer, false),
        ]);
        for (i, o) in display.options.iter().enumerate() {
            let line = format!("- {}. {}", (b'A' + i as u8) as char, o.label);
            assert!(open.contains(&line), "open missing {line}:\n{open}");
            assert!(answered.contains(&line), "answered missing {line}:\n{answered}");
        }
        assert!(answered.contains("- B."), "{answered}");
        assert!(answered.contains("chosen by the learner"), "{answered}");
    }

    // parity: learnharness/tests/side-chat.test.ts:194-216 — encoded
    // multiSelect ("true" string) stays unlettered before and after.
    #[test]
    fn lesson_encoded_multiselect_stays_unlettered() {
        for tool in ["quiz", "probe", "ask_user_question"] {
            let id = format!("encoded-multi-{tool}");
            let mut raw = quiz_args();
            raw["multiSelect"] = json!("true");
            let posed = assistant_msg("a1", vec![call_block(&id, tool, raw.clone())]);
            let parsed = crate::question::parse_question_input_full(tool, Some(&raw))
                .unwrap_or_else(|| panic!("{tool} should parse"));
            assert!(parsed.multi_select, "{tool}");
            let kind = if tool == "ask_user_question" { "ask" } else { "quiz" };
            let display = crate::question::question_display_options(
                &parsed.options,
                kind,
                parsed.multi_select,
                &id,
            );
            let open = side_chat_lesson_document(std::slice::from_ref(&posed));
            assert!(!open.lines().any(|l| l.starts_with("- ") && l.chars().nth(2) == Some('.')), "{tool} open lettered:\n{open}");
            assert!(!open.contains("SECRET-EXPLANATION"), "{tool}:\n{open}");
            for (i, option) in display.options.iter().enumerate() {
                assert!(open.contains(&format!("{}. {}", i + 1, option.label)), "{tool} missing numbered option:\n{open}");
            }
            let answer = answered_details_for(kind, tool, "Which limit defines the derivative?", &parsed, &id, 1, None);
            let answered = side_chat_lesson_document(&[
                posed,
                result_msg("r1", &id, tool, answer, false),
            ]);
            assert!(!answered.lines().any(|l| l.starts_with("- ") && l.chars().nth(2) == Some('.')), "{tool} answered lettered:\n{answered}");
            assert!(
                answered.contains(&format!("- {} *(chosen by the learner)*", display.options[0].label)),
                "{tool}:\n{answered}"
            );
        }
    }

    // parity: learnharness/tests/side-chat.test.ts:218-246 — reused call
    // ids take the preceding occurrence; no inference from a later call.
    #[test]
    fn lesson_reused_call_ids_use_the_preceding_occurrence() {
        for older_multi in [true, false] {
            let id = "call_0";
            let posed = |when: &str, multi: bool| {
                let options: Vec<Value> = ["one", "two", "three"]
                    .iter()
                    .map(|o| json!({"label": format!("{when} {o}")}))
                    .collect();
                let mut args = json!({
                    "question": format!("{when} question"),
                    "options": options
                });
                if multi {
                    args["multiSelect"] = json!("true");
                }
                assistant_msg(
                    &format!("pose-{when}"),
                    vec![call_block(id, "ask_user_question", args)],
                )
            };
            let answered = |when: &str, rid: &str| {
                let options: Vec<Value> = ["one", "two", "three"]
                    .iter()
                    .enumerate()
                    .map(|(i, o)| json!({"index": i + 1, "label": format!("{when} {o}")}))
                    .collect();
                result_msg(
                    rid,
                    id,
                    "ask_user_question",
                    json!({
                        "kind": "ask", "questionText": format!("{when} question"),
                        "dontKnow": false, "answers": [],
                        "options": options
                    }),
                    false,
                )
            };
            let older = answered("Older", "older-answer");
            let history = vec![
                posed("Older", older_multi),
                older.clone(),
                posed("Later", !older_multi),
                answered("Later", "later-answer"),
            ];
            let marker = json!({
                "id": "cut", "role": "custom", "customType": "compaction",
                "content": "PRIVATE SUMMARY", "display": false,
                "details": {"firstKeptMessageId": "older-answer", "tokensBefore": 1, "at": "2026-01-01"},
                "timestamp": 3
            });
            for record in [history.clone(), {
                let mut v = history.clone();
                v.push(marker);
                v
            }] {
                let doc = side_chat_lesson_document(&record);
                let older_line = if older_multi { "- Older one" } else { "- A. Older one" };
                let later_line = if older_multi { "- A. Later one" } else { "- Later one" };
                assert!(doc.contains(older_line), "older_multi={older_multi}:\n{doc}");
                assert!(doc.contains(later_line), "older_multi={older_multi}:\n{doc}");
            }
        }
        // No inference from a call that only appears after the answer.
        let doc = side_chat_lesson_document(&[
            result_msg("r1", "call_0", "quiz", answered_quiz(), false),
            assistant_msg("a1", vec![call_block("call_0", "quiz", quiz_args())]),
        ]);
        assert!(doc.contains("- 3 *(chosen by the learner)*"), "{doc}");
        assert!(!doc.contains("- A. 3"), "{doc}");
    }

    // parity: learnharness/tests/side-chat.test.ts:248-278 — active
    // problem hidden, concluded revealed, compaction cut without summary.
    #[test]
    fn lesson_problem_spoiler_conclude_reveal_and_compaction_cut() {
        let thinking = json!({
            "id": "th1", "role": "custom", "customType": "practice-thinking",
            "content": "maybe power rule?", "display": true,
            "details": {"text": "maybe power rule?", "problemCallId": "p1"}, "timestamp": 3
        });
        let active = side_chat_lesson_document(&[
            assistant_msg(
                "a1",
                vec![
                    text_block("Try this."),
                    call_block("p1", "problem", json!({"statement": "Integrate x dx.", "modelSolution": "SECRET-SOLUTION x^2/2"})),
                ],
            ),
            result_msg("r1", "p1", "problem", Value::Null, false),
            thinking,
        ]);
        assert!(active.contains("OPEN problem"), "{active}");
        assert!(active.contains("Integrate x dx."), "{active}");
        assert!(active.contains("### Learner (notes on the problem)\n\nmaybe power rule?"), "{active}");
        assert!(!active.contains("SECRET-SOLUTION"), "{active}");

        let concluded = side_chat_lesson_document(&[
            assistant_msg(
                "a1",
                vec![call_block("p2", "problem", json!({"statement": "Integrate x dx.", "modelSolution": "REVEALED x^2/2"}))],
            ),
            result_msg("r1", "p2", "problem", Value::Null, false),
            assistant_msg(
                "a2",
                vec![call_block("c2", "conclude", json!({"outcome": "solved", "verdict": "Clean."}))],
            ),
            result_msg("r2", "c2", "conclude", Value::Null, false),
        ]);
        assert!(!concluded.contains("OPEN problem"), "{concluded}");
        assert!(concluded.contains("REVEALED x^2/2"), "{concluded}");

        let marker = json!({
            "id": "cut", "role": "custom", "customType": "compaction",
            "content": "SUMMARY-TEXT", "display": false,
            "details": {"firstKeptMessageId": "kept", "tokensBefore": 1, "at": "2026-01-01T00:00:00.000Z"},
            "timestamp": 3
        });
        let doc = side_chat_lesson_document(&[
            user_msg("old", "OLD-CONTENT"),
            user_msg("kept", "KEPT-CONTENT"),
            marker,
        ]);
        assert!(doc.contains("private summary is not supplied"), "{doc}");
        assert!(!doc.contains("SUMMARY-TEXT"), "{doc}");
        assert!(doc.contains("KEPT-CONTENT"), "{doc}");
        assert!(!doc.contains("OLD-CONTENT"), "{doc}");
    }

    // parity: learnharness/tests/side-chat.test.ts:280-290 — anchors
    // against projectView numbering (empty text counts, delivered
    // send_to_user counts, failed outputs do not).
    #[test]
    fn anchor_points_at_prose_follows_view_numbering() {
        let msg = json!({
            "id": "msg_a", "role": "assistant", "stopReason": "toolUse", "timestamp": 1,
            "content": [
                {"type": "text", "text": ""},
                {"type": "text", "text": "Second part."},
                {"type": "toolCall", "id": "s1", "name": "send_to_user", "arguments": {"message": "Delivered prose."}}
            ]
        });
        let messages = vec![msg.clone(), result_msg("r1", "s1", "send_to_user", Value::Null, false)];
        let at = |n: usize| SideChatAnchor {
            message_id: "msg_a".into(),
            part_id: format!("msg_a-t{n}"),
            block_index: 0,
            block_text: "x".into(),
            extra: Map::new(),
        };
        assert!(anchor_points_at_prose(&messages, &at(0)), "empty text blocks still count");
        assert!(anchor_points_at_prose(&messages, &at(2)), "delivered send_to_user prose is a text part");
        assert!(!anchor_points_at_prose(&messages, &at(3)));
        let missing = SideChatAnchor {
            message_id: "msg_nope".into(),
            part_id: "msg_nope-t0".into(),
            block_index: 0,
            block_text: "x".into(),
            extra: Map::new(),
        };
        assert!(!anchor_points_at_prose(&messages, &missing));
        let streaming = json!({
            "id": "live", "role": "assistant", "stopReason": "pending", "timestamp": 1,
            "content": [{"type": "text", "text": "live"}]
        });
        let live_anchor = SideChatAnchor {
            message_id: "live".into(),
            part_id: "live-t0".into(),
            block_index: 0,
            block_text: "x".into(),
            extra: Map::new(),
        };
        assert!(!anchor_points_at_prose(std::slice::from_ref(&streaming), &live_anchor));
    }

    // parity: learnharness/tests/side-chat.test.ts:292-311 — model turns.
    #[test]
    fn model_turns_wrap_lesson_and_replay_answers() {
        let thread = SideChatThread {
            id: "side_t".into(),
            anchor: SideChatAnchor {
                message_id: "m".into(),
                part_id: "m-t0".into(),
                block_index: 0,
                block_text: "THE-PASSAGE".into(),
                extra: Map::new(),
            },
            open: true,
            created_at: String::new(),
            messages: vec![
                SideChatMessage {
                    id: "1".into(),
                    role: "user".into(),
                    text: "first?".into(),
                    quotes: Some(vec!["HIGHLIGHT".into()]),
                    quote_citations: None,
                    at: String::new(),
                    model: None,
                    request_id: None,
                    stopped: None,
                    pending: None,
                    error: None,
                    extra: Map::new(),
                },
                SideChatMessage {
                    id: "2".into(),
                    role: "assistant".into(),
                    text: "partial".into(),
                    quotes: None,
                    quote_citations: None,
                    at: String::new(),
                    model: None,
                    request_id: None,
                    stopped: Some(true),
                    pending: None,
                    error: None,
                    extra: Map::new(),
                },
                SideChatMessage {
                    id: "3".into(),
                    role: "user".into(),
                    text: "second?".into(),
                    quotes: None,
                    quote_citations: None,
                    at: String::new(),
                    model: None,
                    request_id: None,
                    stopped: None,
                    pending: None,
                    error: None,
                    extra: Map::new(),
                },
            ],
            context_snapshot: None,
            extra: Map::new(),
        };
        let turns = side_chat_model_turns(&thread, "LESSON-DOC");
        let roles: Vec<&str> = turns.iter().map(|t| t.role.as_str()).collect();
        assert_eq!(roles, ["user", "assistant", "user"]);
        assert!(turns[0].text.contains("<lesson>\nLESSON-DOC\n</lesson>"), "{}", turns[0].text);
        assert!(turns[0].text.contains("<passage>\nTHE-PASSAGE\n</passage>"), "{}", turns[0].text);
        assert!(turns[0].text.contains("<quote>\nHIGHLIGHT\n</quote>"), "{}", turns[0].text);
        assert!(turns[1].text.contains("stopped this answer"), "{}", turns[1].text);
        assert!(!turns[2].text.contains("<lesson>"), "{}", turns[2].text);
    }

    // ─── ledger ──────────────────────────────────────────────────────────

    fn side_msg(id: &str, role: &str, text: &str, at: &str) -> SideChatMessage {
        SideChatMessage {
            id: id.into(),
            role: role.into(),
            text: text.into(),
            quotes: None,
            quote_citations: None,
            at: at.into(),
            model: None,
            request_id: None,
            stopped: None,
            pending: None,
            error: None,
            extra: Map::new(),
        }
    }

    fn live_thread() -> SideChatThread {
        let mut question = side_msg("question", "user", "Why can we take the limit?", "2026-11-05T00:00:01Z");
        question.quotes = Some(vec!["The function is continuous.".into()]);
        SideChatThread {
            id: "side_segment".into(),
            anchor: SideChatAnchor {
                message_id: "lesson".into(),
                part_id: "lesson-t0".into(),
                block_index: 0,
                block_text: "Continuity.".into(),
                extra: Map::new(),
            },
            open: true,
            created_at: "2026-11-05T00:00:00Z".into(),
            messages: vec![
                question,
                side_msg(
                    "reply",
                    "assistant",
                    "Continuity lets us pass the limit through the function.",
                    "2026-11-05T00:00:02Z",
                ),
            ],
            context_snapshot: None,
            extra: Map::new(),
        }
    }

    fn partial_thread() -> SideChatThread {
        let mut t = live_thread();
        t.messages[1].text = "Continuity lets".into();
        t.messages[1].pending = Some(true);
        t
    }

    fn entries(after: &[Value], threads: &[SideChatThread]) -> Vec<Value> {
        side_conversation_entries(&[], threads, after, NOW)
    }

    fn contents(updates: &[Value]) -> Vec<String> {
        updates
            .iter()
            .map(|u| u["content"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    // parity: learnharness/tests/side-conversation-context.test.ts:25-37
    // (the projection-to-LLM half is lh-agent's to_llm_messages seam,
    // which already renders side-question markers as user reference).
    #[test]
    fn ledger_records_each_exchange_once_with_exact_shape() {
        let messages = vec![
            user_msg("start", "Explain continuity"),
            assistant_msg("lesson", vec![text_block("The function is continuous.")]),
        ];
        let updates = entries(&messages, &[live_thread()]);
        assert_eq!(updates.len(), 2);
        let texts = contents(&updates);
        assert_eq!(
            texts[0],
            "Recorded learner\u{2013}helper conversation update\nConversation: side_segment\n\nQuoted tutor passage:\nThe function is continuous.\n\nLearner:\nWhy can we take the limit?\n\nEnd of recorded learner\u{2013}helper conversation update."
        );
        assert!(texts[1].contains("Helper:\nContinuity lets us pass the limit through the function."), "{}", texts[1]);
        assert_eq!(updates[0]["id"], "exchange_side_segment_update_1");
        assert_eq!(updates[1]["id"], "exchange_side_segment_update_2");
        assert_eq!(updates[0]["role"], "custom");
        assert_eq!(updates[0]["customType"], "side-question");
        assert_eq!(updates[0]["display"], false);
        let expected_ts = chrono::DateTime::parse_from_rfc3339("2026-11-05T00:00:01Z")
            .unwrap()
            .timestamp_millis();
        assert_eq!(updates[0]["timestamp"], expected_ts);
        // details{threadId, updates:[{...message, text, append}]} —
        // append LAST, text replaced by the suffix (here the full text).
        let upd0 = updates[0]["details"]["updates"][0].as_object().unwrap();
        let keys0: Vec<&str> = upd0.keys().map(String::as_str).collect();
        assert_eq!(keys0, ["id", "role", "text", "quotes", "at", "append"]);
        assert_eq!(upd0["append"], false);
        let upd1 = updates[1]["details"]["updates"][0].as_object().unwrap();
        let keys1: Vec<&str> = upd1.keys().map(String::as_str).collect();
        assert_eq!(keys1, ["id", "role", "text", "at", "append"]);
        // Idempotent: the delivered set now covers the thread.
        let mut after = messages.clone();
        after.extend(updates);
        assert!(entries(&after, &[live_thread()]).is_empty());
    }

    // parity: learnharness/tests/side-conversation-context.test.ts:38-59
    #[test]
    fn ledger_appends_suffixes_without_repeating_prefixes() {
        let first = entries(&[], &[partial_thread()]);
        assert_eq!(first.len(), 2);
        let mut continued = live_thread();
        continued.messages.push(side_msg(
            "followup",
            "user",
            "A later question in the old thread",
            "2026-11-05T00:00:03Z",
        ));
        let next = entries(&first, &[continued.clone()]);
        assert_eq!(next.len(), 2);
        let texts = contents(&next);
        assert!(texts[0].contains("Helper (continued reply):\n us pass the limit"), "{}", texts[0]);
        assert!(texts[0].contains("now complete"), "{}", texts[0]);
        assert!(!serde_json::to_string(&next).unwrap().contains("Continuity lets"), "ledger stores suffixes only");
        assert!(texts[1].contains("later question in the old thread"), "{}", texts[1]);
        let mut all = first.clone();
        all.extend(next.clone());
        assert!(entries(&all, &[continued]).is_empty());

        // Several partial deliveries reconstruct without repetition.
        let mut early = partial_thread();
        early.messages[1].text = "Continuity".into();
        early.messages[1].pending = Some(true);
        let first = entries(&[], &[early]);
        let middle = entries(&first, &[partial_thread()]);
        assert_eq!(middle.len(), 1);
        assert!(contents(&middle)[0].contains("continued reply"), "{}", contents(&middle)[0]);
        assert!(!contents(&middle)[0].contains("Continuity"), "{}", contents(&middle)[0]);
        let mut acc = first.clone();
        acc.extend(middle.clone());
        let last = entries(&acc, &[live_thread()]);
        assert_eq!(last.len(), 1);
        assert!(!serde_json::to_string(&last).unwrap().contains("Continuity lets"));
        acc.extend(last);
        assert!(entries(&acc, &[live_thread()]).is_empty());
    }

    // parity: learnharness/tests/side-conversation-context.test.ts:60-68
    #[test]
    fn ledger_orders_by_message_time_across_threads() {
        let mut later = live_thread();
        later.messages.push(side_msg("late", "user", "OLD THREAD, NEW QUESTION", "2026-11-05T00:00:05Z"));
        let mut other = live_thread();
        other.id = "side_other".into();
        other.messages = vec![side_msg("other", "user", "NEW THREAD QUESTION", "2026-11-05T00:00:04Z")];
        let initial = entries(&[], &[live_thread()]);
        let next = entries(&initial, &[later.clone(), other.clone()]);
        assert_eq!(next.len(), 2);
        let texts = contents(&next);
        assert!(texts[0].contains("NEW THREAD QUESTION"), "{}", texts[0]);
        assert!(texts[1].contains("OLD THREAD, NEW QUESTION"), "{}", texts[1]);
        let mut all = initial;
        all.extend(next);
        assert!(entries(&all, &[later, other]).is_empty());
    }

    // parity: learnharness/tests/side-conversation-context.test.ts:69-98 —
    // status-only update, stopped/failed suffixes, corrected wording,
    // legacy snapshot seeding.
    #[test]
    fn ledger_status_updates_and_legacy_snapshots() {
        let first = entries(&[], &[partial_thread()]);
        let mut complete = partial_thread();
        complete.messages[1].pending = Some(false);
        let next = entries(&first, &[complete.clone()]);
        assert_eq!(next.len(), 1);
        assert!(contents(&next)[0].contains("reply status update"), "{}", contents(&next)[0]);
        assert!(contents(&next)[0].contains("now complete"), "{}", contents(&next)[0]);
        assert!(!contents(&next)[0].contains("Continuity lets"), "{}", contents(&next)[0]);
        let mut all = first.clone();
        all.extend(next);
        assert!(entries(&all, &[complete]).is_empty());

        for flags in [SideChatMessage {
            stopped: Some(true),
            ..side_msg("x", "assistant", "x", "2026-11-05T00:00:02Z")
        }, SideChatMessage {
            error: Some("failure".into()),
            ..side_msg("x", "assistant", "x", "2026-11-05T00:00:02Z")
        }] {
            let mut stopped = partial_thread();
            stopped.messages[1].pending = Some(false);
            stopped.messages[1].stopped = flags.stopped;
            stopped.messages[1].error = flags.error;
            let got = entries(&first, &[stopped]);
            assert_eq!(got.len(), 1);
            assert!(contents(&got)[0].contains("incomplete"), "{}", contents(&got)[0]);
        }
        let mut corrected = live_thread();
        corrected.messages[1].text = "A corrected reply.".into();
        let got = entries(&first, &[corrected]);
        assert!(contents(&got)[0].contains("updated wording of the earlier reply"), "{}", contents(&got)[0]);

        // Legacy one-shot snapshot seeds the ledger; the obsolete
        // per-thread contextSnapshot cutoff consumes nothing.
        let old = json!({
            "id": "exchange_side_segment", "role": "custom", "customType": "side-question",
            "content": "LEGACY RAW PREFIX", "display": false, "timestamp": 1,
            "details": {"threadId": "side_segment", "snapshot": serde_json::to_value(partial_thread().messages).unwrap()}
        });
        let mut legacy_thread = live_thread();
        legacy_thread.context_snapshot = Some(vec![]);
        let next = entries(std::slice::from_ref(&old), &[legacy_thread.clone()]);
        assert_eq!(next.len(), 1);
        assert!(contents(&next)[0].contains("continued reply"), "{}", contents(&next)[0]);
        assert_eq!(entries(&[], &[legacy_thread]).len(), 2, "an unpublished legacy cutoff does not consume exchanges");
    }

    // parity: learnharness/tests/side-conversation-context.test.ts:99-112
    #[test]
    fn ledger_orphan_pending_and_compaction_retention() {
        let first = entries(&[], &[partial_thread()]);
        let mut after_restart = live_thread();
        after_restart.messages = vec![after_restart.messages[0].clone()];
        let next = entries(&first, &[after_restart.clone()]);
        assert_eq!(next.len(), 1);
        assert!(contents(&next)[0].contains("failed or was interrupted"), "{}", contents(&next)[0]);
        assert!(!contents(&next)[0].contains("Continuity lets"), "{}", contents(&next)[0]);
        let mut all = first.clone();
        all.extend(next);
        assert!(entries(&all, &[after_restart]).is_empty());

        // Delivery bookkeeping survives compaction without replaying.
        let first = entries(&[], &[partial_thread()]);
        let compaction = json!({
            "id": "cut", "role": "custom", "customType": "compaction",
            "content": "Earlier history summary", "details": {}, "display": false, "timestamp": 3
        });
        let mut with_cut = first.clone();
        with_cut.push(compaction);
        let next = entries(&with_cut, &[live_thread()]);
        assert_eq!(next.len(), 1);
        assert!(!contents(&next)[0].contains("Why can we take the limit"), "{}", contents(&next)[0]);
        assert!(!contents(&next)[0].contains("Continuity lets"), "{}", contents(&next)[0]);
    }

    // parity: learnharness/tests/side-conversation-context.test.ts:149-157
    // (segment assertions; the view-group entry-point half needs the
    // projectView seam and is not in this batch).
    #[test]
    fn segments_end_on_learner_input_only() {
        let messages = vec![
            user_msg("start", "Teach me"),
            assistant_msg("lesson", vec![text_block("Explanation")]),
            assistant_msg("check", vec![text_block("Question")]),
        ];
        assert_eq!(side_segment_id(&messages, Some("check")).as_deref(), Some("lesson"));
        let updates = entries(&messages, &[live_thread()]);
        let mut with_updates = messages.clone();
        with_updates.extend(updates);
        assert_eq!(side_segment_id(&with_updates, None).as_deref(), Some("lesson"));
        let mut with_answer = with_updates.clone();
        with_answer.push(user_msg("answer", "My answer"));
        assert_eq!(side_segment_id(&with_answer, None), None);
        with_answer.push(assistant_msg("reaction", vec![text_block("Next explanation")]));
        assert_eq!(side_segment_id(&with_answer, None).as_deref(), Some("reaction"));
        assert_eq!(side_segment_id(&messages, Some("missing")), None);

        // A non-error question result ends the segment; the call's own
        // message still points at the segment it opened.
        let work = vec![
            user_msg("start", "Teach me"),
            assistant_msg("work", vec![text_block("Working")]),
            assistant_msg("question", vec![call_block("check", "quiz", quiz_args())]),
            result_msg("answer", "check", "quiz", answered_quiz(), false),
            assistant_msg("next", vec![text_block("Next explanation")]),
        ];
        assert_eq!(side_segment_id(&work, Some("question")).as_deref(), Some("work"));
        assert_eq!(side_segment_id(&work, Some("work")).as_deref(), Some("work"));
        assert_eq!(side_segment_id(&work, Some("next")).as_deref(), Some("next"));
    }

    // ─── plugin lesson + segments ──────────────────────────────────────────

    fn plugin_question_snapshot() -> Value {
        json!({
            "protocolVersion": 2, "requiresGrading": true, "pluginId": "fixture",
            "typeId": "code", "label": "Code", "variant": "teach", "questionId": "question",
            "contractVersion": 1,
            "occurrence": {"messageId": "pose", "contentIndex": 0, "toolCallId": "call", "toolName": "custom_code"},
            "input": {"type": "check", "nodeId": "node", "question": "Explain the public code question.", "payload": {"private": "SECRET-PAYLOAD"}},
            "questionSchema": {"type": "object", "properties": {"private": {"type": "string"}}},
            "answerSchema": {"type": "object", "properties": {"private": {"type": "string"}}},
            "showThinking": true, "requiresAnswerRefinement": false
        })
    }

    fn plugin_pose() -> Value {
        json!({
            "id": "pose", "role": "assistant", "stopReason": "toolUse", "timestamp": 1,
            "content": [{"type": "toolCall", "id": "call", "name": "custom_code", "arguments": {"question": "Explain the public code question.", "type": "check", "nodeId": "node", "payload": {"private": "SECRET-PAYLOAD"}}}],
            "lhQuestions": {"0": plugin_question_snapshot()}
        })
    }

    fn plugin_answer(occurrence: Value) -> Value {
        json!({
            "id": "answer", "role": "toolResult", "toolName": "custom_code", "toolCallId": "call",
            "content": [{"type": "text", "text": "SECRET-CONTENT"}], "isError": false, "timestamp": 0,
            "lhQuestionOccurrence": occurrence,
            "details": {
                "kind": "plugin-question", "questionId": "question", "pluginId": "fixture",
                "typeId": "code", "contractVersion": 1,
                "answer": {"private": "SECRET-ANSWER"},
                "grading": {"result": {"private": "SECRET-GRADING"}},
                "thinking": "Public learner thinking",
                "readingThinking": "Public reading thinking",
                "answeredAt": "2026-11-08T00:00:00.000Z"
            }
        })
    }

    fn plugin_occurrence() -> Value {
        json!({"messageId": "pose", "contentIndex": 0, "toolCallId": "call", "toolName": "custom_code"})
    }

    fn assert_no_private(doc: &str) {
        for needle in ["SECRET-", "\"payload\"", "\"answer\"", "\"submission\"", "\"processing\"", "\"grading\""] {
            assert!(!doc.contains(needle), "leaked {needle}:\n{doc}");
        }
    }

    // parity: learnharness/tests/side-plugin-assessments.test.ts:53-65
    // (lesson parts) — spec 03 §5.1 plugin opacity.
    #[test]
    fn plugin_question_lesson_is_opaque() {
        let open = side_chat_lesson_document(&[plugin_pose()]);
        assert!(open.contains("OPEN question"), "{open}");
        assert!(open.contains("Explain the public code question"), "{open}");
        assert_no_private(&open);

        let answered = side_chat_lesson_document(&[
            plugin_pose(),
            plugin_answer(plugin_occurrence()),
        ]);
        assert!(answered.contains("### Question (answered)"), "{answered}");
        assert!(answered.contains("Explain the public code question"), "{answered}");
        assert!(answered.contains("*The learner's notes:* Public learner thinking"), "{answered}");
        assert!(
            answered.contains("*The learner's notes while reading, before this question:* Public reading thinking"),
            "{answered}"
        );
        assert_no_private(&answered);

        // A forged occurrence (contentIndex 2) grants no thinking.
        let mut forged_occurrence = plugin_occurrence();
        forged_occurrence["contentIndex"] = json!(2);
        let forged = side_chat_lesson_document(&[
            plugin_pose(),
            plugin_answer(forged_occurrence),
        ]);
        assert!(!forged.contains("Public learner thinking"), "{forged}");

        // An unreadable annotation hides the question entirely.
        let mut unreadable = plugin_pose();
        unreadable["lhQuestions"]["0"]["protocolVersion"] = json!(99);
        let hidden = side_chat_lesson_document(&[
            unreadable,
            plugin_answer(plugin_occurrence()),
        ]);
        assert!(!hidden.contains("Explain the public code question"), "{hidden}");
        assert!(!hidden.contains("Public learner thinking"), "{hidden}");
        assert_no_private(&hidden);
    }

    fn plugin_problem_snapshot() -> Value {
        json!({
            "protocolVersion": 1, "problemId": "problem", "pluginId": "fixture",
            "typeId": "code", "label": "Code", "contractVersion": 1,
            "input": {
                "statement": "Solve the public practice statement.", "mode": "composition",
                "modelSolution": "SECRET-SOLUTION", "payload": {"private": "SECRET-PROBLEM-PAYLOAD"}
            },
            "problemSchema": {"type": "object"}, "submissionSchema": {"type": "object"},
            "requiresSubmissionRefinement": false, "requiresProcessing": true
        })
    }

    fn plugin_problem_messages() -> Vec<Value> {
        vec![
            json!({
                "id": "problem-pose", "role": "assistant", "stopReason": "toolUse", "timestamp": 1,
                "content": [{"type": "toolCall", "id": "problem-call", "name": "custom_problem", "arguments": {
                    "statement": "Solve the public practice statement.", "mode": "composition",
                    "modelSolution": "SECRET-SOLUTION", "payload": {"private": "SECRET-PROBLEM-PAYLOAD"}
                }}]
            }),
            json!({
                "id": "problem-ack", "role": "toolResult", "toolCallId": "problem-call",
                "toolName": "custom_problem", "content": [{"type": "text", "text": "SECRET-ACK"}],
                "details": {"pluginProblem": plugin_problem_snapshot()},
                "isError": false, "timestamp": 0
            }),
        ]
    }

    fn plugin_submission() -> Value {
        json!({
            "id": "submission", "role": "custom", "customType": "plugin-problem-submission",
            "content": "SECRET-MARKER-CONTENT", "display": true, "timestamp": 0,
            "details": {
                "kind": "plugin-problem-submission", "problemId": "problem", "pluginId": "fixture",
                "typeId": "code", "contractVersion": 1,
                "submission": {"private": "SECRET-SUBMISSION"},
                "thinking": "Public practice thinking",
                "processing": {"result": {"private": "SECRET-PROCESSING"}},
                "submittedAt": "2026-11-08T00:00:00.000Z"
            }
        })
    }

    // parity: learnharness/tests/side-plugin-assessments.test.ts:42-51,67-78
    // (lesson + segment parts; entry points need projectView).
    #[test]
    fn plugin_problem_lesson_and_segments() {
        let messages = plugin_problem_messages();
        let mut with_submission = messages.clone();
        with_submission.push(plugin_submission());
        let doc = side_chat_lesson_document(&with_submission);
        assert!(doc.contains("OPEN problem"), "{doc}");
        assert!(doc.contains("Solve the public practice statement"), "{doc}");
        assert!(doc.contains("### Learner (notes on the problem)\n\nPublic practice thinking"), "{doc}");
        assert_no_private(&doc);

        let mut reacted = with_submission.clone();
        reacted.push(assistant_msg("reaction", vec![text_block("Next attempt")]));
        assert_eq!(side_segment_id(&reacted, None).as_deref(), Some("reaction"));

        let mut forged = plugin_submission();
        forged["details"]["problemId"] = json!("another-problem");
        let mut forged_messages = messages.clone();
        forged_messages.push(forged);
        let forged_doc = side_chat_lesson_document(&forged_messages);
        assert!(!forged_doc.contains("Public practice thinking"), "{forged_doc}");
        forged_messages.push(assistant_msg("same-problem", vec![text_block("Still working")]));
        assert_eq!(
            side_segment_id(&forged_messages, None).as_deref(),
            Some("problem-pose")
        );

        // Plugin questions split segments only on exact matches.
        let pose = plugin_pose();
        let mut forged_answer = plugin_answer(plugin_occurrence());
        forged_answer["lhQuestionOccurrence"]["messageId"] = json!("another-pose");
        let mut forged_seq = vec![pose.clone(), forged_answer];
        forged_seq.push(assistant_msg("after-forged", vec![text_block("Still this question")]));
        assert_eq!(side_segment_id(&forged_seq, None).as_deref(), Some("pose"));
        let mut genuine_seq = vec![pose.clone(), plugin_answer(plugin_occurrence())];
        genuine_seq.push(assistant_msg("reaction", vec![text_block("Next step")]));
        assert_eq!(side_segment_id(&genuine_seq, None).as_deref(), Some("reaction"));
        let mut cancelled = plugin_answer(plugin_occurrence());
        cancelled["details"] = json!({
            "kind": "plugin-question-cancelled", "questionId": "question",
            "occurrence": plugin_occurrence(), "reason": "dismissed"
        });
        let mut cancelled_seq = vec![pose, cancelled];
        cancelled_seq.push(assistant_msg("after-skip", vec![text_block("Next step")]));
        assert_eq!(side_segment_id(&cancelled_seq, None).as_deref(), Some("after-skip"));
    }

    // parity: learnharness/tests/side-plugin-assessments.test.ts:93-102
    #[test]
    fn plugin_assessments_survive_compaction_without_private_data() {
        let tail = assistant_msg("retained", vec![text_block("Retained prose")]);
        let marker = json!({
            "id": "cut", "role": "custom", "customType": "compaction",
            "content": "SECRET-SUMMARY", "display": false,
            "details": {"firstKeptMessageId": "retained", "tokensBefore": 1, "at": "2026-11-08T00:00:00.000Z"},
            "timestamp": 3
        });
        for prefix in [vec![plugin_pose()], plugin_problem_messages()] {
            let mut record = prefix;
            record.push(tail.clone());
            record.push(marker.clone());
            let doc = side_chat_lesson_document(&record);
            assert!(
                doc.contains("public code question") || doc.contains("public practice statement"),
                "{doc}"
            );
            assert!(doc.contains("Retained prose"), "{doc}");
            assert_no_private(&doc);
        }
        let completed = side_chat_lesson_document(&[
            plugin_pose(),
            plugin_answer(plugin_occurrence()),
            tail,
            marker,
        ]);
        assert!(!completed.contains("public code question"), "{completed}");
        assert!(!completed.contains("Public learner thinking"), "{completed}");
        assert_no_private(&completed);
    }

    // parity: learnharness/tests/side-chat.test.ts:347-364 (store seam is
    // in lh-store; the record round-trip lives here) — spec 01 §sideChats.
    #[test]
    fn chat_record_side_chats_round_trip_byte_exact() {
        let text = r#"{"id":"chat_1","title":"t","createdAt":"2026-01-01T00:00:00.000Z","updatedAt":"2026-01-01T00:00:00.000Z","messages":[],"sideChats":[{"id":"side_m1","anchor":{"messageId":"m1","partId":"m1-t0","blockIndex":0,"blockText":"Para."},"open":true,"createdAt":"2026-01-01T00:00:00.000Z","messages":[{"id":"q1","role":"user","text":"why?","quotes":["Para."],"at":"2026-01-01T00:00:01.000Z","quoteCitations":["link"]},{"id":"a1","role":"assistant","text":"because","at":"2026-01-01T00:00:02.000Z","model":"p:m","requestId":"r1","stopped":true}]}],"version":2}"#;
        let mut record: ChatRecord = serde_json::from_str(text).unwrap();
        let threads = record.side_chats();
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].messages[0].quotes, Some(vec!["Para.".to_string()]));
        assert_eq!(threads[0].messages[1].model.as_deref(), Some("p:m"));
        assert_eq!(threads[0].messages[1].stopped, Some(true));
        record.set_side_chats(threads);
        assert_eq!(serde_json::to_string(&record.0).unwrap(), text);

        // Absent reads empty; empty removal drops the key; a fresh set
        // appends as the new last key (before the store stamps version).
        record.set_side_chats(vec![]);
        assert!(!record.0.contains_key("sideChats"));
        assert!(record.side_chats().is_empty());
        let record2 = ChatRecord::new("c".into(), "t".into(), "2026-01-01T00:00:00.000Z".into());
        assert!(record2.side_chats().is_empty());
    }

    // parity: learnharness/src/core/question-core.ts:600-648 — the
    // deterministic shuffle reproduces the TS saved-record order for
    // the golden call (same pin as lh-agent's options tests).
    #[test]
    fn shuffle_matches_ts_golden_record() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../learnharness/tests/fixtures/golden-data/chats/chat_mv27rrra_feff23b6.json"
        );
        let Ok(text) = std::fs::read_to_string(path) else {
            return; // oracle checkout missing
        };
        let chat: Value = serde_json::from_str(&text).unwrap();
        let call = chat["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|m| m["content"].as_array().cloned().unwrap_or_default())
            .find(|c| {
                c["type"] == "toolCall"
                    && c["id"]
                        .as_str()
                        .is_some_and(|id| id.starts_with("call_b55e75640e3a414f801b2dcb0e0a8bfd"))
            })
            .unwrap()
            .clone();
        let call_id = call["id"].as_str().unwrap();
        let parsed =
            crate::question::parse_question_input_full("probe", Some(&call["arguments"])).unwrap();
        let display =
            crate::question::question_display_options(&parsed.options, "quiz", false, call_id);
        let starts: Vec<String> = display
            .options
            .iter()
            .map(|o| o.label.chars().take(20).collect())
            .collect();
        assert_eq!(
            starts,
            ["Forgetting is modele", "Forgetting is absorb", "Mastery is absorbing", "Mastery can regress "]
        );
        assert_eq!(
            display.option_order,
            Some(vec![('A', 3), ('B', 4), ('C', 1), ('D', 2)])
        );
    }
}
