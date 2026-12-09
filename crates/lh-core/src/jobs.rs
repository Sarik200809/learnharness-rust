//! Background sub-agent job contracts and the steer builders.
//! TS: `src/core/contracts/jobs.ts` (job record, usage fold, steer
//! messages), `src/core/ports.ts` (`CreateJobInit`), and
//! `newHandoffMessage` in `src/core/native-messages.ts`.
//! Spec 01 §2.5, spec 03 §4.1/§4.3.
//!
//! A job record is kept as an ordered JSON object so unknown fields and
//! key order survive a read → write round trip (data compatibility
//! rule), exactly like [`crate::chat::ChatRecord`]. Typed accessors
//! cover the fields the Rust app uses; `result`/`input` stay generic
//! values because each job kind owns its payload shape.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::chat::CallUsage;

/// The probe→teach handoff wake text. TS: `HANDOFF_TEXT` in
/// `src/core/contracts/chat.ts:230-235` (single source there; quoted
/// verbatim because `lh_agent`'s inline copy must not drift from it).
pub const HANDOFF_TEXT: &str = "Next: plan the full teaching arc from my current understanding to the goal understanding. Apply the teaching methodology in your system prompt, and find the optimal way to teach me this. Find the unconditional truths, plan the motivated derivations/discoveries, so every reasoning step has to land as obviously true. Take your time here and really think this through. When it's genuinely reasoned out, call plan_init and present the plan; I'll accept it or ask for changes.";

/// TS: `isBuiltinJobKind` (`src/core/contracts/jobs.ts:18-20`): every
/// kind but `"plugin"` is builtin.
pub fn is_builtin_job_kind(kind: &str) -> bool {
    kind != "plugin"
}

/// Host-owned durable plugin linkage. Never contains filesystem paths.
/// TS: `PluginJobMetadata` in `src/core/contracts/jobs.ts:22-30`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginJobMetadata {
    pub plugin_id: String,
    pub tool_name: String,
    pub worker_id: String,
    pub request_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Fields this build does not know yet; preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Session-owned delivery state, independent of the worker outcome.
/// TS: `delivery` in `src/core/contracts/jobs.ts:42-45`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivery {
    pub kind: DeliveryKind,
    pub status: DeliveryStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeliveryKind {
    Result,
    Abort,
    Failure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeliveryStatus {
    Pending,
    Delivered,
}

/// One background job record (`data/jobs/<id>.json`). TS: `JobRecord`
/// in `src/core/contracts/jobs.ts:34-61`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JobRecord(pub Map<String, Value>);

impl JobRecord {
    fn str_field(&self, k: &str) -> &str {
        self.0.get(k).and_then(Value::as_str).unwrap_or_default()
    }
    pub fn id(&self) -> &str {
        self.str_field("id")
    }
    pub fn kind(&self) -> &str {
        self.str_field("kind")
    }
    pub fn chat_id(&self) -> &str {
        self.str_field("chatId")
    }
    pub fn tool_call_id(&self) -> &str {
        self.str_field("toolCallId")
    }
    pub fn status(&self) -> &str {
        self.str_field("status")
    }
    pub fn activity(&self) -> &str {
        self.str_field("activity")
    }
    pub fn created_at(&self) -> &str {
        self.str_field("createdAt")
    }
    pub fn updated_at(&self) -> &str {
        self.str_field("updatedAt")
    }
    /// Dispatch-time arguments, saved before spawn.
    pub fn input(&self) -> Option<&Value> {
        self.0.get("input")
    }
    /// The sub-agent's result (steer-artifact payload), kind-shaped.
    pub fn result(&self) -> Option<&Value> {
        self.0.get("result")
    }
    pub fn error(&self) -> Option<&str> {
        self.0.get("error").and_then(Value::as_str)
    }
    pub fn delivery(&self) -> Option<Delivery> {
        self.0
            .get("delivery")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    }
    pub fn usage(&self) -> Option<JobUsage> {
        self.0
            .get("usage")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    }
    pub fn plugin(&self) -> Option<PluginJobMetadata> {
        self.0
            .get("plugin")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    }
    /// TS `record.plugin !== undefined`: a present key counts as
    /// plugin-linked (the strict-write test in the store).
    pub fn plugin_present(&self) -> bool {
        self.0.get("plugin").is_some()
    }
}

/// Accumulated model usage for one worker run. TS: `JobUsage` in
/// `src/core/contracts/jobs.ts:66-85`. A token field no call reported
/// stays `None` and serializes as an omitted key, never `0` or `null`.
/// Field order matches the TS `accumulateJobUsage` return literal
/// (model, the five totals, cacheWrite1hTokens, steps, calls,
/// lastStep), which is the order saved records carry.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct JobUsage {
    /// Provider-qualified model identity (`provider:id`).
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_1h_tokens: Option<f64>,
    /// How many model calls the run has made (each bills separately).
    pub steps: usize,
    /// Individual calls; absent on older jobs and never backfilled
    /// from cumulative totals.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calls: Option<Vec<CallUsage>>,
    /// Most recent completed call's accounting, verbatim.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_step: Option<CallUsage>,
    /// Fields this build does not know yet; preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl JobUsage {
    /// The running totals read as one call (the one-call/aggregate
    /// pricing fold in `lh-server::pricing::PriceCatalog::job_cost`).
    pub fn totals_as_call(&self) -> CallUsage {
        CallUsage {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cache_read_tokens: self.cache_read_tokens,
            cache_write_tokens: self.cache_write_tokens,
            cache_write_1h_tokens: self.cache_write_1h_tokens,
            reasoning_tokens: self.reasoning_tokens,
            extra: Default::default(),
        }
    }
}

