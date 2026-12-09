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
    /// When true the sidecar heals every tool call's arguments before Pi
    /// validates them, at Pi's synchronous `prepareArguments` seam, with the
    /// sidecar's local mirror of `lh_agent::heal` (spec 02 §2.5, D10). The
    /// seam cannot await a host round-trip in Pi 1.7, so no
    /// `hook.prepareArguments` callback exists.
    #[serde(default)]
    pub prepare_arguments: bool,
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
    /// Worker-request admission limit for this run (spec 03 §4.2, D2a):
    /// `workerConcurrency` on the wire. `None` leaves the sidecar pool at
    /// its current limit (process default 8); `Some` re-limits the shared
    /// FIFO pool (increase drains, decrease never cancels admitted work).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_concurrency: Option<u32>,
    /// Compaction and other non-worker runs set this (`bypassWorkerAdmission`)
    /// so their model requests never queue behind the worker pool (TS:
    /// `bypassWorkerRequestAdmission` in `subagents/pi-run.ts:85`).
    #[serde(default)]
    pub bypass_worker_admission: bool,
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
    /// Pi catalog rates verbatim (`model.cost`), USD per 1M tokens.
    /// Absent when the sidecar omits it (older sidecars).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<ModelCost>,
}

/// Pi `Model.cost` rates (USD per 1M tokens), mirrored field-for-field
/// from pi-ai's model schema (`ModelCostSchema`): base rates plus
/// optional tiered rates and an optional image-output rate.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCost {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_output: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tiers: Option<Vec<ModelCostTier>>,
}

/// One Pi cost tier: applies when the call's tier-token count
/// (input + cacheRead + cacheWrite) is strictly above
/// `inputTokensAbove` (pi-ai `calculateCost`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCostTier {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub input_tokens_above: f64,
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
            model: ModelSpec {
                provider: "faux".into(),
                id: "faux".into(),
                thinking_level: None,
                faux: None,
            },
            system_prompt: "s".into(),
            tools: vec![],
            messages: vec![],
            prompt: None,
            hooks: Hooks {
                finish_turn: true,
                prepare_arguments: true,
            },
            tool_execution: None,
            session_id: None,
            worker_concurrency: Some(3),
            bypass_worker_admission: true,
        };
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["runId"], "r");
        assert_eq!(v["systemPrompt"], "s");
        assert_eq!(v["hooks"]["finishTurn"], true);
        assert_eq!(v["hooks"]["prepareArguments"], true);
        assert!(v.get("prompt").is_none());
        // D2a admission fields (fixed contract for lh-server, spec 03 §4.2).
        assert_eq!(v["workerConcurrency"], 3);
        assert_eq!(v["bypassWorkerAdmission"], true);
        // Older hosts that never set prepareArguments deserialize as false.
        let old: Hooks = serde_json::from_str(r#"{"finishTurn":true}"#).unwrap();
        assert!(!old.prepare_arguments);
        // Pre-D2a payloads (no admission fields): concurrency stays unset
        // (sidecar keeps its pool limit) and bypass reads false.
        let legacy: AgentRunParams = serde_json::from_str(
            r#"{"runId":"r","model":{"provider":"faux","id":"faux"},"systemPrompt":"s","tools":[],"messages":[]}"#,
        )
        .unwrap();
        assert_eq!(legacy.worker_concurrency, None);
        assert!(!legacy.bypass_worker_admission);
        // An unset limit is omitted on the wire; bypass always serializes.
        let bare = AgentRunParams {
            worker_concurrency: None,
            bypass_worker_admission: false,
            ..p.clone()
        };
        let v = serde_json::to_value(&bare).unwrap();
        assert!(v.get("workerConcurrency").is_none());
        assert_eq!(v["bypassWorkerAdmission"], false);
    }

    #[test]
    fn model_info_cost_round_trips_pi_shape() {
        // Pi `model.cost` verbatim (sidecar models.list): base rates,
        // imageOutput, and one tier. Older payloads without cost read None.
        let info: ModelInfo = serde_json::from_str(
            r#"{"provider":"openrouter","id":"openai/gpt-6.1-sol","name":"GPT-6.1 Sol","api":"openai-completions","reasoning":true,"input":["text"],"contextWindow":1047576,"maxTokens":128000,"thinkingLevels":["off","medium"],"keyPresent":true,"cost":{"input":2,"output":10,"cacheRead":0.1,"cacheWrite":2.5,"tiers":[{"input":4,"output":15,"cacheRead":0.2,"cacheWrite":5,"inputTokensAbove":272000}]}}"#,
        )
        .unwrap();
        let cost = info.cost.clone().expect("cost");
        assert_eq!(cost.input, 2.0);
        assert_eq!(cost.cache_read, 0.1);
        assert_eq!(cost.image_output, None);
        let tier = &cost.tiers.clone().expect("tiers")[0];
        assert_eq!(tier.input_tokens_above, 272_000.0);
        assert_eq!(tier.cache_write, 5.0);

        let v = serde_json::to_value(&info).unwrap();
        assert_eq!(
            v["cost"]["tiers"][0]["inputTokensAbove"].as_f64(),
            Some(272_000.0)
        );
        assert!(v["cost"].get("imageOutput").is_none());

        let bare: ModelInfo =
            serde_json::from_str(r#"{"provider":"x","id":"y","keyPresent":false}"#).unwrap();
        assert_eq!(bare.cost, None);
    }

    #[test]
    fn tool_result_text() {
        let r = ToolResult::text("hi");
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["content"][0]["text"], "hi");
        assert_eq!(v["isError"], false);
    }
}
