//! Helpers over stored Pi messages (`LhMessage` = Pi `AgentMessage` + `id`).
//! TS: `src/core/native-messages.ts`.

use serde_json::{json, Value};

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
        .map(|c| c.iter().filter(|b| b.get("type").and_then(Value::as_str) == Some("toolCall")).collect())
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
        .filter(|c| c.get("id").and_then(Value::as_str).is_some_and(|id| !answered.contains(id)))
        .cloned()
        .collect()
}