/// The per-model-call usage shape folded into `JobUsage`. TS:
/// `UsageStepLike` in `src/core/contracts/jobs.ts:90-95`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageStepLike {
    pub input_tokens: Option<f64>,
    pub input_token_details: Option<InputTokenDetails>,
    pub output_tokens: Option<f64>,
    pub output_token_details: Option<OutputTokenDetails>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct InputTokenDetails {
    pub cache_read_tokens: Option<f64>,
    pub cache_write_tokens: Option<f64>,
    pub cache_write_1h_tokens: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct OutputTokenDetails {
    pub reasoning_tokens: Option<f64>,
}

impl UsageStepLike {
    /// Fold the step to the persisted per-call shape. TS constructs
    /// this `call` object field by field in `accumulateJobUsage`
    /// (`jobs.ts:127-134`); unknown step fields do not survive.
    pub fn to_call_usage(&self) -> CallUsage {
        CallUsage {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cache_read_tokens: self
                .input_token_details
                .as_ref()
                .and_then(|d| d.cache_read_tokens),
            cache_write_tokens: self
                .input_token_details
                .as_ref()
                .and_then(|d| d.cache_write_tokens),
            cache_write_1h_tokens: self
                .input_token_details
                .as_ref()
                .and_then(|d| d.cache_write_1h_tokens),
            reasoning_tokens: self
                .output_token_details
                .as_ref()
                .and_then(|d| d.reasoning_tokens),
            extra: Default::default(),
        }
    }

    /// The same step read out of a mapped [`CallUsage`] (the form the
    /// Rust engine band captures). All-absent cache buckets read as
    /// absent details, as TS `?.` yields `undefined` for each bucket.
    pub fn from_call_usage(call: &CallUsage) -> Self {
        let details = if call.cache_read_tokens.is_none()
            && call.cache_write_tokens.is_none()
            && call.cache_write_1h_tokens.is_none()
        {
            None
        } else {
            Some(InputTokenDetails {
                cache_read_tokens: call.cache_read_tokens,
                cache_write_tokens: call.cache_write_tokens,
                cache_write_1h_tokens: call.cache_write_1h_tokens,
            })
        };
        UsageStepLike {
            input_tokens: call.input_tokens,
            input_token_details: details,
            output_tokens: call.output_tokens,
            output_token_details: call.reasoning_tokens.map(|v| OutputTokenDetails {
                reasoning_tokens: Some(v),
            }),
        }
    }
}

/// pi-ai's `Usage` shape (`input`/`output`/`cacheRead`/`cacheWrite`/
/// `cacheWrite1h?`/`reasoning?`) mapped to a persisted call. TS:
/// `piUsageToStep` (`src/core/contracts/jobs.ts:100-114`): the 1h
/// split is always recorded (`?? 0`, so `Some(0.0)` when pi omitted
/// it); reasoning is present only when pi reported it.
pub fn pi_usage_to_step(usage: &Value) -> CallUsage {
    let field = |key: &str| usage.get(key).and_then(Value::as_f64);
    CallUsage {
        input_tokens: field("input"),
        output_tokens: field("output"),
        cache_read_tokens: field("cacheRead"),
        cache_write_tokens: field("cacheWrite"),
        cache_write_1h_tokens: Some(field("cacheWrite1h").unwrap_or(0.0)),
        reasoning_tokens: field("reasoning"),
        extra: Default::default(),
    }
}

/// Fold one model call's usage into the run's running total (pure).
/// TS: `accumulateJobUsage` (`src/core/contracts/jobs.ts:120-149`):
/// a field neither total nor step reported stays `None` (`sumIfAny`);
/// a positive write total/step with an unknown 1h split makes the
/// 1h total unknown (`None`); `calls` backfills only from a fresh
/// total or an existing list, never from a legacy aggregate;
/// `steps` increments per call, reported or not.
pub fn accumulate_job_usage_step(
    total: Option<JobUsage>,
    model: &str,
    step: &UsageStepLike,
) -> JobUsage {
    fn add(a: Option<f64>, b: Option<f64>) -> Option<f64> {
        match (a, b) {
            (None, None) => None,
            _ => Some(a.unwrap_or(0.0) + b.unwrap_or(0.0)),
        }
    }
    let call = step.to_call_usage();
    let cache_write_1h = if (total
        .as_ref()
        .and_then(|t| t.cache_write_tokens)
        .unwrap_or(0.0)
        > 0.0
        && total
            .as_ref()
            .is_some_and(|t| t.cache_write_1h_tokens.is_none()))
        || (call.cache_write_tokens.unwrap_or(0.0) > 0.0 && call.cache_write_1h_tokens.is_none())
    {
        None
    } else {
        add(
            total.as_ref().and_then(|t| t.cache_write_1h_tokens),
            call.cache_write_1h_tokens,
        )
    };
    let calls = match &total {
        None => Some(vec![call.clone()]),
        Some(t) => t.calls.as_ref().map(|calls| {
            let mut calls = calls.clone();
            calls.push(call.clone());
            calls
        }),
    };
    JobUsage {
        model: model.to_string(),
        input_tokens: add(
            total.as_ref().and_then(|t| t.input_tokens),
            call.input_tokens,
        ),
        output_tokens: add(
            total.as_ref().and_then(|t| t.output_tokens),
            call.output_tokens,
        ),
        cache_read_tokens: add(
            total.as_ref().and_then(|t| t.cache_read_tokens),
            call.cache_read_tokens,
        ),
        cache_write_tokens: add(
            total.as_ref().and_then(|t| t.cache_write_tokens),
            call.cache_write_tokens,
        ),
        reasoning_tokens: add(
            total.as_ref().and_then(|t| t.reasoning_tokens),
            call.reasoning_tokens,
        ),
        cache_write_1h_tokens: cache_write_1h,
        steps: total.as_ref().map_or(0, |t| t.steps) + 1,
        calls,
        last_step: Some(call),
        extra: Default::default(),
    }
}

/// [`accumulate_job_usage_step`] over an already-mapped [`CallUsage`]
/// step — the signature `lh-server::pricing` has always used. The
/// step is re-folded field by field (TS builds its `call` the same
/// way), so unknown step fields do not leak into `calls`/`lastStep`.
pub fn accumulate_job_usage(total: Option<JobUsage>, model: &str, step: &CallUsage) -> JobUsage {
    accumulate_job_usage_step(total, model, &UsageStepLike::from_call_usage(step))
}

/// Create-job arguments. TS: `CreateJobInit` in
/// `src/core/ports.ts:173-183`. Saved on the job before its worker
/// is spawned; `plugin` is host-owned linkage, never model routing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CreateJobInit {
    pub kind: String,
    pub chat_id: String,
    pub tool_call_id: String,
    pub input: Option<Value>,
    pub activity: Option<String>,
    pub plugin: Option<PluginJobMetadata>,
}

