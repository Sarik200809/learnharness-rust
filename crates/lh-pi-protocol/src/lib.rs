//! Wire types for the Pi sidecar protocol.
//!
//! Transport: newline-delimited JSON over the sidecar's stdin/stdout, both
//! directions. Mirrors `sidecar/pi-host/src/main.mjs`; change both together and
//! bump [`PROTOCOL_VERSION`].
//!
//! Pi messages (`AgentMessage`, `AgentEvent`, tool-result content) stay
//! `serde_json::Value`: they are Pi's types, stored verbatim in chat records,
//! and must round-trip without loss.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PROTOCOL_VERSION: u32 = 1;

/// DD-2 (spec/spikes/subscription-cycle.md §5): the transient wire
/// annotation the sidecar stamps on `message_end` notifications of
/// subscription runs (S2a chatgpt leg), replacing TS's in-process
/// `WeakSet` identity (`usageWasAdmitted`,
/// learnharness/src/agent/subscription-request-cycle.ts:7-12) which
/// cannot cross the JSON seam. Stamped sidecar-side on a copy (the
/// objects Pi holds, and the returned transcript, never carry it);
/// stripped at Rust ingestion by the S2c consumers and never
/// persisted. Absent annotation ⇒ admitted (BYOK paths stamp
/// nothing, so their wire bytes are unchanged).
pub const LH_USAGE_ADMITTED_ANNOTATION: &str = "lhUsageAdmitted";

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
    /// S3a substrate wire: drop every unconsumed steering message queued
    /// for one live run (TS `agent.clearSteeringQueue()`,
    /// learnharness/src/server/jobs.ts:395,663 — Pi's steering queue only;
    /// follow-ups are untouched, exactly as TS). Host → sidecar request.
    pub const AGENT_CLEAR_STEERING_QUEUE: &str = "agent.clearSteeringQueue";
    // sidecar → host
    pub const TOOL_EXECUTE: &str = "tool.execute";
    pub const HOOK_FINISH_TURN: &str = "hook.finishTurn";
    pub const HOOK_CONVERT_TO_LLM: &str = "hook.convertToLlm";
    pub const HOOK_CONTEXT_UPDATES: &str = "hook.contextUpdates";
    pub const HOOK_VALIDATE_CONTEXT: &str = "hook.validateContext";
    /// Subscription-cycle durable-effect callbacks (S2a substrate,
    /// spike DD-1): the sidecar-resident cycle awaits commitStaged
    /// before the gated fetch dispatches, and restoreAutomatic from
    /// `finishNativeCycle`. Rust consumers land in S2c; the
    /// lh-pi-client trait defaults are no-ops until then.
    pub const HOOK_COMMIT_STAGED: &str = "hook.commitStaged";
    pub const HOOK_RESTORE_AUTOMATIC: &str = "hook.restoreAutomatic";
    pub const AGENT_EVENT: &str = "agent.event";
    /// S3a substrate wire: a subscription connection changed (sidecar
    /// bridge `onChange` fired). TS `onSubscriptionChange`
    /// (subscription-connections.ts:20-23; listener jobs.ts:656-671) is
    /// a no-argument synchronous in-process callback with no debounce,
    /// so this is a no-id notification with empty params, forwarded
    /// synchronously by the sidecar. The host re-reads connection state
    /// itself when it handles the notification.
    pub const SUBSCRIPTION_CHANGE: &str = "subscription.change";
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
    /// Only for `provider == "custom"`: the resolved custom-endpoint spec the
    /// sidecar syncs into its model collection before resolving the engine
    /// (TS `installCustomProviderSource` sync, `server/custom-provider.ts:36-54`).
    /// Carries the key SOURCE decision (`api_key_env`/`keyless`), never the
    /// key value — the sidecar resolves the key from its own environment,
    /// which the host keeps in sync (`env.set`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_provider: Option<CustomProviderSpec>,
}

