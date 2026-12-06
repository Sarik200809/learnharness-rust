//! Wire types for the Pi sidecar protocol.
//!
//! Transport: newline-delimited JSON over the sidecar's stdin/stdout, both
//! directions. Mirrors `sidecar/pi-host/src/main.mjs`; change both together and
//! bump [`PROTOCOL_VERSION`].
//!
//! Pi messages (`AgentMessage`, `AgentEvent`, tool-result content) stay
//! `serde_json::Value`: they are Pi's types, stored verbatim in chat records,
//! and must round-trip without loss.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PROTOCOL_VERSION: u32 = 1;

// ─── envelopes ────────────────────────────────────────────────────────────

/// One line on the wire. A request has `id` + `method`; a response has `id`
/// + `result`/`error`; a notification has `method` and no `id`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Envelope {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcError {
    pub message: String,
}

// ─── host → sidecar methods ───────────────────────────────────────────────

pub mod method {
    pub const HELLO: &str = "hello";
    pub const ENV_SET: &str = "env.set";
    pub const MODELS_LIST: &str = "models.list";
    pub const AGENT_RUN: &str = "agent.run";
    pub const AGENT_ABORT: &str = "agent.abort";
    pub const AGENT_STEER: &str = "agent.steer";
    // sidecar → host
    pub const TOOL_EXECUTE: &str = "tool.execute";
    pub const HOOK_FINISH_TURN: &str = "hook.finishTurn";
    pub const HOOK_CONVERT_TO_LLM: &str = "hook.convertToLlm";
    pub const AGENT_EVENT: &str = "agent.event";
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelloResult {
    pub protocol_version: u32,
    pub pi_ai_version: String,
    pub node: String,
}

/// A scripted fake-provider run (Pi's faux provider). Each step is one
/// assistant response; `content` holds Pi content blocks
/// (`{"type":"text","text":..}`, `{"type":"toolCall","id":..,"name":..,"arguments":{..}}`,
/// `{"type":"thinking","thinking":..}`).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FauxScript {
    pub steps: Vec<FauxStep>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FauxStep {
    pub content: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModelSpec {
    pub provider: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    /// Only for `provider == "faux"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub faux: Option<FauxScript>,
}

/// A tool Pi may call. `parameters` is a JSON Schema object.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDecl {
    pub name: String,
    pub label: String,
    pub description: String,
    pub parameters: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_mode: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Hooks {
    /// When true the sidecar calls `hook.finishTurn` after every assistant turn.
    pub finish_turn: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRunParams {
    pub run_id: String,
    pub model: ModelSpec,
    pub system_prompt: String,
    pub tools: Vec<ToolDecl>,
    /// Prior history (Pi `AgentMessage`s, app metadata allowed: the
    /// `hook.convertToLlm` callback strips it before each model call).
    pub messages: Vec<Value>,
    /// New input messages. `None` = `agent.continue()` from `messages`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<Vec<Value>>,
    #[serde(default)]
    pub hooks: Hooks,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_execution: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRunResult {
    /// The agent's full transcript after the run, minus system messages.
    pub messages: Vec<Value>,
    #[serde(default)]
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub provider: String,
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub api: Option<String>,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub input: Vec<String>,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub max_tokens: Option<u64>,
    #[serde(default)]
    pub thinking_levels: Vec<String>,
    #[serde(default)]
    pub key_present: bool,
}

// ─── sidecar → host callbacks ─────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolExecuteParams {
    pub run_id: String,
    pub tool_call_id: String,
    pub tool_name: String,
    pub args: Value,
}

/// Pi `AgentToolResult`.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ToolResult {
    pub content: Vec<Value>,
    #[serde(default)]
    pub details: Value,
    #[serde(default)]
    pub is_error: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminate: Option<bool>,
}

impl ToolResult {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content: vec![serde_json::json!({"type": "text", "text": text.into()})],
            ..Default::default()
        }
    }
    pub fn error(text: impl Into<String>, details: Value) -> Self {
        Self {
            content: vec![serde_json::json!({"type": "text", "text": text.into()})],
            details,
            is_error: true,
            terminate: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FinishTurnParams {
    pub run_id: String,
    pub message: Value,
    pub tool_results: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FinishTurnResult {
    /// `"end"` stops the run; `"continue"` forces one more request; `None` = default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConvertToLlmParams {
    pub run_id: String,
    pub messages: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConvertToLlmResult {
    pub messages: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentEventParams {
    pub run_id: String,
    /// Pi `AgentEvent`; `message_update` is slimmed to `{type, message, delta}`.
    pub event: Value,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_params_use_camel_case() {
        let p = AgentRunParams {
            run_id: "r".into(),
            model: ModelSpec { provider: "faux".into(), id: "faux".into(), thinking_level: None, faux: None },
            system_prompt: "s".into(),
            tools: vec![],
            messages: vec![],
            prompt: None,
            hooks: Hooks { finish_turn: true },
            tool_execution: None,
            session_id: None,
        };
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["runId"], "r");
        assert_eq!(v["systemPrompt"], "s");
        assert_eq!(v["hooks"]["finishTurn"], true);
        assert!(v.get("prompt").is_none());
    }

    #[test]
    fn tool_result_text() {
        let r = ToolResult::text("hi");
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["content"][0]["text"], "hi");
        assert_eq!(v["isError"], false);
    }
}