// ─── steer messages (THE ASYNC PROTOCOL §3–4) ──────────────────────────────
// parity: learnharness/src/core/contracts/jobs.ts:291-496 — spec 03 §4.3
//
// Steers are native marker messages (role "custom"); the model-facing
// text rides `content`, the UI payload rides `details`. The
// deterministic id (`steer_<jobId>`, `steer_probe_<chatId>`) IS the
// message id and the idempotency key.

fn result_str<'a>(result: &'a Value, key: &str) -> Option<&'a str> {
    result.get(key).and_then(Value::as_str)
}

/// Whether a result is the failure shape (html/svg empty, failure
/// brief). TS: `isSubagentFailure` (`jobs.ts:355-374`). A plugin
/// result without a readable `outcome.status` counts as failed (TS
/// would throw dereferencing it; saved plugin results always carry
/// an outcome).
pub fn is_subagent_failure(kind: &str, result: &Value) -> bool {
    fn failure_brief(result: &Value, prefix: &str) -> bool {
        result
            .get("brief")
            .and_then(Value::as_str)
            .is_some_and(|brief| {
                brief.len() >= prefix.len() && brief[..prefix.len()].eq_ignore_ascii_case(prefix)
            })
    }
    match kind {
        "plugin" => {
            result
                .get("outcome")
                .and_then(|o| o.get("status"))
                .and_then(Value::as_str)
                != Some("succeeded")
        }
        "research" => {
            result
                .get("sources")
                .and_then(Value::as_array)
                .is_none_or(|s| s.is_empty())
                && failure_brief(result, "Research failed:")
        }
        "demo" => result_str(result, "html").is_none_or(|html| html.is_empty()),
        "pdf" => failure_brief(result, "PDF failed:"),
        _ => result_str(result, "svg").is_none_or(|svg| svg.is_empty()),
    }
}

/// The model-facing text of a result steer. TS: `steerText`
/// (`jobs.ts:377-405`), verbatim.
pub fn steer_text(kind: &str, result: &Value) -> String {
    if kind == "plugin" {
        return result_str(result, "text").unwrap_or_default().to_string();
    }
    let brief = result_str(result, "brief").unwrap_or_default();
    let title = result_str(result, "title").unwrap_or_default();
    let notes = result_str(result, "notes");
    if is_subagent_failure(kind, result) {
        return match kind {
            "research" => format!("{brief}\n\nContinue with what you can establish and flag the uncertainty to the learner."),
            "demo" => format!(
                "The demo \"{title}\" could not be built: {}. Fall back to explaining in prose; if the brief was the problem, re-call demo with a tighter one.",
                notes.unwrap_or("unknown reason")
            ),
            "pdf" => format!("{brief}\n\nContinue with what you can establish from the session and flag the gap to the learner."),
            _ => format!(
                "The figure could not be made: {}. Fall back to prose or mermaid, or re-call visual with a tighter brief.",
                notes.unwrap_or("unknown reason")
            ),
        };
    }
    match kind {
        "research" => format!(
            "Research complete \u{2014} the researcher's full brief follows. Weave it into the lesson and cite its sources when you use its findings:\n\n{brief}"
        ),
        "pdf" => format!(
            "PDF reading complete \u{2014} the reader's brief on \"{}\" follows, with page citations. Weave it into the lesson and cite pages when you use it:\n\n{brief}",
            result_str(result, "path").unwrap_or_default()
        ),
        "demo" => format!(
            "The demo \"{title}\" is built, headlessly tested, and rendered in the lesson. Builder notes: {}.\nTeach with it \u{2014} reference its controls by name and point the learner at what to try.",
            notes.unwrap_or("(none)")
        ),
        _ if result.get("image").is_some_and(|i| !i.is_null()) => format!(
            "The annotated image is drawn, verified by inspection, and rendered in the lesson. Maker notes: {}.\nReference its marks as you teach.",
            notes.unwrap_or("(none)")
        ),
        _ => format!(
            "The figure is drawn, verified by inspection, and rendered in the lesson. Maker notes: {}.\nReference its elements as you teach.",
            notes.unwrap_or("(none)")
        ),
    }
}

/// What the teacher reads on an abort: one line naming the abort and
/// that re-dispatching is allowed. TS: `abortText` (`jobs.ts:465-474`),
/// verbatim.
pub fn abort_text(kind: &str) -> String {
    match kind {
        "plugin" => {
            "The learner aborted the background job before computation completed. Acknowledge it briefly and continue without waiting for a result.".to_string()
        }
        "research" => {
            "Research aborted \u{2014} the learner aborted the research job, so no brief is coming. Acknowledge it in one line and continue teaching without it (or offer to re-dispatch it).".to_string()
        }
        "demo" => {
            "The demo job was aborted by the learner \u{2014} no demo is coming. Acknowledge it in one line and teach the topic in prose instead (a re-dispatch is fine if the learner wants it).".to_string()
        }
        "pdf" => {
            "The PDF reading job was aborted by the learner \u{2014} no brief is coming. Acknowledge it in one line and continue without it (a re-dispatch is fine if the learner wants it).".to_string()
        }
        _ => {
            "The figure job was aborted by the learner \u{2014} no figure is coming. Acknowledge it in one line and teach without it (a re-dispatch is fine if the learner wants it).".to_string()
        }
    }
}

/// Build the steer message for a finished job, timestamped now.
/// TS: `buildSubagentSteer` (`jobs.ts:412-430`).
pub fn build_subagent_steer(job: &JobRecord, result: &Value) -> Value {
    build_subagent_steer_at(job, result, crate::ids::now_ms())
}

pub fn build_subagent_steer_at(job: &JobRecord, result: &Value, timestamp_ms: i64) -> Value {
    json!({
        "id": format!("steer_{}", job.id()),
        "role": "custom",
        "customType": "subagent-steer",
        "content": steer_text(job.kind(), result),
        "display": true,
        "details": {
            "jobId": job.id(),
            "kind": job.kind(),
            "toolCallId": job.tool_call_id(),
            "result": result,
        },
        "timestamp": timestamp_ms,
    })
}

/// Build the abort steer for an aborted job. Same id space as the
/// result steer — exactly one delivers. TS: `buildAbortSteer`
/// (`jobs.ts:435-448`).
pub fn build_abort_steer(job: &JobRecord) -> Value {
    build_abort_steer_at(job, crate::ids::now_ms())
}

