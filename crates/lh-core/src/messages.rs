//! Helpers over stored Pi messages (`LhMessage` = Pi `AgentMessage` + `id`).
//! TS: `src/core/native-messages.ts`.

use serde_json::{json, Value};

use crate::plugin_questions::read_plugin_question_cancellation;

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
}
