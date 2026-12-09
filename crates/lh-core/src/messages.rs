//! Helpers over stored Pi messages (`LhMessage` = Pi `AgentMessage` + `id`).
//! TS: `src/core/native-messages.ts`.

use serde_json::{json, Value};

use crate::plugin_questions::{
    plugin_problem_for_call, plugin_question_answer_reads, plugin_question_result_matches,
    read_plugin_question_cancellation, read_plugin_question_message_annotation,
    PluginQuestionAnnotationRead, PluginQuestionOccurrence, PluginQuestionSnapshot,
    PluginProblemSnapshot,
};
use crate::question::parse_question_input;

pub fn role(m: &Value) -> &str {
    m.get("role").and_then(Value::as_str).unwrap_or_default()
}

pub fn id(m: &Value) -> Option<&str> {
    m.get("id").and_then(Value::as_str)
}

/// A user text message as stored (`{id, role, content, timestamp}`; key
/// order matches the TS writer).
pub fn user_text(id: String, text: &str, timestamp: i64) -> Value {
    json!({ "id": id, "role": "user", "content": text, "timestamp": timestamp })
}

/// `toolCall` blocks of an assistant message.
pub fn tool_calls(m: &Value) -> Vec<&Value> {
    if role(m) != "assistant" {
        return vec![];
    }
    m.get("content")
        .and_then(Value::as_array)
        .map(|c| {
            c.iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("toolCall"))
                .collect()
        })
        .unwrap_or_default()
}