/// The custom OpenAI-compatible endpoint spec, host → sidecar. Mirrors the
/// resolved snapshot of TS `buildOpenAiCompatibleProvider`
/// (`server/custom-provider.ts:91-111`): TS captures the resolved key in the
/// provider closure; here the key is never carried — `api_key_env` names the
/// sidecar environment variable the auth resolver reads (always
/// `CUSTOM_OPENAI_API_KEY`), and `keyless` selects the placeholder key.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomProviderSpec {
    /// Normalized base URL (TS `normalizeBaseUrl` output).
    pub base_url: String,
    #[serde(default)]
    pub models: Vec<CustomModelWire>,
    #[serde(default)]
    pub overrides: BTreeMap<String, CustomOverrideWire>,
    /// Always `"CUSTOM_OPENAI_API_KEY"` (TS `CUSTOM_PROVIDER.envVar`).
    pub api_key_env: String,
    #[serde(default)]
    pub keyless: bool,
}

/// One custom model on the wire. TS: `CustomModel` (`core/settings.ts:242-253`)
/// as mapped by `toPiModel` (`server/custom-provider.ts:65-88`); absent
/// `image`/`reasoning` read false sidecar-side, absent limits fall back to
/// the TS defaults (8192/4096) there.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomModelWire {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
}

/// One user pin on the wire. TS: `CustomModelOverride`
/// (`core/settings.ts:260-264`); a present field beats the model's own value.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomOverrideWire {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
}

/// `models.list` params. `custom_provider_synced` distinguishes "sync the
/// custom provider to exactly this state" (spec present → install, absent →
/// delete — TS `piModels()` sync on every catalog access) from "leave the
/// sidecar's custom provider alone" (older callers).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_provider: Option<CustomProviderSpec>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub custom_provider_synced: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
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
    /// When true the sidecar calls `hook.contextUpdates` from Pi's
    /// `prepareNextTurnWithContext` seam (TS `contextUpdates`,
    /// teacher-agent.ts:403-407) so the host can append fresh
    /// side-question entries before internal model calls. Each call
    /// returns only the NEW entries for Pi to append.
    #[serde(default)]
    pub context_updates: bool,
    /// When true the sidecar calls `hook.validateContext` from Pi's
    /// `prepareRequest` seam (TS `validateContext`,
    /// teacher-agent.ts:410-429, chat-handler.ts:698-713) before every
    /// model request, including the first. A host `{error}` result
    /// throws through Pi's normal failed-response lifecycle.
    #[serde(default)]
    pub validate_context: bool,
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
    /// Request-purpose classification (S1 seam, brief §4): TS threads
    /// a shared `purpose.background` through the teacher agent and the
    /// subscription cycle (`teacher-agent.ts:407-422`,
    /// `subscription-request-cycle.ts:69-82`), flipped to `true` by
    /// unseen automatic input and back by learner input. `true` marks
    /// this run's requests background for the S2 subscription streams'
    /// consent gate. Additive and default-off: absent on the wire
    /// unless set, so BYOK wire behavior is byte-identical to
    /// pre-S1 payloads, and pre-S1 payloads (no field) read `false`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub background: bool,
}

/// `agent.clearSteeringQueue` params (S3a): the live run whose Pi
/// steering queue is dropped. Unconsumed messages only — Pi's queue
/// holds nothing already injected, so clearing it can never remove a
/// delivered steer (TS jobs.ts:395,663 clear exactly this queue).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClearSteeringQueueParams {
    pub run_id: String,
}

/// `agent.clearSteeringQueue` result: `ok` is false when no live run
/// with that id exists sidecar-side (mirrors `agent.steer`/`agent.abort`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClearSteeringQueueResult {
    pub ok: bool,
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
    /// Pi `model.inputLimits` verbatim (the image-resize envelope the
    /// submission admission reads). Absent when the sidecar omits it
    /// (older sidecars, models without limits).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_limits: Option<ModelInputLimits>,
}

/// Pi `Model.inputLimits` (images leg): TS reads
/// `model.inputLimits?.images?.resize` for submission admission
/// (`server/submission-images.ts:13,31`). Fields are optional at every
/// level — Pi models may carry partial limits, and unknown sibling
/// fields (`maxRequestBytes`, `maxPerMessage`, …) are ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInputLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<ModelImageLimits>,
}