pub fn build_abort_steer_at(job: &JobRecord, timestamp_ms: i64) -> Value {
    json!({
        "id": format!("steer_{}", job.id()),
        "role": "custom",
        "customType": "subagent-abort",
        "content": abort_text(job.kind()),
        "display": true,
        "details": {
            "jobId": job.id(),
            "kind": job.kind(),
            "toolCallId": job.tool_call_id(),
            "aborted": true,
        },
        "timestamp": timestamp_ms,
    })
}

/// Honest pipeline failure: same deterministic marker id, no invented
/// task result. TS: `buildJobFailureSteer` (`jobs.ts:450-461`); its
/// literal puts `display` before `content`, kept here.
pub fn build_job_failure_steer(job: &JobRecord, failure: &str) -> Value {
    build_job_failure_steer_at(job, failure, crate::ids::now_ms())
}

pub fn build_job_failure_steer_at(job: &JobRecord, failure: &str, timestamp_ms: i64) -> Value {
    json!({
        "id": format!("steer_{}", job.id()),
        "role": "custom",
        "customType": "subagent-abort",
        "display": true,
        "content": format!(
            "Background job recovery or delivery failed: {failure}. No worker outcome can be asserted. Acknowledge the failure and continue without waiting for this result."
        ),
        "details": {
            "jobId": job.id(),
            "kind": job.kind(),
            "toolCallId": job.tool_call_id(),
            "failure": failure,
        },
        "timestamp": timestamp_ms,
    })
}

/// The probe handoff steer: no artifact — the assessment is durable
/// in the transcript as the `probe_done` tool result. TS:
/// `buildProbeHandoffSteer` → `newHandoffMessage`
/// (`jobs.ts:486-488`, `native-messages.ts:271-281`).
pub fn build_probe_handoff_steer(chat_id: &str) -> Value {
    build_probe_handoff_steer_at(chat_id, crate::ids::now_ms())
}

pub fn build_probe_handoff_steer_at(chat_id: &str, timestamp_ms: i64) -> Value {
    json!({
        "id": format!("steer_probe_{chat_id}"),
        "role": "custom",
        "customType": "probe-handoff",
        "content": HANDOFF_TEXT,
        "display": true,
        "details": { "chatId": chat_id },
        "timestamp": timestamp_ms,
    })
}

/// True when the transcript already carries this steer — idempotent
/// delivery for any steer kind (every steer id is deterministic).
/// TS: `steerDelivered` (`jobs.ts:493-495`).
pub fn steer_delivered(messages: &[Value], steer_id: &str) -> bool {
    messages
        .iter()
        .any(|m| m.get("id").and_then(Value::as_str) == Some(steer_id))
}

/// Set a steer message's `ui.inverted` (pure): returns a NEW message
/// array with the target's details updated — unchanged when the
/// message is missing or not an invertible (demo/visual) artifact
/// steer. TS: `setSteerUiInverted` (`jobs.ts:338-349`); demo/visual
/// only, a view preference that never enters the teacher's context.
pub fn set_steer_ui_inverted(messages: &[Value], message_id: &str, inverted: bool) -> Vec<Value> {
    messages
        .iter()
        .map(|m| {
            if m.get("id").and_then(Value::as_str) != Some(message_id) {
                return m.clone();
            }
            let Some(details) = m.get("details").and_then(Value::as_object) else {
                return m.clone();
            };
            if !matches!(
                details.get("kind").and_then(Value::as_str),
                Some("demo" | "visual")
            ) {
                return m.clone();
            }
            let mut next = m.clone();
            let next_details = next
                .get_mut("details")
                .and_then(Value::as_object_mut)
                .expect("details object checked above");
            let ui = next_details
                .entry("ui")
                .or_insert_with(|| Value::Object(Map::new()));
            if !ui.is_object() {
                *ui = Value::Object(Map::new());
            }
            ui.as_object_mut()
                .expect("ui object just ensured")
                .insert("inverted".into(), Value::Bool(inverted));
            next
        })
        .collect()
}

/// True for http(s) URLs: the only research sources that become links.
/// TS: `isWebSourceUrl` (`src/core/contracts/jobs.ts:216-223`).
pub fn is_web_source_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
    else {
        return false;
    };
    // WHATWG URL parsing rejects an empty host and whitespace-bearing
    // authorities; the scheme prefix above is case-sensitive here only
    // because every caller (the markdown-link regex, the fetch tool's
    // own URL validation) already saw a lowercase http(s) scheme.
    !rest.is_empty()
        && !url.chars().any(char::is_whitespace)
        && !rest
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default()
            .is_empty()
}

/// The hostname of a URL for display, or the URL's first 40 chars when
/// it does not parse (TS `hostOf`, `src/agent/subagents/runner.ts:576-583`:
/// falsy input → `"(no url)"`, `new URL(url).hostname`, catch → slice).
pub fn host_of(url: &str) -> String {
    if url.is_empty() {
        return "(no url)".to_string();
    }
    let authority = url
        .split_once("://")
        .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or_default());
    match authority {
        Some(authority) if is_web_source_url(url) => {
            let host_port = authority.rsplit('@').next().unwrap_or_default();
            if let Some(rest) = host_port.strip_prefix('[') {
                // IPv6 literal: hostname keeps the brackets (WHATWG).
                match rest.find(']') {
                    Some(end) => format!("[{}]", &rest[..end]),
                    None => url.chars().take(40).collect(),
                }
            } else {
                let host = host_port.split(':').next().unwrap_or_default();
                if host.is_empty() {
                    url.chars().take(40).collect()
                } else {
                    host.to_string()
                }
            }
        }
        _ => url.chars().take(40).collect(),
    }
}