/// Concatenated `text` blocks of a message (string content counts as text).
pub fn text_of(m: &Value) -> String {
    match m.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

/// The record tail with trailing side-question markers dropped. TS:
/// `tailIgnoringSideQuestions` + `isSideQuestionMarker`
/// (`native-messages.ts:140-149`).
fn tail_ignoring_side_questions(messages: &[Value]) -> &[Value] {
    let mut end = messages.len();
    while end > 0 {
        let m = &messages[end - 1];
        let is_side = role(m) == "custom"
            && matches!(
                m.get("customType").and_then(Value::as_str),
                Some("side-question" | "side-question-told")
            );
        if !is_side {
            break;
        }
        end -= 1;
    }
    &messages[..end]
}

/// Is this record message a user-dismissed question result (a dismissed
/// native answer, or a readable plugin-question cancellation)? TS:
/// `isDismissedResult` (`native-messages.ts:954-958`).
fn is_dismissed_result(m: &Value) -> bool {
    if role(m) != "toolResult" {
        return false;
    }
    let details = m.get("details").cloned().unwrap_or(Value::Null);
    details.get("dismissed") == Some(&Value::Bool(true))
        || read_plugin_question_cancellation(&details, None).is_some()
}

/// The dismissal pause: the record ends in user dismissal — the session
/// waits for the USER, and nothing auto-wakes while paused. TS:
/// `endsInDismissal` (`native-messages.ts:966-970`).
pub fn ends_in_dismissal(messages: &[Value]) -> bool {
    let tail = tail_ignoring_side_questions(messages);
    tail.last().is_some_and(is_dismissed_result)
}

/// True when the record ends on a question-recovery error result. TS:
/// `endsInQuestionRecovery` (`native-messages.ts:975-980`).
pub fn ends_in_question_recovery(messages: &[Value]) -> bool {
    let tail = tail_ignoring_side_questions(messages);
    let Some(last) = tail.last() else {
        return false;
    };
    role(last) == "toolResult"
        && last.get("isError") == Some(&Value::Bool(true))
        && last.get("details").and_then(|d| d.get("questionRecovery")) == Some(&Value::Bool(true))
}

/// Successful `probe_done` result MESSAGE ids, in transcript order. A
/// call from a failed/aborted generation grants no completion
/// authority; the matching result must not be an error nor explicitly
/// refuse with `details.ok === false`. TS: `probeDoneResultIds`
/// (`native-messages.ts:900-918`).
pub fn probe_done_result_ids(messages: &[Value]) -> Vec<String> {
    let mut calls: Vec<&str> = Vec::new();
    let mut results: Vec<String> = Vec::new();
    for m in messages {
        match role(m) {
            "assistant" => {
                if matches!(
                    m.get("stopReason").and_then(Value::as_str),
                    Some("error" | "aborted")
                ) {
                    continue;
                }
                for block in m
                    .get("content")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if block.get("type").and_then(Value::as_str) == Some("toolCall")
                        && block.get("name").and_then(Value::as_str) == Some("probe_done")
                    {
                        if let Some(call_id) = block.get("id").and_then(Value::as_str) {
                            calls.push(call_id);
                        }
                    }
                }
            }
            "toolResult" => {
                let matched = m.get("toolName").and_then(Value::as_str) == Some("probe_done")
                    && m.get("toolCallId")
                        .and_then(Value::as_str)
                        .is_some_and(|id| calls.contains(&id))
                    && m.get("isError") != Some(&Value::Bool(true))
                    && m.get("details").and_then(|d| d.get("ok")) != Some(&Value::Bool(false));
                if matched {
                    if let Some(mid) = m.get("id").and_then(Value::as_str) {
                        if !results.iter().any(|r| r == mid) {
                            results.push(mid.to_string());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    results
}

// ─── native scans: question/plugin calls + input causes (D2a) ─────────────
//
// TS: `questionCallsOf`/`pluginQuestionCallsOf`/`nativeInputCause`/
// `probeHandoffOwed` (+ `trailingToolResultStart`, `resultIdsFrom`) in
// `src/core/native-messages.ts`; `QUESTION_TOOLS` in
// `src/core/pending.ts:53-59`.

/// TS: `QUESTION_TOOLS` in `src/core/pending.ts:53-59`.
pub const QUESTION_TOOLS: [&str; 5] = ["quiz", "probe", "ask_user_question", "explain", "recall"];

/// JS truthiness for fields TS reads in boolean position (`isError`,
/// `dismissed`, `argumentsError`): `false`/null/absent/empty-string/0 are
/// falsy, everything else (including objects) is truthy.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(_) => true,
    }
}

/// TS `resultIdsFrom` (`native-messages.ts:621-629`): every toolResult's
/// toolCallId in the given slice.
fn result_ids_from(messages: &[Value]) -> std::collections::HashSet<String> {
    messages
        .iter()
        .filter(|m| role(m) == "toolResult")
        .filter_map(|m| {
            m.get("toolCallId")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect()
}

/// One unresolved builtin question call. TS: `QuestionCall` in
/// `src/core/native-messages.ts:856-858` (`input` stays the RAW recorded
/// arguments, `None` when the block carried none).
#[derive(Debug, Clone, PartialEq)]
pub struct QuestionCall {
    pub tool_call_id: String,
    pub tool: String,
    pub input: Option<Value>,
    pub message_id: String,
    pub content_index: usize,
    pub status: QuestionCallStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestionCallStatus {
    Streaming,
    Answerable,
    Malformed,
    Failed,
}

/// Newest native assistant only; siblings in call order. TS:
/// `questionCallsOf` (`native-messages.ts:863-882`): unanswered
/// question-tool calls with no plugin annotation, classified by the
/// generation's stopReason and the display parse (`parseQuestionInput`).
/// Older assistants are never revived, even when the newest has none.
pub fn question_calls_of(messages: &[Value]) -> Vec<QuestionCall> {
    for (mi, m) in messages.iter().enumerate().rev() {
        if role(m) != "assistant" {
            continue;
        }
        let answered = result_ids_from(&messages[mi + 1..]);
        let mut calls = Vec::new();
        if let Some(content) = m.get("content").and_then(Value::as_array) {
            let stop = m.get("stopReason").and_then(Value::as_str);
            for (content_index, block) in content.iter().enumerate() {
                if block.get("type").and_then(Value::as_str) != Some("toolCall") {
                    continue;
                }
                let Some(tool) = block.get("name").and_then(Value::as_str) else {
                    continue;
                };
                if !QUESTION_TOOLS.contains(&tool) {
                    continue;
                }
                let tool_call_id = block
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if answered.contains(&tool_call_id) {
                    continue;
                }
                if !matches!(
                    read_plugin_question_message_annotation(m, content_index),
                    PluginQuestionAnnotationRead::Absent
                ) {
                    continue;
                }
                let status = match stop {
                    Some("error" | "aborted") => QuestionCallStatus::Failed,
                    Some("pending") => QuestionCallStatus::Streaming,
                    Some("length") => QuestionCallStatus::Malformed,
                    _ if truthy(block.get("argumentsError")) => QuestionCallStatus::Malformed,
                    _ if !parse_question_input(tool, block.get("arguments")) => {
                        QuestionCallStatus::Malformed
                    }
                    _ => QuestionCallStatus::Answerable,
                };
                calls.push(QuestionCall {
                    tool_call_id,
                    tool: tool.to_string(),
                    input: block.get("arguments").cloned(),
                    message_id: id(m).unwrap_or_default().to_string(),
                    content_index,
                    status,
                });
            }
        }
        return calls;
    }
    Vec::new()
}

/// One unresolved saved plugin-question call. TS: `PluginQuestionCall`
/// in `src/core/native-messages.ts:768-774` (`snapshot` present only for
/// canonical posed authority).
#[derive(Debug, Clone, PartialEq)]
pub struct PluginQuestionCall {
    pub occurrence: PluginQuestionOccurrence,
    pub annotation: PluginQuestionAnnotationRead,
    pub status: PluginQuestionCallStatus,
    pub snapshot: Option<PluginQuestionSnapshot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginQuestionCallStatus {
    Answerable,
    Unreadable,
    Attempt,
    Failed,
    Streaming,
}

/// Unresolved saved plugin questions, newest message first, answered
/// occurrences omitted. TS: `pluginQuestionCallsOf` +
/// `scanPluginQuestionCalls` (`native-messages.ts:781-802`); the result
/// match is the D1 `plugin_question_result_matches`.
pub fn plugin_question_calls_of(messages: &[Value]) -> Vec<PluginQuestionCall> {
    let mut calls = Vec::new();
    for (mi, m) in messages.iter().enumerate().rev() {
        if role(m) != "assistant" {
            continue;
        }
        let Some(content) = m.get("content").and_then(Value::as_array) else {
            continue;
        };
        for (content_index, block) in content.iter().enumerate() {
            if block.get("type").and_then(Value::as_str) != Some("toolCall") {
                continue;
            }
            let annotation = read_plugin_question_message_annotation(m, content_index);
            if matches!(annotation, PluginQuestionAnnotationRead::Absent) {
                continue;
            }
            let occurrence = PluginQuestionOccurrence {
                message_id: id(m).unwrap_or_default().to_string(),
                content_index,
                tool_call_id: block
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                tool_name: block
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            };
            if messages[mi + 1..]
                .iter()
                .any(|r| plugin_question_result_matches(r, &occurrence, &annotation))
            {
                continue;
            }
            let stop = m.get("stopReason").and_then(Value::as_str);
            let (status, snapshot) = match &annotation {
                PluginQuestionAnnotationRead::Posed { snapshot } => {
                    (PluginQuestionCallStatus::Answerable, Some(snapshot.clone()))
                }
                PluginQuestionAnnotationRead::Unreadable { .. } => {
                    (PluginQuestionCallStatus::Unreadable, None)
                }
                _ => {
                    let status = match stop {
                        Some("error" | "aborted") => PluginQuestionCallStatus::Failed,
                        Some("pending") => PluginQuestionCallStatus::Streaming,
                        _ => PluginQuestionCallStatus::Attempt,
                    };
                    (status, None)
                }
            };
            calls.push(PluginQuestionCall {
                occurrence,
                annotation,
                status,
                snapshot,
            });
        }
    }
    calls
}

/// TS: `PRACTICE_PROBLEM_TOOL` (`native-messages.ts:305`).
pub const PRACTICE_PROBLEM_TOOL: &str = "problem";
/// TS: `PRACTICE_CONCLUDE_TOOL` (`native-messages.ts:306`).
pub const PRACTICE_CONCLUDE_TOOL: &str = "conclude";

/// The ids of tool calls whose results are CLEAN (not errored) — the only
/// calls that ever happened, per the honest-activation ruling. TS:
/// `cleanToolCallIds` (`native-messages.ts:466-474`).
fn clean_tool_call_ids(messages: &[Value]) -> std::collections::HashSet<String> {
    let mut ids = std::collections::HashSet::new();
    for m in messages {
        if role(m) != "toolResult" || truthy(m.get("isError")) {
            continue;
        }
        if let Some(call_id) = m.get("toolCallId").and_then(Value::as_str) {
            ids.insert(call_id.to_string());
        }
    }
    ids
}

/// A recognized practice pose at one call occurrence: the pose input
/// (commentary-free arguments or the plugin snapshot's input) plus the
/// plugin snapshot when the pose is a plugin problem. TS:
/// `practiceProblemForCall`'s return (`native-messages.ts:477-484`).
#[derive(Debug, Clone, PartialEq)]
pub struct PracticeProblem {
    pub input: Option<Value>,
    pub plugin_problem: Option<PluginProblemSnapshot>,
}

/// Common practice pose recognition, independent of the currently
/// enabled plugins. TS: `practiceProblemForCall`
/// (`native-messages.ts:477-484`).
pub fn practice_problem_for_call(
    messages: &[Value],
    occurrence: &PluginQuestionOccurrence,
) -> Option<PracticeProblem> {
    let owner = messages.iter().find(|m| {
        id(m) == Some(occurrence.message_id.as_str()) && role(m) == "assistant"
    })?;
    let content = owner.get("content")?.as_array()?;
    let call = content.get(occurrence.content_index)?;
    if call.get("type").and_then(Value::as_str) != Some("toolCall")
        || call.get("id").and_then(Value::as_str) != Some(occurrence.tool_call_id.as_str())
        || call.get("name").and_then(Value::as_str) != Some(occurrence.tool_name.as_str())
    {
        return None;
    }
    if occurrence.tool_name == PRACTICE_PROBLEM_TOOL {
        return Some(PracticeProblem {
            input: call.get("arguments").cloned(),
            plugin_problem: None,
        });
    }
    let snapshot = plugin_problem_for_call(messages, occurrence)?;
    Some(PracticeProblem {
        input: Some(snapshot.input.clone()),
        plugin_problem: Some(snapshot),
    })
}

/// The newest cleanly-posed problem still active: its call id, pose
/// input, and plugin snapshot when the pose is a plugin problem.
/// TS: `activeProblemOf` (`native-messages.ts:537-542`).
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveProblem {
    pub tool_call_id: String,
    pub input: Option<Value>,
    pub plugin_problem: Option<PluginProblemSnapshot>,
}

fn active_problem_call(
    messages: &[Value],
) -> Option<(PluginQuestionOccurrence, PracticeProblem)> {
    // HONEST ACTIVATION (owner ruling, 2026-10-05): calls count only
    // through their RESULTS — a problem activates on its clean ack, a
    // conclude frees on its clean ack; errored and dangling calls are
    // skipped. TS: `activeProblemCallOf` (`native-messages.ts:549-581`).
    let clean = clean_tool_call_ids(messages);
    for m in messages.iter().rev() {
        match role(m) {
            "custom" => {
                if m.get("customType").and_then(Value::as_str) == Some("problem-dismissed") {
                    return None;
                }
                continue;
            }
            "assistant" => {
                let Some(content) = m.get("content").and_then(Value::as_array) else {
                    continue;
                };
                for (bi, block) in content.iter().enumerate().rev() {
                    if block.get("type").and_then(Value::as_str) != Some("toolCall") {
                        continue;
                    }
                    let Some(block_id) = block.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    let block_name = block.get("name").and_then(Value::as_str).unwrap_or("");
                    if block_name == PRACTICE_CONCLUDE_TOOL {
                        if clean.contains(block_id) {
                            return None; // a CLEAN conclude frees
                        }
                        continue; // errored/dangling conclude: the free never happened
                    }
                    let occurrence = PluginQuestionOccurrence {
                        message_id: id(m).unwrap_or_default().to_string(),
                        content_index: bi,
                        tool_call_id: block_id.to_string(),
                        tool_name: block_name.to_string(),
                    };
                    if let Some(problem) = practice_problem_for_call(messages, &occurrence) {
                        if clean.contains(block_id) {
                            return Some((occurrence, problem));
                        }
                    }
                    // errored/dangling pose — it did not go through; keep scanning
                }
            }
            _ => continue,
        }
    }
    None
}

/// The active practice problem, if any. TS: `activeProblemOf`
/// (`native-messages.ts:537-542`).
pub fn active_problem_of(messages: &[Value]) -> Option<ActiveProblem> {
    let (occurrence, problem) = active_problem_call(messages)?;
    Some(ActiveProblem {
        tool_call_id: occurrence.tool_call_id,
        input: problem.input,
        plugin_problem: problem.plugin_problem,
    })
}

/// Exact source of the same clean activation selected by
/// [`active_problem_of`]. TS: `activeProblemOccurrenceOf`
/// (`native-messages.ts:545-547`).
pub fn active_problem_occurrence_of(messages: &[Value]) -> Option<PluginQuestionOccurrence> {
    active_problem_call(messages).map(|(occurrence, _)| occurrence)
}

/// The full pose-side fold for a conclude call: the newest clean pose
/// BEFORE this physical conclude call (never a later pose in the same
/// batch); a pose the record never acked folds nothing. TS:
/// `problemInputForConclude` (`native-messages.ts:503-535`).
pub fn problem_input_for_conclude(messages: &[Value], conclude_call_id: &str) -> Option<Value> {
    let conclude_message_index = messages.iter().position(|m| {
        role(m) == "assistant"
            && m.get("content")
                .and_then(Value::as_array)
                .is_some_and(|content| {
                    content.iter().any(|b| {
                        b.get("type").and_then(Value::as_str) == Some("toolCall")
                            && b.get("id").and_then(Value::as_str) == Some(conclude_call_id)
                    })
                })
    })?;
    let clean = clean_tool_call_ids(messages);
    let mut mi = conclude_message_index as i64;
    while mi >= 0 {
        let m = &messages[mi as usize];
        if role(m) == "assistant" {
            if let Some(content) = m.get("content").and_then(Value::as_array) {
                let last_index: i64 = if mi as usize == conclude_message_index {
                    content
                        .iter()
                        .position(|b| {
                            b.get("type").and_then(Value::as_str) == Some("toolCall")
                                && b.get("id").and_then(Value::as_str) == Some(conclude_call_id)
                        })
                        .map(|p| p as i64 - 1)
                        .unwrap_or(-1)
                } else {
                    content.len() as i64 - 1
                };
                let mut bi = last_index;
                while bi >= 0 {
                    let block = &content[bi as usize];
                    if block.get("type").and_then(Value::as_str) == Some("toolCall") {
                        if let Some(block_id) = block.get("id").and_then(Value::as_str) {
                            if clean.contains(block_id) {
                                let occurrence = PluginQuestionOccurrence {
                                    message_id: id(m).unwrap_or_default().to_string(),
                                    content_index: bi as usize,
                                    tool_call_id: block_id.to_string(),
                                    tool_name: block
                                        .get("name")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_string(),
                                };
                                if let Some(problem) =
                                    practice_problem_for_call(messages, &occurrence)
                                {
                                    // TS `problem.input ?? undefined`.
                                    return problem.input.filter(|v| !v.is_null());
                                }
                            }
                        }
                    }
                    bi -= 1;
                }
            }
        }
        mi -= 1;
    }
    None
}

/// Latest response only: never borrow an older process/model's window
/// when a fresh response has no metadata; compaction invalidates the
/// old report. TS: `cliContextWindowOf` (`native-messages.ts:118-128`),
/// Claude Code provider id from `src/core/contracts/claude-code.ts:1`.
pub fn cli_context_window_of(messages: &[Value]) -> Option<(String, u64)> {
    for m in messages.iter().rev() {
        if role(m) == "custom" && m.get("customType").and_then(Value::as_str) == Some("compaction") {
            return None;
        }
        if role(m) != "assistant" {
            continue;
        }
        let provider = m.get("provider").and_then(Value::as_str).unwrap_or("");
        let model = match m.get("model") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => {
                crate::question::js_number_string(n.as_f64().unwrap_or_default())
            }
            Some(Value::Null) => "null".to_string(),
            _ => "undefined".to_string(),
        };
        let tokens = m
            .get("cliContextWindow")
            .and_then(Value::as_f64)
            .filter(|f| f.is_finite() && f.fract() == 0.0 && *f > 0.0 && *f <= 9_007_199_254_740_991.0);
        return match (provider, tokens) {
            ("claude-code", Some(tokens)) => {
                Some((format!("claude-code:{model}"), tokens as u64))
            }
            _ => None,
        };
    }
    None
}

/// Who authored one input message, from native shapes only. TS:
/// `NativeInputCause` (`native-messages.ts:984`), `nativeInputCause`
/// (:986-1010): flattened user roles / id prefixes / prose confer no
/// permission — only a user message, the named learner markers, a
/// well-formed answer to a unique recorded call, or a recovery result
/// for a malformed call counts as `Learner`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeInputCause {
    Learner,
    Automatic,
    Neutral,
    Unrecognizable,
}

pub fn native_input_cause(message: &Value, history: &[Value]) -> NativeInputCause {
    use NativeInputCause::{Automatic, Learner, Neutral, Unrecognizable};
    match role(message) {
        "user" => Learner,
        "system" | "assistant" => Neutral,
        "custom" => match message.get("customType").and_then(Value::as_str) {
            Some("probe-handoff" | "subagent-steer" | "subagent-abort") => Automatic,
            Some("practice-thinking" | "plugin-problem-submission" | "practice-next") => Learner,
            Some(
                "graph-context" | "plan-block" | "problem-dismissed" | "compaction"
                | "side-question" | "side-question-told",
            ) => Neutral,
            _ => Unrecognizable,
        },
        "toolResult" => {
            let details = message.get("details").cloned().unwrap_or(Value::Null);
            if plugin_question_answer_reads(&details, None) {
                return if plugin_question_calls_of(history).iter().any(|call| {
                    matches!(call.annotation, PluginQuestionAnnotationRead::Posed { .. })
                        && plugin_question_result_matches(
                            message,
                            &call.occurrence,
                            &call.annotation,
                        )
                }) {
                    Learner
                } else {
                    Unrecognizable
                };
            }
            if read_plugin_question_cancellation(&details, None).is_some() {
                return Neutral;
            }
            let tool_name = message.get("toolName").and_then(Value::as_str);
            if truthy(message.get("isError"))
                && details.get("questionRecovery") == Some(&Value::Bool(true))
            {
                let matched = question_calls_of(history).iter().any(|call| {
                    call.status == QuestionCallStatus::Malformed
                        && Some(call.tool_call_id.as_str())
                            == message.get("toolCallId").and_then(Value::as_str)
                        && Some(call.tool.as_str()) == tool_name
                });
                return if matched { Learner } else { Unrecognizable };
            }
            if !tool_name.is_some_and(|t| QUESTION_TOOLS.contains(&t))
                || truthy(message.get("isError"))
                || details.is_null()
                || truthy(details.get("dismissed"))
            {
                return Neutral;
            }
            let shape_ok = matches!(
                details.get("kind").and_then(Value::as_str),
                Some("quiz" | "ask" | "explain")
            ) && details.get("questionText").is_some_and(Value::is_string)
                && details.get("dontKnow").is_some_and(Value::is_boolean)
                && details.get("answers").is_some_and(Value::is_array)
                && details.get("answeredAt").is_some_and(Value::is_string);
            if !shape_ok {
                return Unrecognizable;
            }
            let tool_call_id = message.get("toolCallId").and_then(Value::as_str);
            let mut matching_names: Vec<Option<&str>> = Vec::new();
            for m in history {
                if role(m) != "assistant" {
                    continue;
                }
                if let Some(content) = m.get("content").and_then(Value::as_array) {
                    for block in content {
                        if block.get("type").and_then(Value::as_str) == Some("toolCall")
                            && block.get("id").and_then(Value::as_str) == tool_call_id
                            && tool_call_id.is_some()
                        {
                            matching_names.push(block.get("name").and_then(Value::as_str));
                        }
                    }
                }
            }
            if matching_names.len() == 1 && matching_names[0] == tool_name {
                Learner
            } else {
                Unrecognizable
            }
        }
        _ => Unrecognizable,
    }
}

/// Index where the trailing contiguous toolResult batch starts. TS:
/// `trailingToolResultStart` (`native-messages.ts:1044-1049`).
fn trailing_tool_result_start(messages: &[Value]) -> Option<usize> {
    if !matches!(messages.last(), Some(m) if role(m) == "toolResult") {
        return None;
    }
    let mut start = messages.len() - 1;
    while start > 0 && role(&messages[start - 1]) == "toolResult" {
        start -= 1;
    }
    Some(start)
}

/// A clean probe conclusion at the tail owes the server's handoff, not
/// an automatic client continuation. TS: `probeHandoffOwed`
/// (`native-messages.ts:1054-1063`): the trailing results batch belongs
/// to an assistant holding a clean `probe_done`, and no later message
/// (before the tail ends) is a learner-authored input.
pub fn probe_handoff_owed(record: &[Value]) -> bool {
    let messages = tail_ignoring_side_questions(record);
    let Some(start) = trailing_tool_result_start(messages) else {
        return false;
    };
    if start == 0 || role(&messages[start - 1]) != "assistant" {
        return false;
    }
    let concluded_ids = probe_done_result_ids(&messages[start - 1..]);
    if concluded_ids.is_empty() {
        return false;
    }
    let Some(concluded_at) = messages
        .iter()
        .rposition(|m| id(m).is_some_and(|mid| concluded_ids.iter().any(|c| c == mid)))
    else {
        return false;
    };
    !messages[concluded_at + 1..]
        .iter()
        .enumerate()
        .any(|(index, message)| {
            native_input_cause(message, &messages[..concluded_at + 1 + index])
                == NativeInputCause::Learner
        })
}

/// Tool call ids that have no matching `toolResult` yet (pending questions).
pub fn unanswered_tool_calls(messages: &[Value]) -> Vec<Value> {
    let answered: std::collections::HashSet<&str> = messages
        .iter()
        .filter(|m| role(m) == "toolResult")
        .filter_map(|m| m.get("toolCallId").and_then(Value::as_str))
        .collect();
    messages
        .iter()
        .flat_map(tool_calls)
        .filter(|c| {
            c.get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| !answered.contains(id))
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(id: &str, details: Value, is_error: bool) -> Value {
        json!({
            "id": id, "role": "toolResult", "toolCallId": "c1", "toolName": "quiz",
            "content": [{"type": "text", "text": "x"}], "details": details,
            "isError": is_error, "timestamp": 1
        })
    }

    fn side_marker(custom_type: &str) -> Value {
        json!({"id": "s1", "role": "custom", "customType": custom_type, "content": "side", "display": true, "details": {}, "timestamp": 2})
    }

    // parity: learnharness/src/core/native-messages.ts:966-970
    #[test]
    fn ends_in_dismissal_reads_the_tail() {
        let dismissed = result("r1", json!({"kind": "quiz", "dismissed": true}), false);
        assert!(ends_in_dismissal(std::slice::from_ref(&dismissed)));
        // Trailing side-question markers are ignored.
        assert!(ends_in_dismissal(&[
            dismissed.clone(),
            side_marker("side-question")
        ]));
        assert!(ends_in_dismissal(&[
            dismissed,
            side_marker("side-question-told")
        ]));

        // A plugin-question cancellation counts as dismissal.
        let cancelled = result(
            "r2",
            json!({
                "kind": "plugin-question-cancelled", "reason": "dismissed",
                "occurrence": {"messageId": "a1", "contentIndex": 0, "toolCallId": "c1", "toolName": "quiz"}
            }),
            false,
        );
        assert!(ends_in_dismissal(&[cancelled]));

        let answered = result("r3", json!({"kind": "quiz", "dismissed": false}), false);
        assert!(!ends_in_dismissal(&[answered]));
        assert!(!ends_in_dismissal(&[]));
        // A later user message flips the pause off by changing the tail.
        let user = json!({"id": "u1", "role": "user", "content": "moving on", "timestamp": 3});
        let dismissed = result("r1", json!({"dismissed": true}), false);
        assert!(!ends_in_dismissal(&[dismissed, user]));
    }

    // parity: learnharness/src/core/native-messages.ts:975-980
    #[test]
    fn ends_in_question_recovery_reads_the_tail() {
        let recovery = result("r1", json!({"questionRecovery": true}), true);
        assert!(ends_in_question_recovery(std::slice::from_ref(&recovery)));
        assert!(ends_in_question_recovery(&[
            recovery,
            side_marker("side-question")
        ]));

        let not_error = result("r2", json!({"questionRecovery": true}), false);
        assert!(!ends_in_question_recovery(&[not_error]));
        let plain_error = result("r3", json!({"other": true}), true);
        assert!(!ends_in_question_recovery(&[plain_error]));
        assert!(!ends_in_question_recovery(&[]));
    }

    // parity: learnharness/src/core/native-messages.ts:900-918
    #[test]
    fn probe_done_result_ids_requires_a_clean_concluded_call() {
        let assistant = |stop: Option<&str>| {
            let mut m = json!({
                "id": "a1", "role": "assistant",
                "content": [{"type": "toolCall", "id": "done1", "name": "probe_done", "arguments": {}}],
                "timestamp": 1
            });
            if let Some(stop) = stop {
                m["stopReason"] = json!(stop);
            }
            m
        };
        let done_result = |id: &str, details: Value, is_error: bool| {
            json!({
                "id": id, "role": "toolResult", "toolCallId": "done1", "toolName": "probe_done",
                "content": [{"type": "text", "text": "ok"}], "details": details,
                "isError": is_error, "timestamp": 2
            })
        };

        assert_eq!(
            probe_done_result_ids(&[
                assistant(None),
                done_result("r1", json!({"ok": true}), false)
            ]),
            ["r1"]
        );
        // Older clean acknowledgments without ok:true still count.
        assert_eq!(
            probe_done_result_ids(&[assistant(None), done_result("r1", json!(null), false)]),
            ["r1"]
        );
        // Explicit refusal, error results, failed generations, and
        // unmatched calls grant nothing.
        assert!(probe_done_result_ids(&[
            assistant(None),
            done_result("r1", json!({"ok": false}), false)
        ])
        .is_empty());
        assert!(probe_done_result_ids(&[
            assistant(None),
            done_result("r1", json!({"ok": true}), true)
        ])
        .is_empty());
        assert!(probe_done_result_ids(&[
            assistant(Some("error")),
            done_result("r1", json!({"ok": true}), false)
        ])
        .is_empty());
        assert!(probe_done_result_ids(&[
            assistant(Some("aborted")),
            done_result("r1", json!({"ok": true}), false)
        ])
        .is_empty());
        assert!(probe_done_result_ids(&[done_result("r1", json!({"ok": true}), false)]).is_empty());
    }

    // ─── D2a scans ────────────────────────────────────────────────────────

    fn assistant_with_calls(id: &str, stop: &str, calls: &[(&str, &str, Value)]) -> Value {
        json!({
            "id": id, "role": "assistant", "stopReason": stop, "timestamp": 1,
            "content": calls.iter().map(|(call_id, name, args)| json!({
                "type": "toolCall", "id": call_id, "name": name, "arguments": args
            })).collect::<Vec<_>>()
        })
    }

    fn result_for(
        id: &str,
        tool_call_id: &str,
        tool_name: &str,
        details: Value,
        is_error: bool,
    ) -> Value {
        json!({
            "id": id, "role": "toolResult", "toolCallId": tool_call_id, "toolName": tool_name,
            "content": [{"type": "text", "text": "x"}], "details": details,
            "isError": is_error, "timestamp": 2
        })
    }

    // parity: learnharness/tests/prober-stop-after-probe-done.test.ts:84-117
    fn probe_args() -> Value {
        json!({
            "question": "What happens to the secant slope as h approaches 0?",
            "options": [
                {"label": "Approaches tangent slope", "value": "a"},
                {"label": "Always zero", "value": "b"}
            ],
            "correctAnswer": "a",
            "explanation": "The limit of the difference quotient is the tangent slope."
        })
    }

    fn concluded_pair() -> (Value, Value) {
        let call = assistant_with_calls(
            "pd-call",
            "toolUse",
            &[("pd", "probe_done", json!({"assessment": {}}))],
        );
        let result = result_for("pd-result", "pd", "probe_done", json!({"ok": true}), false);
        (call, result)
    }

    fn answer_result(id: &str, tool_call_id: &str, tool: &str) -> Value {
        result_for(
            id,
            tool_call_id,
            tool,
            json!({
                "kind": "quiz", "tool": tool, "questionText": "Q?", "dontKnow": true,
                "answers": [], "answeredAt": "2026-11-02T12:00:00.000Z"
            }),
            false,
        )
    }

    // parity: learnharness/src/core/native-messages.ts:1054-1063
    // (probeHandoffOwed; cases mirror tests/prober-stop-after-probe-done.test.ts:492-499,
    // where needsContinuation is probeHandoffOwed's inverse at the tail)
    #[test]
    fn probe_handoff_owed_reads_the_concluded_tail() {
        let (call, result) = concluded_pair();
        assert!(probe_handoff_owed(&[call.clone(), result.clone()]));
        // Trailing side-question markers are ignored.
        assert!(probe_handoff_owed(&[
            call.clone(),
            result.clone(),
            side_marker("side-question")
        ]));
        // A later neutral sibling result (a job ack) does not discharge it.
        let owner = assistant_with_calls(
            "pd-and-job",
            "toolUse",
            &[
                ("pd", "probe_done", json!({"assessment": {}})),
                ("job1", "research", json!({})),
            ],
        );
        let job_ack = result_for(
            "job-result",
            "job1",
            "research",
            json!({"dispatched": true}),
            false,
        );
        assert!(probe_handoff_owed(&[owner, result.clone(), job_ack]));
        // A later learner answer to a sibling question discharges it.
        let owner = assistant_with_calls(
            "pd-and-sibling",
            "toolUse",
            &[
                ("pd", "probe_done", json!({"assessment": {}})),
                ("sibling", "probe", probe_args()),
            ],
        );
        let later_answer = answer_result("late-answer", "sibling", "probe");
        assert!(!probe_handoff_owed(&[owner, result.clone(), later_answer]));
        // Already delivered: the handoff marker ends the tail.
        let delivered = json!({
            "id": "steer_probe_c1", "role": "custom", "customType": "probe-handoff",
            "content": "handoff", "display": true, "details": {}, "timestamp": 3
        });
        assert!(!probe_handoff_owed(&[
            call.clone(),
            result.clone(),
            delivered
        ]));
        // An old closing turn after the conclusion discharges it.
        let closing = json!({"id": "old-closing", "role": "assistant", "content": [{"type": "text", "text": "done"}], "timestamp": 3});
        assert!(!probe_handoff_owed(&[
            call.clone(),
            result.clone(),
            closing
        ]));
        // Refused / errored / unmatched probe_done results grant nothing.
        let refused = result_for("pd-result", "pd", "probe_done", json!({"ok": false}), false);
        assert!(!probe_handoff_owed(&[call.clone(), refused]));
        let errored = result_for("pd-result", "pd", "probe_done", json!({"ok": true}), true);
        assert!(!probe_handoff_owed(&[call.clone(), errored]));
        let unmatched = result_for(
            "pd-result",
            "other",
            "probe_done",
            json!({"ok": true}),
            false,
        );
        assert!(!probe_handoff_owed(&[call.clone(), unmatched]));
        // Bare call, no result: nothing owed.
        assert!(!probe_handoff_owed(&[call]));
        assert!(!probe_handoff_owed(&[]));
    }

    // parity: learnharness/tests/malformed-question-recovery.test.ts:63-78,135-157
    // + plugin-question-projection.test.ts:104-120 (nativeInputCause cases)
    #[test]
    fn native_input_cause_classifies_inputs() {
        use NativeInputCause::*;
        let user = json!({"id": "u1", "role": "user", "content": "hello", "timestamp": 1});
        assert_eq!(native_input_cause(&user, &[]), Learner);
        let automatic = json!({"id": "s1", "role": "custom", "customType": "subagent-steer", "content": "job done", "timestamp": 1});
        assert_eq!(native_input_cause(&automatic, &[]), Automatic);
        let told = json!({"id": "s2", "role": "custom", "customType": "side-question-told", "content": "", "timestamp": 1});
        assert_eq!(native_input_cause(&told, &[]), Neutral);
        let unknown = json!({"id": "s3", "role": "custom", "customType": "mystery", "content": "", "timestamp": 1});
        assert_eq!(native_input_cause(&unknown, &[]), Unrecognizable);

        // A well-formed builtin answer to a unique recorded call is the
        // learner's; a dismissed or shapeless result is not.
        let owner = assistant_with_calls("a1", "toolUse", &[("q1", "quiz", probe_args())]);
        let answer = answer_result("r1", "q1", "quiz");
        assert_eq!(
            native_input_cause(&answer, std::slice::from_ref(&owner)),
            Learner
        );
        let mut dismissed = answer.clone();
        dismissed["details"] = json!({"kind": "quiz", "questionText": "Q?", "dontKnow": false, "answers": [], "answeredAt": "2026-11-02T12:00:00.000Z", "dismissed": true});
        assert_eq!(
            native_input_cause(&dismissed, std::slice::from_ref(&owner)),
            Neutral
        );
        let mut shapeless = answer.clone();
        shapeless["details"] = json!({"kind": "quiz"});
        assert_eq!(
            native_input_cause(&shapeless, std::slice::from_ref(&owner)),
            Unrecognizable
        );
        // Two recorded calls sharing the id: no unique owner, no learner.
        let dup_owner = assistant_with_calls(
            "a2",
            "toolUse",
            &[("q1", "quiz", probe_args()), ("q1", "quiz", probe_args())],
        );
        assert_eq!(native_input_cause(&answer, &[dup_owner]), Unrecognizable);

        // A questionRecovery error result is the learner's only when it
        // answers a MALFORMED call of the newest assistant.
        let partial = json!({"question": "What follows from $\\frac"});
        let bad_owner = assistant_with_calls("bad-a", "toolUse", &[("bad", "quiz", partial)]);
        let recovery = result_for(
            "rec1",
            "bad",
            "quiz",
            json!({"questionRecovery": true}),
            true,
        );
        assert_eq!(
            native_input_cause(&recovery, std::slice::from_ref(&bad_owner)),
            Learner
        );
        let wrong_tool = result_for(
            "rec2",
            "bad",
            "explain",
            json!({"questionRecovery": true}),
            true,
        );
        assert_eq!(
            native_input_cause(&wrong_tool, std::slice::from_ref(&bad_owner)),
            Unrecognizable
        );
        // A well-formed call is answerable, not malformed: no recovery cause.
        let good_owner =
            assistant_with_calls("good-a", "toolUse", &[("good", "quiz", probe_args())]);
        let recovery_good = result_for(
            "rec3",
            "good",
            "quiz",
            json!({"questionRecovery": true}),
            true,
        );
        assert_eq!(
            native_input_cause(&recovery_good, std::slice::from_ref(&good_owner)),
            Unrecognizable
        );
    }

    // parity: learnharness/tests/plugin-question-projection.test.ts:13-36,104-120
    #[test]
    fn native_input_cause_reads_plugin_answers() {
        use NativeInputCause::*;
        let occurrence = json!({
            "messageId": "pose", "contentIndex": 1, "toolCallId": "call_0", "toolName": "old_plugin_name"
        });
        let snapshot = json!({
            "protocolVersion": 1, "pluginId": "fixture", "typeId": "code",
            "label": "Code question", "variant": "probe", "questionId": "question-pose",
            "occurrence": occurrence, "contractVersion": 1,
            "input": {"question": "Write a value.\n", "payload": {"privateReference": "P"}},
            "questionSchema": {"type": "object"},
            "answerSchema": {"anyOf": [{"type": "string"}]},
            "showThinking": true, "requiresAnswerRefinement": false
        });
        let pose = json!({
            "id": "pose", "role": "assistant", "stopReason": "toolUse", "timestamp": 1,
            "content": [
                {"type": "thinking", "thinking": "reasoning", "thinkingSignature": "sig"},
                {"type": "toolCall", "id": "call_0", "name": "old_plugin_name", "arguments": {"question": "RAW"}}
            ],
            "lhQuestions": {"1": snapshot}
        });
        let calls = plugin_question_calls_of(std::slice::from_ref(&pose));
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].status, PluginQuestionCallStatus::Answerable);
        assert!(calls[0].snapshot.is_some());

        let answer = json!({
            "id": "answer-pose", "role": "toolResult", "toolCallId": "call_0",
            "toolName": "old_plugin_name", "content": [{"type": "text", "text": "x"}],
            "details": {
                "kind": "plugin-question", "questionId": "question-pose",
                "pluginId": "fixture", "typeId": "code", "contractVersion": 1,
                "answer": false, "thinking": "", "answeredAt": "2026-11-02T12:00:00Z"
            },
            "lhQuestionOccurrence": occurrence, "isError": false, "timestamp": 2
        });
        assert_eq!(
            native_input_cause(&answer, std::slice::from_ref(&pose)),
            Learner
        );
        assert!(plugin_question_calls_of(&[pose.clone(), answer.clone()]).is_empty());
        // Without the exact occurrence binding the answer grants nothing.
        let mut unbound = answer.clone();
        unbound
            .as_object_mut()
            .unwrap()
            .remove("lhQuestionOccurrence");
        assert_eq!(
            native_input_cause(&unbound, std::slice::from_ref(&pose)),
            Unrecognizable
        );
        // A plugin cancellation is neutral, never the learner's answer.
        let cancelled = json!({
            "id": "cancel-pose", "role": "toolResult", "toolCallId": "call_0",
            "toolName": "old_plugin_name", "content": [{"type": "text", "text": "dismissed"}],
            "details": {
                "kind": "plugin-question-cancelled", "occurrence": occurrence,
                "reason": "dismissed", "questionId": "question-pose"
            },
            "isError": false, "timestamp": 3
        });
        assert_eq!(
            native_input_cause(&cancelled, std::slice::from_ref(&pose)),
            NativeInputCause::Neutral
        );
    }

    // parity: learnharness/src/core/native-messages.ts:863-882 questionCallsOf
    #[test]
    fn question_calls_of_reads_only_the_newest_assistant() {
        use QuestionCallStatus::*;
        let partial = json!({"question": "unfinished"});
        let older = assistant_with_calls("old", "toolUse", &[("old-q", "quiz", probe_args())]);
        let newest = assistant_with_calls("new", "toolUse", &[("new-q", "quiz", partial.clone())]);
        let calls = question_calls_of(&[older, newest]);
        assert_eq!(calls.len(), 1, "older calls are never revived");
        assert_eq!(calls[0].tool_call_id, "new-q");
        assert_eq!(calls[0].status, Malformed);
        assert_eq!(calls[0].message_id, "new");
        assert_eq!(calls[0].content_index, 0);

        let good = assistant_with_calls("a1", "toolUse", &[("q1", "probe", probe_args())]);
        let calls = question_calls_of(std::slice::from_ref(&good));
        assert_eq!(calls[0].status, Answerable);
        // Answered calls drop out; failed/pending/length generations
        // classify without invoking the display parse's verdict.
        let answered = answer_result("r1", "q1", "probe");
        assert!(question_calls_of(&[good.clone(), answered]).is_empty());
        let failed = assistant_with_calls("a2", "error", &[("q2", "quiz", probe_args())]);
        assert_eq!(question_calls_of(&[failed])[0].status, Failed);
        let streaming = assistant_with_calls("a3", "pending", &[("q3", "quiz", partial.clone())]);
        assert_eq!(question_calls_of(&[streaming])[0].status, Streaming);
        let length = assistant_with_calls("a4", "length", &[("q4", "quiz", probe_args())]);
        assert_eq!(question_calls_of(&[length])[0].status, Malformed);
        assert!(question_calls_of(&[]).is_empty());
    }
}