/// The `images` leg of `inputLimits`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelImageLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resize: Option<ModelImageResize>,
}

/// `inputLimits.images.resize`: the model image envelope. TS:
/// `ModelImageResizeOptions` (`agent/image-processing/types.ts`) —
/// `maxWidth`/`maxHeight`/`maxBytes`/`jpegQuality`, each optional and
/// filled from the resize-core defaults when absent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelImageResize {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_height: Option<u32>,
    /// Base64 payload cap (TS `maxBytes`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jpeg_quality: Option<u8>,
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

/// `hook.contextUpdates` params: Pi's live `context.messages` at the
/// preparation boundary (internal calls only; the first call is
/// host-injected — see `lh-server::turn`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUpdatesParams {
    pub run_id: String,
    pub messages: Vec<Value>,
}

/// `hook.contextUpdates` result: the newly appended entries only
/// (TS `contextUpdates` returns `asAgentMessages(updates)`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ContextUpdatesResult {
    #[serde(default)]
    pub messages: Vec<Value>,
}

/// `hook.validateContext` params: Pi's assembled
/// `request.context.messages` for the upcoming request.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidateContextParams {
    pub run_id: String,
    pub messages: Vec<Value>,
}

/// `hook.validateContext` result: `{}` admits the request; `{error}`
/// refuses it (the sidecar throws `Error(error)` through Pi).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ValidateContextResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `hook.commitStaged` params: the merged durable prefix
/// (prior history + this run's prompt appends) the cycle commits
/// synchronously-before-visibility at dispatch. TS:
/// `commitStaged` wired to `saveMessages` + `noteSteersDurable`
/// (chat-handler.ts:684-688). An `Err` reply refuses dispatch
/// (the cycle's beforeDispatch throws → noDispatch).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitStagedParams {
    pub run_id: String,
    pub messages: Vec<Value>,
}

/// `hook.restoreAutomatic` params: automatic ids withheld from the
/// retained record, and the retained ids that stayed. TS:
/// `restoreAutomatic(automaticIds, retainedIds)` wired to the wake
/// registry (chat-handler.ts:689 +
/// `restoreUncommittedAutomatic`). Installed before the cycle's
/// admission promise resolves false.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreAutomaticParams {
    pub run_id: String,
    pub automatic_ids: Vec<String>,
    pub retained_ids: Vec<String>,
}

