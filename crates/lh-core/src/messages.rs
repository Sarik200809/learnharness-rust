//! Helpers over stored Pi messages (`LhMessage` = Pi `AgentMessage` + `id`).
//! TS: `src/core/native-messages.ts`.

use serde_json::{json, Value};

use crate::plugin_questions::{
    plugin_question_answer_reads, plugin_question_result_matches,
    read_plugin_question_cancellation, read_plugin_question_message_annotation,
    PluginQuestionAnnotationRead, PluginQuestionOccurrence, PluginQuestionSnapshot,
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