/// Sources for a research result: markdown links cited in the brief,
/// else fetched URLs (deduped, http(s) only, capped at 10). Fetched
/// URLs are recorded before the fetch tool validates their scheme, so
/// the http(s) gate lives here. TS: `parseSources`
/// (`src/agent/subagents/runner.ts:588-606`).
pub fn parse_sources(brief: &str, fetched_urls: &[String]) -> Vec<Value> {
    let mut sources: Vec<Value> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    // The TS regex: /\[([^\]]+)\]\((https?:\/\/[^)\s]+)\)/g
    let bytes = brief.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            if let Some(close_rel) = brief[i..].find("](") {
                let title_start = i + 1;
                let url_start = i + close_rel + 2;
                let mut end = url_start;
                while end < bytes.len()
                    && bytes[end] != b')'
                    && !matches!(bytes[end], b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
                {
                    end += 1;
                }
                if end < bytes.len() && bytes[end] == b')' && end > url_start {
                    // The regex matched — it is consumed even when the
                    // title is blank or the URL was already seen.
                    let raw_url = &brief[url_start..end];
                    let title = brief[title_start..i + close_rel].trim();
                    if (raw_url.starts_with("http://") || raw_url.starts_with("https://"))
                        && !title.is_empty()
                        && seen.insert(raw_url.to_string())
                    {
                        sources.push(json!({"title": title, "url": raw_url}));
                    }
                    i = end + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    if sources.is_empty() {
        for url in fetched_urls {
            if seen.contains(url) || !is_web_source_url(url) {
                continue;
            }
            seen.insert(url.clone());
            sources.push(json!({"title": host_of(url), "url": url}));
        }
    }
    sources.truncate(10);
    sources
}

#[cfg(test)]
mod tests {
    use serde_json::Map;

    use super::*;

    fn job(id: &str, kind: &str, tool_call_id: &str) -> JobRecord {
        let mut m = Map::new();
        m.insert("id".into(), json!(id));
        m.insert("kind".into(), json!(kind));
        m.insert("chatId".into(), json!("chat_1"));
        m.insert("toolCallId".into(), json!(tool_call_id));
        JobRecord(m)
    }

    // parity: learnharness/tests/jobs.test.ts:324-339 — spec 03 §4.3
    #[test]
    fn build_subagent_steer_shape_and_text() {
        let research =
            json!({"brief": "BRIEF", "sources": [{"title": "s", "url": "https://x.test"}]});
        let steer = build_subagent_steer_at(&job("job_x", "research", "call-x"), &research, 42);
        assert_eq!(
            steer["id"], "steer_job_x",
            "deterministic id per job — idempotent delivery"
        );
        assert_eq!(steer["role"], "custom");
        assert_eq!(steer["customType"], "subagent-steer");
        assert_eq!(steer["display"], true);
        assert_eq!(steer["timestamp"], 42);
        assert_eq!(
            steer["content"],
            "Research complete \u{2014} the researcher's full brief follows. Weave it into the lesson and cite its sources when you use its findings:\n\nBRIEF"
        );
        let keys: Vec<_> = steer.as_object().unwrap().keys().cloned().collect();
        assert_eq!(
            keys,
            [
                "id",
                "role",
                "customType",
                "content",
                "display",
                "details",
                "timestamp"
            ]
        );
        let details = steer["details"].as_object().unwrap();
        let dkeys: Vec<_> = details.keys().cloned().collect();
        assert_eq!(dkeys, ["jobId", "kind", "toolCallId", "result"]);
        assert_eq!(steer["details"]["jobId"], "job_x");
        assert_eq!(steer["details"]["kind"], "research");
        assert_eq!(steer["details"]["toolCallId"], "call-x");
        assert_eq!(steer["details"]["result"], research);
    }

    // parity: learnharness/tests/jobs.test.ts:341-385 — spec 03 §4.1
    #[test]
    fn accumulate_job_usage_sums_per_call_and_keeps_unreported_absent() {
        let step1 = UsageStepLike {
            input_tokens: Some(10.0),
            input_token_details: Some(InputTokenDetails {
                cache_read_tokens: Some(4.0),
                ..Default::default()
            }),
            output_tokens: Some(5.0),
            ..Default::default()
        };
        let total = accumulate_job_usage_step(None, "z-ai/glm-5.3-flash", &step1);
        assert_eq!(total.model, "z-ai/glm-5.3-flash");
        assert_eq!(total.input_tokens, Some(10.0));
        assert_eq!(total.output_tokens, Some(5.0));
        assert_eq!(total.cache_read_tokens, Some(4.0));
        assert_eq!(total.cache_write_tokens, None);
        assert_eq!(total.reasoning_tokens, None);
        assert_eq!(total.cache_write_1h_tokens, None);
        assert_eq!(total.steps, 1);
        let calls = total.calls.as_ref().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].input_tokens, Some(10.0));
        assert_eq!(calls[0].cache_read_tokens, Some(4.0));
        assert_eq!(calls[0].cache_write_tokens, None);
        let last = total.last_step.as_ref().unwrap();
        assert_eq!(
            last.input_tokens,
            Some(10.0),
            "lastStep is the latest call, not the sums"
        );
        assert_eq!(last.output_tokens, Some(5.0));

        // Serialized: unreported fields are omitted keys, never 0/null.
        let v = serde_json::to_value(&total).unwrap();
        let o = v.as_object().unwrap();
        for key in ["cacheWriteTokens", "reasoningTokens", "cacheWrite1hTokens"] {
            assert!(!o.contains_key(key), "{key} must be omitted, got {o:?}");
        }
        let keys: Vec<_> = o.keys().cloned().collect();
        assert_eq!(
            keys,
            [
                "model",
                "inputTokens",
                "outputTokens",
                "cacheReadTokens",
                "steps",
                "calls",
                "lastStep"
            ]
        );

        let step2 = UsageStepLike {
            input_tokens: Some(20.0),
            output_tokens: Some(0.0),
            ..Default::default()
        };
        let total = accumulate_job_usage_step(Some(total), "z-ai/glm-5.3-flash", &step2);
        assert_eq!(total.input_tokens, Some(30.0));
        assert_eq!(total.output_tokens, Some(5.0));
        assert_eq!(
            total.cache_read_tokens,
            Some(4.0),
            "unreported after reported contributes 0"
        );
        assert_eq!(
            total.cache_write_tokens, None,
            "never reported stays absent — never zero"
        );
        assert_eq!(total.reasoning_tokens, None);
        assert_eq!(total.steps, 2, "one step per model call, reported or not");
        assert_eq!(total.calls.as_ref().map(Vec::len), Some(2));
        let last = total.last_step.as_ref().unwrap();
        assert_eq!(
            last.input_tokens,
            Some(20.0),
            "lastStep always mirrors the LATEST call"
        );
        assert_eq!(last.cache_read_tokens, None);
    }

    // parity: learnharness/src/core/contracts/jobs.ts:142-144 — the 1h
    // unknown-propagation and the never-backfill calls rule.
    #[test]
    fn accumulate_1h_unknown_propagates_and_legacy_calls_never_backfill() {
        let write_unknown = UsageStepLike {
            input_token_details: Some(InputTokenDetails {
                cache_write_tokens: Some(100.0),
                ..Default::default()
            }),
            ..Default::default()
        };
        let total = accumulate_job_usage_step(None, "m", &write_unknown);
        assert_eq!(total.cache_write_tokens, Some(100.0));
        assert_eq!(
            total.cache_write_1h_tokens, None,
            "a positive write with unknown 1h split stays unknown"
        );

        let write_known = UsageStepLike {
            input_token_details: Some(InputTokenDetails {
                cache_write_tokens: Some(50.0),
                cache_write_1h_tokens: Some(20.0),
                ..Default::default()
            }),
            ..Default::default()
        };
        // The earlier unknown split poisons the total even though this
        // step reports its own split.
        let total = accumulate_job_usage_step(Some(total), "m", &write_known);
        assert_eq!(total.cache_write_1h_tokens, None);

        // Both steps reporting 1h sums them.
        let a = accumulate_job_usage_step(None, "m", &write_known);
        let b = accumulate_job_usage_step(Some(a), "m", &write_known);
        assert_eq!(b.cache_write_1h_tokens, Some(40.0));

        // A legacy aggregate without `calls` never gains them.
        let legacy = JobUsage {
            calls: None,
            steps: 3,
            ..accumulate_job_usage_step(None, "m", &write_known)
        };
        let resumed = accumulate_job_usage_step(Some(legacy), "m", &write_known);
        assert_eq!(resumed.calls, None);
        assert_eq!(resumed.steps, 4);
        assert!(resumed.last_step.is_some());
    }

    // parity: learnharness/src/core/contracts/jobs.ts:100-114
    #[test]
    fn pi_usage_to_step_fills_1h_zero_and_reasoning_present_only() {
        let bare = pi_usage_to_step(
            &json!({"input": 100, "output": 20, "cacheRead": 30, "cacheWrite": 40}),
        );
        assert_eq!(bare.input_tokens, Some(100.0));
        assert_eq!(bare.output_tokens, Some(20.0));
        assert_eq!(bare.cache_read_tokens, Some(30.0));
        assert_eq!(bare.cache_write_tokens, Some(40.0));
        assert_eq!(
            bare.cache_write_1h_tokens,
            Some(0.0),
            "cacheWrite1h ?? 0 — always recorded"
        );
        assert_eq!(bare.reasoning_tokens, None, "reasoning is present-only");

        let full = pi_usage_to_step(
            &json!({"input": 1, "output": 2, "cacheRead": 3, "cacheWrite": 4, "cacheWrite1h": 15, "reasoning": 7}),
        );
        assert_eq!(full.cache_write_1h_tokens, Some(15.0));
        assert_eq!(full.reasoning_tokens, Some(7.0));
    }

    // parity: learnharness/tests/jobs.test.ts:387-396 — spec 03 §4.3
    #[test]
    fn build_abort_steer_shape_and_text() {
        let steer = build_abort_steer_at(&job("job_c", "demo", "call-c"), 7);
        assert_eq!(
            steer["id"], "steer_job_c",
            "same id space — either counts delivered"
        );
        assert_eq!(steer["role"], "custom");
        assert_eq!(steer["customType"], "subagent-abort");
        assert_eq!(
            steer["content"],
            "The demo job was aborted by the learner \u{2014} no demo is coming. Acknowledge it in one line and teach the topic in prose instead (a re-dispatch is fine if the learner wants it)."
        );
        assert_eq!(
            steer["details"],
            json!({"jobId": "job_c", "kind": "demo", "toolCallId": "call-c", "aborted": true})
        );
        assert_eq!(abort_text("plugin"), "The learner aborted the background job before computation completed. Acknowledge it briefly and continue without waiting for a result.");
        assert!(abort_text("research").contains("Research aborted"));
        assert!(abort_text("pdf").contains("PDF reading job"));
        assert!(abort_text("visual").contains("figure job was aborted"));
    }

    #[test]
    fn build_job_failure_steer_names_the_failure_without_a_result() {
        let steer = build_job_failure_steer_at(&job("job_f", "research", "call-f"), "boom", 9);
        assert_eq!(steer["id"], "steer_job_f");
        assert_eq!(steer["role"], "custom");
        assert_eq!(steer["customType"], "subagent-abort");
        assert_eq!(steer["display"], true);
        assert_eq!(
            steer["content"],
            "Background job recovery or delivery failed: boom. No worker outcome can be asserted. Acknowledge the failure and continue without waiting for this result."
        );
        assert_eq!(
            steer["details"],
            json!({"jobId": "job_f", "kind": "research", "toolCallId": "call-f", "failure": "boom"})
        );
        let keys: Vec<_> = steer.as_object().unwrap().keys().cloned().collect();
        assert_eq!(
            keys,
            [
                "id",
                "role",
                "customType",
                "display",
                "content",
                "details",
                "timestamp"
            ]
        );
    }

    // parity: learnharness/tests/jobs.test.ts:398-407
    #[test]
    fn is_subagent_failure_failure_shapes_only() {
        let research =
            json!({"brief": "BRIEF", "sources": [{"title": "s", "url": "https://x.test"}]});
        let demo = json!({"title": "T", "html": "<html></html>", "tested": true, "notes": "ok"});
        let visual = json!({"svg": "<svg/>", "notes": "ok"});
        assert!(!is_subagent_failure("research", &research));
        assert!(is_subagent_failure(
            "research",
            &json!({"brief": "Research failed: x", "sources": []})
        ));
        // A brief with sources is a success even if it mentions failure.
        assert!(!is_subagent_failure(
            "research",
            &json!({"brief": "Research failed: x", "sources": [{"title": "s", "url": "https://x"}]})
        ));
        assert!(!is_subagent_failure("demo", &demo));
        assert!(is_subagent_failure(
            "demo",
            &json!({"title": "T", "html": "", "tested": true})
        ));
        assert!(
            is_subagent_failure("demo", &json!({"title": "T", "tested": true})),
            "non-string html fails"
        );
        assert!(!is_subagent_failure("visual", &visual));
        assert!(is_subagent_failure(
            "visual",
            &json!({"svg": "", "notes": "x"})
        ));
        // pdf (jobs.test.ts:432-447)
        let pdf = json!({"path": "/tmp/doc.pdf", "question": "q?", "brief": "The formula is on p. 2.", "pagesRead": [2], "pagesConsulted": [1, 2]});
        assert!(!is_subagent_failure("pdf", &pdf));
        assert!(is_subagent_failure(
            "pdf",
            &json!({"path": "/tmp/doc.pdf", "brief": "PDF failed: unreadable"})
        ));
        // plugin: outcome.status !== "succeeded"
        assert!(!is_subagent_failure(
            "plugin",
            &json!({"text": "t", "outcome": {"status": "succeeded"}})
        ));
        assert!(is_subagent_failure(
            "plugin",
            &json!({"text": "t", "outcome": {"status": "failed"}})
        ));
    }

    // parity: learnharness/tests/jobs.test.ts:409-420
    #[test]
    fn steer_delivered_matches_the_deterministic_id() {
        let demo = json!({"title": "T", "html": "<html></html>", "tested": true, "notes": "ok"});
        let steer = build_subagent_steer_at(&job("job_y", "demo", "c"), &demo, 1);
        assert_eq!(steer["id"], "steer_job_y");
        assert!(!steer_delivered(&[], "steer_job_y"));
        assert!(steer_delivered(std::slice::from_ref(&steer), "steer_job_y"));
        assert!(!steer_delivered(
            std::slice::from_ref(&steer),
            "steer_job_z"
        ));

        let handoff = build_probe_handoff_steer_at("chat_q", 2);
        assert_eq!(handoff["id"], "steer_probe_chat_q");
        assert_eq!(handoff["customType"], "probe-handoff");
        assert_eq!(handoff["content"], HANDOFF_TEXT);
        assert_eq!(handoff["details"], json!({"chatId": "chat_q"}));
        assert!(steer_delivered(
            std::slice::from_ref(&handoff),
            "steer_probe_chat_q"
        ));
        assert!(!steer_delivered(
            std::slice::from_ref(&steer),
            "steer_probe_chat_q"
        ));
    }

    // parity: learnharness/tests/jobs.test.ts:422-447 — failure wording
    // never claims the artifact landed; pdf success/abort wording.
    #[test]
    fn failure_and_success_steer_texts() {
        let research_fail = build_subagent_steer_at(
            &job("j1", "research", "c"),
            &json!({"brief": "Research failed: API down", "sources": []}),
            1,
        );
        let demo_fail = build_subagent_steer_at(
            &job("j2", "demo", "c"),
            &json!({"title": "T", "html": "", "tested": true, "notes": "FAILED: boom"}),
            1,
        );
        let visual_fail = build_subagent_steer_at(
            &job("j3", "visual", "c"),
            &json!({"svg": "", "notes": "FAILED: boom"}),
            1,
        );
        for steer in [&research_fail, &demo_fail, &visual_fail] {
            assert!(!steer["content"]
                .as_str()
                .unwrap()
                .contains("rendered in the lesson"));
        }
        assert!(research_fail["content"]
            .as_str()
            .unwrap()
            .contains("flag the uncertainty"));
        assert_eq!(
            research_fail["content"],
            "Research failed: API down\n\nContinue with what you can establish and flag the uncertainty to the learner."
        );
        assert_eq!(
            demo_fail["content"],
            "The demo \"T\" could not be built: FAILED: boom. Fall back to explaining in prose; if the brief was the problem, re-call demo with a tighter one."
        );
        assert_eq!(
            visual_fail["content"],
            "The figure could not be made: FAILED: boom. Fall back to prose or mermaid, or re-call visual with a tighter brief."
        );

        let pdf = json!({"path": "/tmp/doc.pdf", "question": "q?", "brief": "The formula is on p. 2.", "pagesRead": [2], "pagesConsulted": [1, 2]});
        let ok = build_subagent_steer_at(&job("jp", "pdf", "cp"), &pdf, 1);
        assert!(ok["content"].as_str().unwrap().contains("page citations"));
        assert!(ok["content"]
            .as_str()
            .unwrap()
            .contains("The formula is on p. 2."));
        assert_eq!(
            ok["content"],
            "PDF reading complete \u{2014} the reader's brief on \"/tmp/doc.pdf\" follows, with page citations. Weave it into the lesson and cite pages when you use it:\n\nThe formula is on p. 2."
        );
        assert_eq!(ok["details"]["kind"], "pdf");
        assert_eq!(ok["details"]["result"], pdf);
        let fail = build_subagent_steer_at(
            &job("jf", "pdf", "cf"),
            &json!({"path": "/tmp/doc.pdf", "brief": "PDF failed: unreadable"}),
            1,
        );
        assert!(fail["content"].as_str().unwrap().contains("flag the gap"));

        // Success shapes for demo/visual, incl. the annotated-image fork.
        let demo_ok = build_subagent_steer_at(
            &job("jd", "demo", "c"),
            &json!({"title": "T", "html": "<html/>", "tested": true, "notes": "ok"}),
            1,
        );
        assert_eq!(
            demo_ok["content"],
            "The demo \"T\" is built, headlessly tested, and rendered in the lesson. Builder notes: ok.\nTeach with it \u{2014} reference its controls by name and point the learner at what to try."
        );
        let visual_ok =
            build_subagent_steer_at(&job("jv", "visual", "c"), &json!({"svg": "<svg/>"}), 1);
        assert_eq!(
            visual_ok["content"],
            "The figure is drawn, verified by inspection, and rendered in the lesson. Maker notes: (none).\nReference its elements as you teach."
        );
        let annotated = build_subagent_steer_at(
            &job("jv2", "visual", "c"),
            &json!({"svg": "<svg/>", "image": {"path": "/p.png", "snapshotId": "s1"}}),
            1,
        );
        assert!(annotated["content"]
            .as_str()
            .unwrap()
            .starts_with("The annotated image is drawn"));
        // Plugin steers carry the presentation text verbatim.
        let plugin = build_subagent_steer_at(
            &job("jpl", "plugin", "c"),
            &json!({"text": "done text", "outcome": {"status": "failed"}}),
            1,
        );
        assert_eq!(
            plugin["content"], "done text",
            "plugin text rides verbatim even on failure"
        );
    }

    // parity: learnharness/src/core/contracts/jobs.ts:338-349
    #[test]
    fn set_steer_ui_inverted_is_pure_and_demo_visual_only() {
        let demo = json!({"title": "T", "html": "<html/>", "tested": true});
        let steer = build_subagent_steer_at(&job("job_d", "demo", "c"), &demo, 1);
        let research = build_subagent_steer_at(
            &job("job_r", "research", "c"),
            &json!({"brief": "B", "sources": []}),
            1,
        );
        let messages = vec![steer.clone(), research.clone()];

        let flipped = set_steer_ui_inverted(&messages, "steer_job_d", true);
        assert_eq!(flipped[0]["details"]["ui"]["inverted"], true);
        assert_eq!(messages[0], steer, "pure: the input array is untouched");
        assert_eq!(flipped[1], research, "research steers are not invertible");

        // Missing id and non-steer messages are no-ops.
        assert_eq!(
            set_steer_ui_inverted(&messages, "steer_missing", true),
            messages
        );
        assert_eq!(
            set_steer_ui_inverted(&messages, "steer_job_r", true),
            messages
        );

        // Existing ui keys ride along; inverted flips in place.
        let mut with_ui = steer.clone();
        with_ui["details"]["ui"] = json!({"inverted": false, "other": 1});
        let flipped = set_steer_ui_inverted(&[with_ui], "steer_job_d", true);
        assert_eq!(
            flipped[0]["details"]["ui"],
            json!({"inverted": true, "other": 1})
        );
    }

    // parity: learnharness/src/core/contracts/jobs.ts:34-85 — accessors
    // over a saved-shaped record, unknown fields preserved.
    #[test]
    fn job_record_accessors_and_usage_round_trip() {
        let record: JobRecord = serde_json::from_value(json!({
            "id": "job_1", "kind": "plugin", "chatId": "chat_1", "toolCallId": "call_1",
            "input": {"brief": "b"}, "status": "done", "activity": "finished",
            "createdAt": "2026-01-01T00:00:00.000Z", "updatedAt": "2026-01-01T00:01:00.000Z",
            "delivery": {"kind": "result", "status": "pending"},
            "usage": {"model": "openrouter:m", "inputTokens": 10, "steps": 2, "futureUsage": 1},
            "result": {"text": "t"},
            "plugin": {"pluginId": "p1", "toolName": "task", "workerId": "w1", "requestId": "r1"},
            "futureTop": true
        }))
        .unwrap();
        assert_eq!(record.id(), "job_1");
        assert_eq!(record.kind(), "plugin");
        assert!(!is_builtin_job_kind(record.kind()));
        assert!(is_builtin_job_kind("research"));
        assert_eq!(record.chat_id(), "chat_1");
        assert_eq!(record.tool_call_id(), "call_1");
        assert_eq!(record.status(), "done");
        assert_eq!(record.activity(), "finished");
        assert_eq!(record.input(), Some(&json!({"brief": "b"})));
        assert_eq!(record.result(), Some(&json!({"text": "t"})));
        assert_eq!(record.error(), None);
        assert_eq!(
            record.delivery(),
            Some(Delivery {
                kind: DeliveryKind::Result,
                status: DeliveryStatus::Pending
            })
        );
        let usage = record.usage().unwrap();
        assert_eq!(usage.model, "openrouter:m");
        assert_eq!(usage.input_tokens, Some(10.0));
        assert_eq!(usage.output_tokens, None);
        assert_eq!(usage.extra.get("futureUsage"), Some(&json!(1)));
        assert!(record.plugin_present());
        assert_eq!(record.plugin().unwrap().plugin_id, "p1");
        // Unknown top-level fields survive a serialize round trip.
        let back = serde_json::to_value(&record).unwrap();
        assert_eq!(back["futureTop"], true);
        assert_eq!(
            back["delivery"],
            json!({"kind": "result", "status": "pending"})
        );
    }

    // parity: learnharness/src/agent/subagents/runner.ts:588-606 — brief
    // links win over fetched URLs; dedupe; cap 10; http(s) only.
    #[test]
    fn parse_sources_brief_links_win_dedupe_and_cap() {
        let fetched = vec!["https://fetched.test/a".to_string()];
        let brief = "See [Docs](https://x.test/docs) and [Again](https://x.test/docs) \
                     and [](https://x.test/blank) and [ spaced ](https://x.test/s) \
                     and [Ftp](ftp://x.test/f)";
        let sources = parse_sources(brief, &fetched);
        assert_eq!(
            sources,
            vec![
                json!({"title": "Docs", "url": "https://x.test/docs"}),
                json!({"title": "spaced", "url": "https://x.test/s"}),
            ],
            "fetched URLs never consulted when the brief cites links"
        );

        let mut many = String::new();
        for n in 0..12 {
            many.push_str(&format!("[t{n}](https://x.test/{n}) "));
        }
        let sources = parse_sources(&many, &[]);
        assert_eq!(sources.len(), 10, "cap 10 (runner.ts:605)");
        assert_eq!(sources[0]["url"], "https://x.test/0");
        assert_eq!(sources[9]["url"], "https://x.test/9");
    }

    // parity: runner.ts:598-603 — fetched fallback with host titles.
    #[test]
    fn parse_sources_fetched_fallback_filters_and_dedupes() {
        let fetched = vec![
            "https://www.sigmajs.org/docs".to_string(),
            "https://www.sigmajs.org/docs".to_string(),
            "ftp://files.test/x".to_string(),
            "notaurl".to_string(),
            "https://example.com/a?b=1".to_string(),
        ];
        let sources = parse_sources("no links here", &fetched);
        assert_eq!(
            sources,
            vec![
                json!({"title": "www.sigmajs.org", "url": "https://www.sigmajs.org/docs"}),
                json!({"title": "example.com", "url": "https://example.com/a?b=1"}),
            ]
        );
        assert!(parse_sources("", &[]).is_empty());
        assert!(is_web_source_url("http://x.test"));
        assert!(!is_web_source_url("https://"));
        assert!(!is_web_source_url("https://exa mple.com"));
        assert!(!is_web_source_url("//x.test/path"));
        assert_eq!(host_of(""), "(no url)");
        assert_eq!(host_of("https://user@x.test:8080/p"), "x.test");
        assert_eq!(host_of("garbage"), "garbage");
    }
}