/// `subscription.change` notification params (S3a): deliberately
/// empty — TS listeners take no payload (`() => void`,
/// subscription-connections.ts:20) and re-read bridge state
/// synchronously. The host does the same against its consent reads.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionChangeParams {}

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
                custom_provider: None,
            },
            system_prompt: "s".into(),
            tools: vec![],
            messages: vec![],
            prompt: None,
            hooks: Hooks {
                finish_turn: true,
                prepare_arguments: true,
                context_updates: true,
                validate_context: true,
            },
            tool_execution: None,
            session_id: None,
            worker_concurrency: Some(3),
            bypass_worker_admission: true,
            background: false,
        };
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["runId"], "r");
        assert_eq!(v["systemPrompt"], "s");
        assert_eq!(v["hooks"]["finishTurn"], true);
        assert_eq!(v["hooks"]["prepareArguments"], true);
        assert_eq!(v["hooks"]["contextUpdates"], true);
        assert_eq!(v["hooks"]["validateContext"], true);
        assert!(v.get("prompt").is_none());
        // D2a admission fields (fixed contract for lh-server, spec 03 §4.2).
        assert_eq!(v["workerConcurrency"], 3);
        assert_eq!(v["bypassWorkerAdmission"], true);
        // Older hosts that never set prepareArguments deserialize as false.
        let old: Hooks = serde_json::from_str(r#"{"finishTurn":true}"#).unwrap();
        assert!(!old.prepare_arguments);
        assert!(!old.context_updates);
        assert!(!old.validate_context);
        // The side-chat delivery hook shapes ride the wire verbatim.
        let cu: ContextUpdatesResult =
            serde_json::from_str(r#"{"messages":[{"id":"exchange_1"}]}"#).unwrap();
        assert_eq!(cu.messages[0]["id"], "exchange_1");
        let refused: ValidateContextResult =
            serde_json::from_str(r#"{"error":"too big"}"#).unwrap();
        assert_eq!(refused.error.as_deref(), Some("too big"));
        let admitted: ValidateContextResult = serde_json::from_str("{}").unwrap();
        assert_eq!(admitted.error, None);
        assert!(serde_json::to_value(&admitted)
            .unwrap()
            .get("error")
            .is_none());
        // Pre-D2a payloads (no admission fields): concurrency stays unset
        // (sidecar keeps its pool limit) and bypass reads false.
        let legacy: AgentRunParams = serde_json::from_str(
            r#"{"runId":"r","model":{"provider":"faux","id":"faux"},"systemPrompt":"s","tools":[],"messages":[]}"#,
        )
        .unwrap();
        assert_eq!(legacy.worker_concurrency, None);
        assert!(!legacy.bypass_worker_admission);
        // Pre-S1 payloads (no background field) read foreground.
        assert!(!legacy.background);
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

    // parity: learnharness/src/server/submission-images.ts:13,31 — the
    // resize envelope rides models.list verbatim; absent stays absent,
    // unknown sibling fields (maxRequestBytes, maxPerMessage) are ignored.
    #[test]
    fn model_info_input_limits_round_trips_pi_shape() {
        let info: ModelInfo = serde_json::from_str(
            r#"{"provider":"openrouter","id":"m1","input":["text","image"],"inputLimits":{"maxRequestBytes":20000000,"images":{"maxPerRequest":10,"resize":{"maxWidth":1600,"maxHeight":1700,"maxBytes":2000000,"jpegQuality":85}}}}"#,
        )
        .unwrap();
        let resize = info
            .input_limits
            .as_ref()
            .and_then(|l| l.images.as_ref())
            .and_then(|i| i.resize.as_ref())
            .expect("resize envelope");
        assert_eq!(resize.max_width, Some(1600));
        assert_eq!(resize.max_height, Some(1700));
        assert_eq!(resize.max_bytes, Some(2_000_000));
        assert_eq!(resize.jpeg_quality, Some(85));
        let v = serde_json::to_value(&info).unwrap();
        assert_eq!(v["inputLimits"]["images"]["resize"]["maxWidth"], 1600);
        assert_eq!(v["inputLimits"]["images"]["resize"]["jpegQuality"], 85);

        // Partial envelopes: jpegQuality (and whole legs) may be absent.
        let partial: ModelInfo = serde_json::from_str(
            r#"{"provider":"x","id":"y","inputLimits":{"images":{"resize":{"maxWidth":20}}}}"#,
        )
        .unwrap();
        let resize = partial
            .input_limits
            .clone()
            .unwrap()
            .images
            .unwrap()
            .resize
            .unwrap();
        assert_eq!(resize.max_width, Some(20));
        assert_eq!(resize.jpeg_quality, None);
        let v = serde_json::to_value(&partial).unwrap();
        assert!(v["inputLimits"]["images"]["resize"]
            .get("jpegQuality")
            .is_none());

        // Older payloads without inputLimits read None and omit the key.
        let bare: ModelInfo =
            serde_json::from_str(r#"{"provider":"x","id":"y","keyPresent":false}"#).unwrap();
        assert_eq!(bare.input_limits, None);
        assert!(serde_json::to_value(&bare)
            .unwrap()
            .get("inputLimits")
            .is_none());
    }

    // parity: learnharness/src/server/custom-provider.ts:36-111 — the custom
    // spec rides the wire without a key value; absent stays absent.
    #[test]
    fn custom_provider_spec_wire_shape() {
        let mut overrides = BTreeMap::new();
        overrides.insert(
            "m1".to_string(),
            CustomOverrideWire {
                reasoning: Some(false),
                context: Some(32768),
                max_tokens: None,
            },
        );
        let spec = CustomProviderSpec {
            base_url: "http://127.0.0.1:11434/v1".into(),
            models: vec![CustomModelWire {
                id: "m1".into(),
                image: Some(true),
                reasoning: None,
                context: Some(128000),
                max_tokens: None,
            }],
            overrides,
            api_key_env: "CUSTOM_OPENAI_API_KEY".into(),
            keyless: false,
        };
        let model = ModelSpec {
            provider: "custom".into(),
            id: "m1".into(),
            thinking_level: None,
            faux: None,
            custom_provider: Some(spec.clone()),
        };
        let v = serde_json::to_value(&model).unwrap();
        assert_eq!(v["customProvider"]["baseUrl"], "http://127.0.0.1:11434/v1");
        assert_eq!(v["customProvider"]["apiKeyEnv"], "CUSTOM_OPENAI_API_KEY");
        assert_eq!(v["customProvider"]["keyless"], false);
        assert_eq!(v["customProvider"]["models"][0]["image"], true);
        assert!(v["customProvider"]["models"][0].get("reasoning").is_none());
        assert_eq!(v["customProvider"]["models"][0]["context"], 128000);
        assert!(v["customProvider"]["models"][0].get("maxTokens").is_none());
        assert_eq!(v["customProvider"]["overrides"]["m1"]["reasoning"], false);
        assert_eq!(v["customProvider"]["overrides"]["m1"]["context"], 32768);
        assert!(v["customProvider"]["overrides"]["m1"]
            .get("maxTokens")
            .is_none());
        // Round-trips, and the key value appears nowhere in the payload.
        let back: ModelSpec = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(back.custom_provider, Some(spec));
        assert!(!v.to_string().contains("apiKey\""));

        // Absent custom_provider is omitted entirely (pre-custom payloads).
        let bare = ModelSpec {
            custom_provider: None,
            ..model.clone()
        };
        let v = serde_json::to_value(&bare).unwrap();
        assert!(v.get("customProvider").is_none());
        let legacy: ModelSpec = serde_json::from_str(r#"{"provider":"custom","id":"m1"}"#).unwrap();
        assert_eq!(legacy.custom_provider, None);

        // models.list sync flag: omitted when false, present when true.
        let p = ModelsListParams::default();
        let v = serde_json::to_value(&p).unwrap();
        assert!(v.get("customProviderSynced").is_none());
        assert!(v.get("customProvider").is_none());
        let p = ModelsListParams {
            provider: None,
            custom_provider: None,
            custom_provider_synced: true,
        };
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["customProviderSynced"], true);
        assert!(v.get("customProvider").is_none());
        let back: ModelsListParams = serde_json::from_value(v).unwrap();
        assert!(back.custom_provider_synced);
        assert_eq!(back.custom_provider, None);
    }

    // parity: learnharness/src/agent/subscription-request-cycle.ts:69-82
    // + teacher-agent.ts:407-422 — spec spikes/subscription-cycle.md
    // §4 S1: `background` is additive and omitted unless set, so BYOK
    // wire bytes are unchanged from pre-S1 payloads.
    #[test]
    fn background_field_is_additive_and_absent_when_unset() {
        let foreground = AgentRunParams {
            run_id: "r".into(),
            model: ModelSpec {
                provider: "faux".into(),
                id: "faux".into(),
                thinking_level: None,
                faux: None,
                custom_provider: None,
            },
            system_prompt: "s".into(),
            tools: vec![],
            messages: vec![],
            prompt: None,
            hooks: Hooks::default(),
            tool_execution: None,
            session_id: None,
            worker_concurrency: None,
            bypass_worker_admission: false,
            background: false,
        };
        let v = serde_json::to_value(&foreground).unwrap();
        assert!(v.get("background").is_none(), "unset omits the field: {v}");

        // Set: rides the wire as camelCase `background: true`.
        let background = AgentRunParams {
            background: true,
            ..foreground.clone()
        };
        let v = serde_json::to_value(&background).unwrap();
        assert_eq!(v["background"], true);
        let back: AgentRunParams = serde_json::from_value(v).unwrap();
        assert!(back.background);

        // Old payload without the field still parses, as foreground.
        let legacy: AgentRunParams = serde_json::from_str(
            r#"{"runId":"r","model":{"provider":"faux","id":"faux"},"systemPrompt":"s","tools":[],"messages":[],"bypassWorkerAdmission":true}"#,
        )
        .unwrap();
        assert!(!legacy.background);
        assert!(legacy.bypass_worker_admission);
    }

    // parity: learnharness/src/agent/subscription-request-cycle.ts:102-108,134-138
    // + chat-handler.ts:684-689 — spec spikes/subscription-cycle.md §4 S2a:
    // the cycle callback wire shapes are additive camelCase; the DD-2
    // annotation name is pinned so sidecar and Rust cannot drift.
    #[test]
    fn cycle_callback_wire_shapes() {
        use serde_json::json;
        assert_eq!(LH_USAGE_ADMITTED_ANNOTATION, "lhUsageAdmitted");
        assert_eq!(method::HOOK_COMMIT_STAGED, "hook.commitStaged");
        assert_eq!(method::HOOK_RESTORE_AUTOMATIC, "hook.restoreAutomatic");

        let commit = CommitStagedParams {
            run_id: "r1".into(),
            messages: vec![json!({"id": "m1", "role": "user"})],
        };
        let v = serde_json::to_value(&commit).unwrap();
        assert_eq!(v["runId"], "r1");
        assert_eq!(v["messages"][0]["id"], "m1");
        let back: CommitStagedParams = serde_json::from_value(v).unwrap();
        assert_eq!(back.run_id, "r1");
        assert_eq!(back.messages.len(), 1);

        let restore = RestoreAutomaticParams {
            run_id: "r1".into(),
            automatic_ids: vec!["auto".into()],
            retained_ids: vec!["keep".into()],
        };
        let v = serde_json::to_value(&restore).unwrap();
        assert_eq!(v["automaticIds"], json!(["auto"]));
        assert_eq!(v["retainedIds"], json!(["keep"]));
        let back: RestoreAutomaticParams = serde_json::from_value(v).unwrap();
        assert_eq!(back.automatic_ids, vec!["auto".to_string()]);
        assert_eq!(back.retained_ids, vec!["keep".to_string()]);
    }

    // parity: learnharness/src/server/jobs.ts:395,663 — `clearSteeringQueue`
    // rides the wire as an additive camelCase host → sidecar method; the
    // subscription-change notification mirrors TS's no-argument listener
    // (subscription-connections.ts:20-23) with empty params.
    #[test]
    fn steering_clear_and_subscription_change_wire_shapes() {
        use serde_json::json;
        assert_eq!(
            method::AGENT_CLEAR_STEERING_QUEUE,
            "agent.clearSteeringQueue"
        );
        assert_eq!(method::SUBSCRIPTION_CHANGE, "subscription.change");

        let clear = ClearSteeringQueueParams {
            run_id: "r1".into(),
        };
        let v = serde_json::to_value(&clear).unwrap();
        assert_eq!(v, json!({"runId": "r1"}));
        let back: ClearSteeringQueueParams = serde_json::from_value(v).unwrap();
        assert_eq!(back.run_id, "r1");
        let result = ClearSteeringQueueResult { ok: true };
        assert_eq!(serde_json::to_value(&result).unwrap(), json!({"ok": true}));

        let change = SubscriptionChangeParams {};
        assert_eq!(serde_json::to_value(&change).unwrap(), json!({}));
        let back: SubscriptionChangeParams = serde_json::from_str("{}").unwrap();
        assert_eq!(back, change);
    }

    #[test]
    fn tool_result_text() {
        let r = ToolResult::text("hi");
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["content"][0]["text"], "hi");
        assert_eq!(v["isError"], false);
    }
}
