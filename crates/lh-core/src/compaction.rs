//! COMPACTION pure core: token estimation, the cut walk, the marker,
//! and the summarizer-input serialization. TS: `src/core/compaction.ts`
//! (445 lines) and the header in `src/core/contracts/chat.ts:273-274`.
//! Spec 03 §6.1.
//!
//! THE CONTRACT: full history stays persisted — only the model-facing
//! projection (`lh_agent::to_llm_messages`) is cut, by the marker built
//! here. Token estimation follows pi's law: anchor on the last
//! assistant's provider-reported usage, chars/4 only for the tail.
//! All lengths are UTF-16 code-unit counts (JS `.length`), exactly as
//! the TS heuristic measures them — except the two noted JS-string
//! slicing edges (surrogate splits degrade lossily; see code).

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::citations::citations_to_readable_text;
use crate::plan::{derive_plan_statuses_lh, derived_node_status, PlanTree};
use crate::settings::DEFAULT_COMPACTION_THRESHOLD_TOKENS;

/// Kept-recent tail budget (pi's default, owner-approved 2026-10-05).
/// TS: `KEEP_RECENT_TOKENS` in `src/core/compaction.ts:50`.
pub const KEEP_RECENT_TOKENS: u64 = 20_000;

/// The reserve subtracted from the model's contextWindow when the
/// window (not the user's threshold) is the binding constraint.
/// TS: `COMPACTION_RESERVE_TOKENS` in `src/core/compaction.ts:54`.
pub const COMPACTION_RESERVE_TOKENS: u64 = 16_384;

/// Tool-result truncation (UTF-16 units) when serializing the span for
/// the summarizer. TS: `SUMMARY_TOOL_RESULT_TRUNCATE` in
/// `src/core/compaction.ts:62` (unexported there; kept visible here).
pub const SUMMARY_TOOL_RESULT_TRUNCATE: usize = 2_000;

/// Fixed per-image char allowance in the heuristic. TS:
/// `ESTIMATED_IMAGE_CHARS` in `src/core/compaction.ts:132`.
pub const ESTIMATED_IMAGE_CHARS: usize = 4_800;

/// The compaction marker's model-facing header; marker content is this
/// header + `\n\n` + summary. TS: `COMPACTED_HISTORY_HEADER` in
/// `src/core/contracts/chat.ts:273-274`.
pub const COMPACTED_HISTORY_HEADER: &str = "[SESSION HISTORY COMPACTED] The transcript before this point was summarized to fit the context window; the summary below replaces it. Everything after this message is the verbatim recent transcript.";

/// JS string length: UTF-16 code units. TS measures every `.length`.
pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Request identity for the reasoning-aware estimate. TS passes a Pi
/// `Model` (`{api, provider, id}`); lh-core must not depend on
/// lh-pi-protocol, so the identity travels as this plain triple.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelIdentity {
    pub api: String,
    pub provider: String,
    pub id: String,
}

/// Context tokens from a provider-reported usage block — the most
/// honest measure of what the last request carried. Mirrors pi's
/// `calculateContextTokens` (`compaction.ts:69-80`), including the JS
/// `||` fallthrough: a `totalTokens` of 0 (or absent) charges
/// input+output+cacheRead+cacheWrite instead.
pub fn calculate_context_tokens(usage: &Value) -> f64 {
    let total = usage.get("totalTokens").and_then(Value::as_f64);
    if let Some(total) = total {
        // JS `||`: 0 and NaN fall through; negatives are truthy.
        if total != 0.0 && !total.is_nan() {
            return total;
        }
    }
    let field = |key: &str| usage.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    field("input") + field("output") + field("cacheRead") + field("cacheWrite")
}

/// The TS `JSON.stringify` length of a value (UTF-16 units). Note the
/// escape divergence: serde_json and V8 agree on the compact grammar
/// used here except number formatting (e.g. `1e+21` vs `1e21`) and
/// lone-surrogate handling (impossible in Rust strings) — lengths are
/// identical for the persisted record shapes compaction estimates.
fn json_utf16_len(value: &Value) -> usize {
    serde_json::to_string(value).map_or(0, |s| utf16_len(&s))
}

/// Text chars of non-assistant content (`textCharsOfContent`,
/// `compaction.ts:133-143`): string content counts whole; in arrays,
/// string blocks count, `text` blocks count their text, and each
/// `image` block counts the fixed allowance.
fn text_chars_of_content(content: &Value) -> usize {
    match content {
        Value::String(s) => utf16_len(s),
        Value::Array(blocks) => {
            let mut chars = 0;
            for block in blocks {
                match block {
                    Value::String(s) => chars += utf16_len(s),
                    _ => match block.get("type").and_then(Value::as_str) {
                        Some("image") => chars += ESTIMATED_IMAGE_CHARS,
                        Some("text") => {
                            chars += block
                                .get("text")
                                .and_then(Value::as_str)
                                .map_or(0, utf16_len)
                        }
                        _ => {}
                    },
                }
            }
            chars
        }
        _ => 0,
    }
}

/// Pi 1.4.0's heuristic (`estimateMessageTokens`, `compaction.ts:89-128`):
/// text + readable thinking + toolCall name/args for assistants;
/// content text plus the fixed image allowance for other roles. The
/// `thinkingSignature` ciphertext is NEVER measured. Supplying a
/// `model` opts into the same-model OpenAI-Responses output-usage
/// floor: when the replay includes opaque signed reasoning, charge
/// the response's `output` once (never its ciphertext length or its
/// context-wide input/total usage).
pub fn estimate_message_tokens(message: &Value, model: Option<&ModelIdentity>) -> u64 {
    let role = message.get("role").and_then(Value::as_str).unwrap_or("");
    let content = message.get("content").cloned().unwrap_or(Value::Null);
    let chars: usize;
    if role == "assistant" {
        let mut chars_acc = 0usize;
        let mut has_signed_thinking = false;
        if let Value::Array(blocks) = &content {
            for block in blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        chars_acc += block
                            .get("text")
                            .and_then(Value::as_str)
                            .map_or(0, utf16_len);
                    }
                    Some("thinking") => {
                        chars_acc += block
                            .get("thinking")
                            .and_then(Value::as_str)
                            .map_or(0, utf16_len);
                        has_signed_thinking |= block
                            .get("thinkingSignature")
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.is_empty());
                    }
                    Some("toolCall") => {
                        chars_acc += block
                            .get("name")
                            .and_then(Value::as_str)
                            .map_or(0, utf16_len);
                        // `JSON.stringify(block.arguments ?? {})`.
                        let args = block.get("arguments").unwrap_or(&Value::Null);
                        chars_acc += if args.is_null() {
                            utf16_len("{}")
                        } else {
                            json_utf16_len(args)
                        };
                    }
                    _ => {}
                }
            }
        }
        // Same-model Responses replay: `output` is a replay-size proxy,
        // charged once when the response carries signed thinking.
        if let Some(model) = model {
            let stop_reason = message.get("stopReason").and_then(Value::as_str);
            if model.api == "openai-responses"
                && message.get("api").and_then(Value::as_str) == Some(model.api.as_str())
                && message.get("provider").and_then(Value::as_str) == Some(model.provider.as_str())
                && message.get("model").and_then(Value::as_str) == Some(model.id.as_str())
                && has_signed_thinking
                && stop_reason != Some("error")
                && stop_reason != Some("aborted")
            {
                if let Some(output) = message
                    .get("usage")
                    .and_then(|u| u.get("output"))
                    .and_then(Value::as_f64)
                    .filter(|v| {
                        v.is_finite()
                            && v.fract() == 0.0
                            && *v > 0.0
                            && *v <= 9_007_199_254_740_991.0
                    })
                {
                    let heuristic = chars_acc.div_ceil(4) as u64;
                    return heuristic.max(output as u64);
                }
            }
        }
        chars = chars_acc;
    } else {
        let mut chars_acc = text_chars_of_content(&content);
        if role == "system" {
            if let Some(sections) = message.get("sections").and_then(Value::as_object) {
                for section in sections.values() {
                    chars_acc += section.as_str().map_or(0, utf16_len);
                }
            }
            if let Some(tools_added) = message.get("toolsAdded") {
                // JS truthiness: null/false are the only falsy containers here.
                if !matches!(tools_added, Value::Null | Value::Bool(false)) {
                    chars_acc += json_utf16_len(tools_added);
                }
            }
        }
        chars = chars_acc;
    }
    chars.div_ceil(4) as u64
}

/// The newest assistant message carrying VALID provider-reported usage
/// (skip aborted/error and all-zero usage). The scan STOPS at the
/// newest compaction marker: pre-cut usage described the pre-cut
/// context and is not a valid anchor. `compaction.ts:153-166`.
pub fn last_assistant_usage_index(messages: &[Value]) -> Option<usize> {
    for i in (0..messages.len()).rev() {
        let m = &messages[i];
        let role = m.get("role").and_then(Value::as_str).unwrap_or("");
        if role == "custom" && m.get("customType").and_then(Value::as_str) == Some("compaction") {
            return None;
        }
        if role != "assistant" {
            continue;
        }
        let stop_reason = m.get("stopReason").and_then(Value::as_str);
        if stop_reason == Some("aborted") || stop_reason == Some("error") {
            continue;
        }
        let usage = m.get("usage").cloned().unwrap_or(Value::Null);
        if calculate_context_tokens(&usage) == 0.0 {
            continue;
        }
        return Some(i);
    }
    None
}

/// The trigger estimate, TS-shaped. TS: `ContextTokenEstimate` in
/// `src/core/compaction.ts:168-178`.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextTokenEstimate {
    /// The estimate the trigger compares against the threshold.
    pub tokens: f64,
    /// Provider-reported tokens from the usage anchor (0 unanchored).
    pub usage_tokens: f64,
    /// chars/4-estimated tokens after the anchor (or everything).
    pub trailing_tokens: f64,
    /// Index of the usage anchor, or `None` (diagnostics).
    pub last_usage_index: Option<usize>,
}

/// THE trigger estimator (`estimateContextTokens`,
/// `compaction.ts:186-201`): anchor on the last assistant usage and
/// chars/4-estimate ONLY what was appended after it.
pub fn estimate_context_tokens(
    messages: &[Value],
    model: Option<&ModelIdentity>,
) -> ContextTokenEstimate {
    match last_assistant_usage_index(messages) {
        None => {
            let trailing: u64 = messages
                .iter()
                .map(|m| estimate_message_tokens(m, model))
                .sum();
            ContextTokenEstimate {
                tokens: trailing as f64,
                usage_tokens: 0.0,
                trailing_tokens: trailing as f64,
                last_usage_index: None,
            }
        }
        Some(anchor) => {
            let usage_tokens = calculate_context_tokens(&messages[anchor]["usage"]);
            let trailing: u64 = messages[anchor + 1..]
                .iter()
                .map(|m| estimate_message_tokens(m, model))
                .sum();
            ContextTokenEstimate {
                tokens: usage_tokens + trailing as f64,
                usage_tokens,
                trailing_tokens: trailing as f64,
                last_usage_index: Some(anchor),
            }
        }
    }
}

/// Estimate a whole message list (`estimateTokens`, `compaction.ts:204-208`).
pub fn estimate_tokens(messages: &[Value], model: Option<&ModelIdentity>) -> u64 {
    messages
        .iter()
        .map(|m| estimate_message_tokens(m, model))
        .sum()
}

/// Model-visible entry adapter for the cut port: compaction entries
/// are boundaries, UI-only markers have no context. Returns `None`
/// for the entries `cutMessage` nulls (`compaction.ts:215-220`):
/// compaction/plan-block/problem-dismissed markers and the empty
/// side-question; toolResults keep `Some` but are never candidates.
fn cut_message(message: &Value) -> Option<&Value> {
    if message.get("role").and_then(Value::as_str) != Some("custom") {
        return Some(message);
    }
    let custom_type = message
        .get("customType")
        .and_then(Value::as_str)
        .unwrap_or("");
    if matches!(
        custom_type,
        "compaction" | "plan-block" | "problem-dismissed"
    ) {
        return None;
    }
    if custom_type == "side-question"
        && message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .is_empty()
    {
        return None;
    }
    Some(message)
}

/// Local port of pi-coding-agent 1.4.0 `findCutPoint` as adopted at
/// `compaction.ts:230-260`: walk backwards to >= budget, then choose
/// the nearest valid cut AT OR AFTER that entry. If oversized trailing
/// results exhaust the budget, retain their preceding assistant call,
/// not the entire session. A zero/no-progress cut drops nothing; the
/// server separately refuses `cut <= previousKept` (anti-churn).
pub fn compaction_cut_index(
    messages: &[Value],
    keep_recent_tokens: u64,
    model: Option<&ModelIdentity>,
) -> usize {
    let previous_kept = match active_compaction_index(messages) {
        Some(idx) => kept_index_for(messages, &messages[idx]),
        None => -1,
    };
    let start = previous_kept.max(0) as usize;
    let points: Vec<usize> = (start..messages.len())
        .filter(|&i| {
            cut_message(&messages[i]).is_some_and(|m| {
                matches!(
                    m.get("role").and_then(Value::as_str),
                    Some("user" | "assistant" | "custom")
                )
            })
        })
        .collect();
    if points.is_empty() {
        return start;
    }
    let mut cut = points[0];
    let mut accumulated: u64 = 0;
    for i in (start..messages.len()).rev() {
        let tokens = cut_message(&messages[i]).map_or(0, |m| estimate_message_tokens(m, model));
        if tokens == 0 {
            continue;
        }
        accumulated += tokens;
        if accumulated >= keep_recent_tokens {
            cut = points
                .iter()
                .copied()
                .find(|&candidate| candidate >= i)
                .unwrap_or(*points.last().unwrap());
            break;
        }
    }
    // Preserve adjacent non-context metadata, but never walk backwards
    // across a previous compaction entry.
    while cut > start {
        let before = &messages[cut - 1];
        let is_compaction = before.get("role").and_then(Value::as_str) == Some("custom")
            && before.get("customType").and_then(Value::as_str) == Some("compaction");
        if is_compaction || cut_message(before).is_some() {
            break;
        }
        cut -= 1;
    }
    cut
}

/// The compaction marker's details (UI payload — never model-visible).
/// TS: `CompactionDetails` in `src/core/compaction.ts:266-278`;
/// unknown fields survive via `extra`, as with `TurnUsage`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CompactionDetails {
    /// Record id of the first KEPT message.
    pub first_kept_message_id: String,
    /// The estimated context tokens that triggered this compaction.
    pub tokens_before: f64,
    /// `provider:id` of the summarizer model (provenance only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// ISO timestamp of the compaction moment.
    pub at: String,
    /// Fields this build does not know yet; preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for CompactionDetails {
    fn default() -> Self {
        Self {
            first_kept_message_id: String::new(),
            tokens_before: 0.0,
            model: None,
            at: String::new(),
            extra: Map::new(),
        }
    }
}

/// Parse a marker's typed details. `None` unless `details` is an
/// object whose `firstKeptMessageId` is a string (the active-scan
/// rule); other fields degrade like the TS casts (numbers default 0).
pub fn compaction_details(marker: &Value) -> Option<CompactionDetails> {
    let details = marker.get("details")?;
    let obj = details.as_object()?;
    if !obj.get("firstKeptMessageId").is_some_and(Value::is_string) {
        return None;
    }
    let mut extra = obj.clone();
    extra.shift_remove("firstKeptMessageId");
    extra.shift_remove("tokensBefore");
    extra.shift_remove("model");
    extra.shift_remove("at");
    Some(CompactionDetails {
        first_kept_message_id: obj["firstKeptMessageId"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        tokens_before: obj
            .get("tokensBefore")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        model: obj.get("model").and_then(Value::as_str).map(str::to_string),
        at: obj
            .get("at")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        extra,
    })
}

/// Output form of a details number: integral values serialize as JS
/// integers (`180000`, not `180000.0`).
fn js_number(n: f64) -> Value {
    if n.is_finite() && n.fract() == 0.0 {
        if n >= i64::MIN as f64 && n <= i64::MAX as f64 {
            return json!(n as i64);
        }
        if n >= 0.0 && n <= u64::MAX as f64 {
            return json!(n as u64);
        }
    }
    json!(n)
}

/// The newest compaction marker index whose details carry a string
/// `firstKeptMessageId`. Malformed markers are skipped (the scan
/// continues to older markers, as in TS); a valid marker naming a
/// missing id still wins — `kept_index_for` then reports -1.
/// TS: `activeCompactionOf` in `compaction.ts:299-312` (TS reads
/// `details.firstKeptMessageId` directly, which would throw on a
/// null-details marker; here malformed degrades to inactive instead).
pub fn active_compaction_index(messages: &[Value]) -> Option<usize> {
    for i in (0..messages.len()).rev() {
        let m = &messages[i];
        if m.get("role").and_then(Value::as_str) != Some("custom") {
            continue;
        }
        if m.get("customType").and_then(Value::as_str) != Some("compaction") {
            continue;
        }
        if m.get("details")
            .and_then(|d| d.get("firstKeptMessageId"))
            .is_some_and(Value::is_string)
        {
            return Some(i);
        }
    }
    None
}

/// The active marker value (see [`active_compaction_index`]).
/// TS: `activeCompactionOf` in `compaction.ts:299-312`.
pub fn active_compaction_of(messages: &[Value]) -> Option<&Value> {
    active_compaction_index(messages).map(|i| &messages[i])
}

/// The index of the first KEPT message, or -1 when the marker names
/// an id that no longer exists — callers fall back to rendering
/// everything (honest degradation, never throw).
/// TS: `keptIndexFor` in `compaction.ts:317-323`.
pub fn kept_index_for(messages: &[Value], marker: &Value) -> i64 {
    let Some(id) = marker
        .get("details")
        .and_then(|d| d.get("firstKeptMessageId"))
        .and_then(Value::as_str)
    else {
        return -1;
    };
    for (i, m) in messages.iter().enumerate() {
        if m.get("id").and_then(Value::as_str) == Some(id) {
            return i as i64;
        }
    }
    -1
}

/// Build the compaction marker. Content is the FULL model-facing text
/// (header + summary, trimmed); the marker rides the record at the
/// compaction moment. TS: `newCompactionMarker` in
/// `compaction.ts:284-294` (id/timestamp minted as TS mints them).
pub fn new_compaction_marker(summary: &str, details: &CompactionDetails) -> Value {
    let mut det = serde_json::to_value(details).unwrap_or(Value::Null);
    if let Some(obj) = det.as_object_mut() {
        let before = obj
            .get("tokensBefore")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        obj.insert("tokensBefore".to_string(), js_number(before));
    }
    json!({
        "id": crate::ids::new_id("msg"),
        "role": "custom",
        "customType": "compaction",
        "content": format!("{COMPACTED_HISTORY_HEADER}\n\n{}", summary.trim()),
        "display": true,
        "details": det,
        "timestamp": crate::ids::now_ms(),
    })
}

/// JS `text.slice(0, n)` by UTF-16 units. A slice landing mid
/// surrogate pair yields a lone surrogate in JS that Rust strings
/// cannot hold; it degrades to U+FFFD (the only divergence, and only
/// for inputs no encoder produces).
fn utf16_slice(s: &str, n: usize) -> String {
    let units: Vec<u16> = s.encode_utf16().take(n).collect();
    String::from_utf16_lossy(&units)
}

fn user_content_to_summary_text(content: &Value) -> String {
    match content {
        Value::String(s) => citations_to_readable_text(s),
        Value::Array(blocks) => {
            let mut parts: Vec<String> = Vec::new();
            for block in blocks {
                match block {
                    Value::String(s) => {
                        if !s.is_empty() {
                            parts.push(citations_to_readable_text(s));
                        }
                    }
                    _ => match block.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            if let Some(text) = block.get("text").and_then(Value::as_str) {
                                if !text.is_empty() {
                                    parts.push(citations_to_readable_text(text));
                                }
                            }
                        }
                        Some("image") => parts.push("[image]".to_string()),
                        _ => {}
                    },
                }
            }
            parts.join("\n")
        }
        _ => String::new(),
    }
}

/// Serialize a message span as labeled text for the summarizer
/// (`serializeForSummary`, `compaction.ts:346-381`). Tool results
/// truncate at 2000 UTF-16 units (the kept tail carries them whole);
/// thinking blocks are the model's private scratch and are skipped.
pub fn serialize_for_summary(messages: &[Value]) -> String {
    let mut lines: Vec<String> = Vec::new();
    for m in messages {
        let role = m.get("role").and_then(Value::as_str).unwrap_or("");
        match role {
            "user" => {
                let content = m.get("content").cloned().unwrap_or(Value::Null);
                lines.push(format!(
                    "[LEARNER] {}",
                    user_content_to_summary_text(&content)
                ));
            }
            "assistant" => {
                let mut blocks: Vec<String> = Vec::new();
                if let Some(content) = m.get("content").and_then(Value::as_array) {
                    for b in content {
                        match b.get("type").and_then(Value::as_str) {
                            Some("text") => blocks.push(
                                b.get("text")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                            ),
                            Some("toolCall") => {
                                let name =
                                    b.get("name").and_then(Value::as_str).unwrap_or("undefined");
                                // JSON.stringify(undefined) → "undefined".
                                let args = match b.get("arguments") {
                                    Some(v) => serde_json::to_string(v).unwrap_or_default(),
                                    None => "undefined".to_string(),
                                };
                                blocks.push(format!("(tool call {name}: {args})"));
                            }
                            _ => {} // thinking skipped: conclusions land in text
                        }
                    }
                }
                if !blocks.is_empty() {
                    lines.push(format!("[TUTOR] {}", blocks.join("\n")));
                }
            }
            "toolResult" => {
                let text = m
                    .get("content")
                    .and_then(Value::as_array)
                    .map(|blocks| {
                        blocks
                            .iter()
                            .map(|c| {
                                if c.get("type").and_then(Value::as_str) == Some("text") {
                                    c.get("text")
                                        .and_then(Value::as_str)
                                        .unwrap_or("")
                                        .to_string()
                                } else {
                                    serde_json::to_string(c).unwrap_or_default()
                                }
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();
                let truncated = if utf16_len(&text) > SUMMARY_TOOL_RESULT_TRUNCATE {
                    format!(
                        "{}\u{2026}[truncated]",
                        utf16_slice(&text, SUMMARY_TOOL_RESULT_TRUNCATE)
                    )
                } else {
                    text
                };
                let name = m
                    .get("toolName")
                    .and_then(Value::as_str)
                    .unwrap_or("undefined");
                let error_suffix = if m.get("isError") == Some(&Value::Bool(true)) {
                    " (error)"
                } else {
                    ""
                };
                lines.push(format!("[RESULT for {name}{error_suffix}] {truncated}"));
            }
            "custom" => {
                let custom_type = m.get("customType").and_then(Value::as_str).unwrap_or("");
                if custom_type == "plan-block" {
                    continue;
                }
                let content = m.get("content").and_then(Value::as_str).unwrap_or("");
                if custom_type == "side-question" && content.is_empty() {
                    continue;
                }
                if custom_type == "side-question" {
                    lines.push(format!(
                        "[LEARNER\u{2013}HELPER CONVERSATION] {}",
                        citations_to_readable_text(content)
                    ));
                } else {
                    let body = if custom_type == "practice-thinking" {
                        citations_to_readable_text(content)
                    } else {
                        content.to_string()
                    };
                    lines.push(format!("[SYSTEM NOTE] {body}"));
                }
            }
            _ => {}
        }
    }
    lines.join("\n\n")
}

/// Render the plan dependency tree verbatim (statuses derived from
/// the transcript). Empty tree → `None` (absent section).
/// TS: `planTreeToText` in `compaction.ts:387-403`.
pub fn plan_tree_to_text(tree: Option<&PlanTree>, messages: &[Value]) -> Option<String> {
    let tree = tree?;
    if tree.nodes.is_empty() {
        return None;
    }
    let statuses = derive_plan_statuses_lh(tree, messages);
    let mut lines: Vec<String> = Vec::new();
    for node in &tree.nodes {
        let status = derived_node_status(&statuses, &node.id).as_str();
        let summary = node
            .summary
            .as_deref()
            .map_or(String::new(), |s| format!(" \u{2014} {s}"));
        lines.push(format!(
            "- [{status}] {} ({}){summary}",
            node.title, node.id
        ));
    }
    for edge in &tree.edges {
        let from = tree.nodes.iter().find(|n| n.id == edge.from);
        let to = tree.nodes.iter().find(|n| n.id == edge.to);
        if let (Some(from), Some(to)) = (from, to) {
            lines.push(format!(
                "- {} \u{2192} {} ({} \u{2192} {})",
                from.title, to.title, from.id, to.id
            ));
        }
    }
    Some(lines.join("\n"))
}

/// The summarizer prompt (`buildCompactionPrompt`,
/// `compaction.ts:412-445`). The `kind` parameter mirrors the TS
/// signature for structural parity; the TS template body never reads
/// it, so neither does this port.
pub fn build_compaction_prompt(
    span_text: &str,
    plan_tree_text: Option<&str>,
    kind: &str,
) -> String {
    let _ = kind;
    let plan_section =
        plan_tree_text.unwrap_or("No plan tree exists in this session (nothing was persisted).");
    format!(
        "You are compacting the earlier part of a tutoring session \u{2014} writing the summary your future self will read INSTEAD of that transcript. Everything before the cut is replaced by what you write; everything after stays verbatim. The learner's transcript below labels the learner as [LEARNER], the tutoring agent as [TUTOR], tool traffic as [RESULT \u{2026}]/[SYSTEM NOTE].\n\nWrite the summary with EXACTLY these sections, in this order:\n\n## The learner's understanding\nThe most detailed picture you can give of what this learner knows and how that EVOLVED across the session: what they answered and how well (quiz outcomes, correct reasoning, mistakes), their stated or displayed confidence, misconceptions that surfaced, which were corrected and which still stand. This section carries the most weight \u{2014} future teaching decisions hang on it.\n\n## The teaching arc\nHow the session progressed: what was covered and in what order, which explanations landed and which didn't, how the learner responded, where the momentum went. Include probe-phase findings if present.\n\n## The plan dependency tree\nReproduce the session's current plan tree verbatim from the structure below \u{2014} do not drop nodes, edges, or statuses.\n\n{plan_section}\n\n## The current moment\nWhat is happening RIGHT NOW at the cut: any question or problem awaiting the learner's answer, any commitment the agent has made that a later turn must honor, and the immediate next step.\n\nRules: no praise, no filler, no speculation beyond the transcript. Every claim about the learner must be traceable to what they actually said or answered. Keep every identifier (proposition ids, node ids, file paths) exact.\n\nTRANSCRIPT TO SUMMARIZE:\n\n{span_text}"
    )
}

/// Resolve the effective trigger: `min(setting ?? 150_000,
/// max(window - COMPACTION_RESERVE_TOKENS, 1))`; unknown window →
/// the setting alone. TS: `effectiveThresholdTokens` in
/// `src/server/compaction.ts:154-158`.
pub fn effective_threshold_tokens(setting: Option<u64>, window: Option<u64>) -> u64 {
    let setting = setting.unwrap_or(DEFAULT_COMPACTION_THRESHOLD_TOKENS);
    match window {
        None => setting,
        Some(window) => setting.min(window.saturating_sub(COMPACTION_RESERVE_TOKENS).max(1)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::citations::serialize_citation;
    use crate::plan::{PlanEdge, PlanNode, PlanTree};
    use serde_json::json;

    fn user(id: &str, content: Value) -> Value {
        json!({"id": id, "role": "user", "content": content, "timestamp": 1})
    }

    fn big(id: &str, kb: usize) -> Value {
        user(id, json!(format!("{id}: {}", "x".repeat(kb * 1024))))
    }

    fn assistant_text(id: &str, text: &str) -> Value {
        json!({"id": id, "role": "assistant", "content": [{"type": "text", "text": text}], "timestamp": 1})
    }

    fn assistant_with_call(id: &str, call_id: &str) -> Value {
        json!({"id": id, "role": "assistant", "content": [
            {"type": "text", "text": "Let me quiz you."},
            {"type": "toolCall", "id": call_id, "name": "quiz", "arguments": {"question": "Q?"}}
        ], "timestamp": 1})
    }

    fn result_for(call_id: &str, text: &str) -> Value {
        json!({"id": format!("r_{call_id}"), "role": "toolResult", "toolCallId": call_id,
               "toolName": "quiz", "content": [{"type": "text", "text": text}], "isError": false, "timestamp": 2})
    }

    fn usage_assistant(id: &str, total: u64, aborted: bool) -> Value {
        json!({"id": id, "role": "assistant", "content": [{"type": "text", "text": "ok"}],
               "usage": {"input": total - 10, "output": 10, "cacheRead": 0, "cacheWrite": 0,
                         "reasoning": 0, "totalTokens": total,
                         "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
               "stopReason": if aborted { "aborted" } else { "toolUse" }, "timestamp": 1})
    }

    fn details(first_kept: &str, tokens_before: f64) -> CompactionDetails {
        CompactionDetails {
            first_kept_message_id: first_kept.to_string(),
            tokens_before,
            model: None,
            at: "2026-10-05T00:00:00.000Z".to_string(),
            extra: Map::new(),
        }
    }

    // parity: learnharness/tests/compaction.test.ts:69-147 — spec 03 §6.1
    #[test]
    fn anchored_estimation_follows_pi_law() {
        let msgs = vec![
            user("m0", json!("x".repeat(400_000))),
            usage_assistant("a1", 30_000, false),
            user("m2", json!("y".repeat(4_000))),
        ];
        let est = estimate_context_tokens(&msgs, None);
        assert_eq!(est.last_usage_index, Some(1));
        assert_eq!(est.usage_tokens, 30_000.0);
        assert_eq!(est.trailing_tokens, 1_000.0);
        assert_eq!(est.tokens, 31_000.0);

        // Skips aborted and all-zero-usage assistants.
        let zero = json!({"id": "a3", "role": "assistant", "content": [{"type": "text", "text": "ok"}],
                          "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0},
                          "stopReason": "toolUse", "timestamp": 1});
        let msgs = vec![
            usage_assistant("a1", 30_000, false),
            usage_assistant("a2", 99_999, true),
            zero,
        ];
        let est = estimate_context_tokens(&msgs, None);
        assert_eq!(est.last_usage_index, Some(0));
        assert_eq!(
            est.tokens,
            30_000.0
                + estimate_message_tokens(&msgs[1], None) as f64
                + estimate_message_tokens(&msgs[2], None) as f64
        );

        // The newest compaction marker invalidates every anchor behind it.
        let marker = new_compaction_marker("summary text", &details("m1", 500_000.0));
        let msgs = vec![
            usage_assistant("a1", 500_000, false),
            marker.clone(),
            user("k", json!("kept tail")),
        ];
        assert_eq!(estimate_context_tokens(&msgs, None).last_usage_index, None);

        // Unanchored: the plain heuristic over everything.
        let msgs = vec![big("m1", 4), big("m2", 4)];
        let est = estimate_context_tokens(&msgs, None);
        assert_eq!(est.last_usage_index, None);
        assert_eq!(est.tokens, estimate_tokens(&msgs, None) as f64);
    }

    // parity: learnharness/tests/compaction.test.ts:124-147 — spec 03 §6.1
    #[test]
    fn estimate_counts_wire_text_only() {
        let m = json!({"id": "a1", "role": "assistant", "content": [
                {"type": "text", "text": "x".repeat(400)},
                {"type": "thinking", "thinking": "y".repeat(800), "thinkingSignature": "sig"},
                {"type": "toolCall", "id": "c1", "name": "quiz", "arguments": {"q": "z".repeat(200)}}
            ], "usage": {"input": 9_999_999, "output": 1, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 10_000_000},
            "responseId": "r".repeat(300), "timestamp": 1});
        let args_len = serde_json::to_string(&json!({"q": "z".repeat(200)}))
            .unwrap()
            .len();
        let expected = (400 + 800 + 4 + args_len).div_ceil(4) as u64;
        assert_eq!(estimate_message_tokens(&m, None), expected);

        assert_eq!(
            calculate_context_tokens(&json!({"totalTokens": 42, "input": 1, "output": 2})),
            42.0
        );
        assert_eq!(
            calculate_context_tokens(
                &json!({"input": 10, "output": 5, "cacheRead": 3, "cacheWrite": 2})
            ),
            20.0
        );
        assert_eq!(calculate_context_tokens(&json!({})), 0.0);
        // The `||` fallthrough: totalTokens 0 charges the field sum.
        assert_eq!(
            calculate_context_tokens(&json!({"totalTokens": 0, "input": 10, "output": 5})),
            15.0
        );
    }

    // parity: learnharness/tests/compaction.test.ts:151-189 — spec 03 §6.1
    #[test]
    fn cut_walk_keeps_budget_and_never_splits_pairs() {
        let messages = vec![
            big("m1", 8),
            big("m2", 8),
            big("m3", 8),
            big("m4", 8),
            user("m5", json!("recent")),
        ];
        let cut = compaction_cut_index(&messages, 4_500, None);
        let content = messages[cut]["content"].as_str().unwrap();
        assert!(content.starts_with("m2"), "cut at {cut}: {content:.8}");

        let messages = vec![
            big("m1", 8),
            big("m2", 8),
            assistant_with_call("a1", "call_1"),
            result_for("call_1", "correct"),
            big("m3", 8),
            big("m4", 8),
        ];
        let budget = estimate_tokens(&messages[4..], None) + 1;
        assert_eq!(compaction_cut_index(&messages, budget, None), 4);
        let kept: Vec<&str> = messages[4..]
            .iter()
            .filter_map(|m| m["id"].as_str())
            .collect();
        assert!(!kept.contains(&"a1") && !kept.contains(&"r_call_1"));

        // A pending question call always survives.
        let messages = vec![
            big("m1", 8),
            big("m2", 8),
            big("m3", 8),
            assistant_with_call("a_pending", "call_p"),
        ];
        let cut = compaction_cut_index(&messages, 100, None);
        assert!(messages[cut..].iter().any(|m| m["id"] == "a_pending"));

        // Whole history within budget keeps everything.
        assert_eq!(
            compaction_cut_index(&[user("m1", json!("hi"))], 100, None),
            0
        );
    }

    // parity: learnharness/tests/compaction-native-parity.test.ts:20-38
    // (9-case table verbatim) — spec 03 §6.1
    #[test]
    fn native_parity_table_matches_published_golden() {
        let serial = std::cell::Cell::new(0);
        let next = |prefix: &str| {
            serial.set(serial.get() + 1);
            format!("{prefix}{}", serial.get())
        };
        let user = |chars: usize| json!({"id": next("u"), "role": "user", "content": "u".repeat(chars), "timestamp": 1});
        let assistant = |chars: usize| {
            json!({"id": next("a"), "role": "assistant",
                   "content": [{"type": "text", "text": "a".repeat(chars)}], "timestamp": 1})
        };
        let call = |chars: usize| {
            json!({"id": next("a"), "role": "assistant", "content": [
                {"type": "text", "text": "a".repeat(chars)},
                {"type": "toolCall", "name": "quiz", "arguments": {}, "id": "c"}
            ], "timestamp": 1})
        };
        let result = |chars: usize| {
            json!({"id": next("r"), "role": "toolResult",
                   "content": [{"type": "text", "text": "r".repeat(chars)}],
                   "toolCallId": "c", "toolName": "quiz", "isError": false, "timestamp": 1})
        };
        let image = || {
            json!({"id": next("i"), "role": "user",
                   "content": [{"type": "image", "data": "fixture", "mimeType": "image/png"}], "timestamp": 1})
        };
        let metadata = || {
            json!({"id": next("m"), "role": "custom", "customType": "plan-block",
                   "content": "invisible".repeat(1000), "display": false, "details": {}, "timestamp": 1})
        };

        let cases: Vec<(&str, Vec<Value>, u64, usize, Vec<u64>)> = vec![
            (
                "exact threshold",
                vec![user(40), user(40), user(40)],
                20,
                1,
                vec![10, 10, 10],
            ),
            (
                "under budget",
                vec![user(4), assistant(4)],
                20,
                0,
                vec![1, 1],
            ),
            (
                "split turn",
                vec![user(400), assistant(40), assistant(40)],
                15,
                1,
                vec![100, 10, 10],
            ),
            (
                "completed result boundary",
                vec![user(400), call(4), result(400), user(40)],
                30,
                3,
                vec![100, 3, 100, 10],
            ),
            (
                "oversized trailing result",
                vec![user(400), user(40), call(4), result(400)],
                30,
                2,
                vec![100, 10, 3, 100],
            ),
            (
                "multiple trailing results",
                vec![user(400), call(4), result(200), result(200)],
                30,
                1,
                vec![100, 3, 50, 50],
            ),
            (
                "image allowance",
                vec![user(400), image(), user(40)],
                1000,
                1,
                vec![100, 1200, 10],
            ),
            (
                "empty trailing text",
                vec![user(400), assistant(0), user(0)],
                30,
                0,
                vec![100, 0, 0],
            ),
            (
                "pending call",
                vec![user(400), user(400), call(4)],
                10,
                1,
                vec![100, 100, 3],
            ),
        ];
        for (name, messages, budget, expected, tokens) in &cases {
            assert_eq!(
                compaction_cut_index(messages, *budget, None),
                *expected,
                "{name}"
            );
            let got: Vec<u64> = messages
                .iter()
                .map(|m| estimate_message_tokens(m, None))
                .collect();
            assert_eq!(&got, tokens, "{name}");
        }
        // Adjacent invisible metadata stays with the cut.
        let with_meta = vec![user(400), metadata(), assistant(40), metadata(), user(40)];
        assert_eq!(
            compaction_cut_index(&with_meta, 15, None),
            1,
            "adjacent metadata"
        );
        assert_eq!(KEEP_RECENT_TOKENS, 20_000);
    }

    // parity: learnharness/tests/compaction-native-parity.test.ts:40-55
    #[test]
    fn chained_cut_and_opaque_signature_allowances() {
        let old = user("old", json!("u".repeat(400_000)));
        let kept = user("kept", json!("u".repeat(40)));
        let marker = new_compaction_marker("summary", &details("kept", 100_000.0));
        let messages = vec![
            old,
            kept,
            assistant_text("a2", &"a".repeat(40)),
            marker,
            user("last", json!("u".repeat(40))),
        ];
        assert_eq!(
            compaction_cut_index(&messages, 100, None),
            1,
            "retained tail fits; no progress"
        );
        assert_eq!(
            compaction_cut_index(&messages, 15, None),
            2,
            "old summary does not consume the budget"
        );

        // Opaque signatures remain unmeasured.
        let signed = json!({"id": "s1", "role": "assistant", "content": [
            {"type": "thinking", "thinking": "", "thinkingSignature": "opaque".repeat(100_000)}
        ], "timestamp": 1});
        assert_eq!(estimate_message_tokens(&signed, None), 0);

        // System/image allowances.
        let tools_added = json!([{"name": "fixture"}]);
        let system = json!({"role": "system", "content": [{"type": "image", "data": "fixture", "mimeType": "image/png"}],
                            "sections": {"a": "abcd"}, "toolsAdded": tools_added});
        let expected = (4_800 + 4 + serde_json::to_string(&system["toolsAdded"]).unwrap().len())
            .div_ceil(4) as u64;
        assert_eq!(estimate_message_tokens(&system, None), expected);
    }

    // parity: learnharness/tests/compaction-reasoning.test.ts:30-122
    #[test]
    fn reasoning_floor_suite() {
        let model = ModelIdentity {
            api: "openai-responses".to_string(),
            provider: "chatgpt".to_string(),
            id: "reasoning-fixture".to_string(),
        };
        let signed = |id: &str, output: u64| {
            json!({"id": id, "role": "assistant", "provider": "chatgpt", "api": "openai-responses",
                   "model": "reasoning-fixture",
                   "content": [
                       {"type": "thinking", "thinking": "", "thinkingSignature": "opaque-a"},
                       {"type": "thinking", "thinking": "", "thinkingSignature": "opaque-b"},
                       {"type": "text", "text": "answer"}
                   ],
                   "stopReason": "stop",
                   "usage": {"input": 900_000, "output": output, "cacheRead": 0, "cacheWrite": 0,
                             "totalTokens": 900_000 + output},
                   "timestamp": 1})
        };
        // Charges output once, never input/total; no identity → heuristic.
        let message = signed("signed", 8_000);
        assert_eq!(estimate_message_tokens(&message, Some(&model)), 8_000);
        assert_eq!(estimate_message_tokens(&message, None), 2);
        // A smaller output never reduces the readable-content estimate.
        assert_eq!(
            estimate_message_tokens(&signed("readable", 1), Some(&model)),
            2
        );
        // Foreign identity / unsigned / other API stay heuristic.
        for target in [
            ModelIdentity {
                id: "another-model".into(),
                ..model.clone()
            },
            ModelIdentity {
                provider: "openai".into(),
                ..model.clone()
            },
            ModelIdentity {
                api: "openai-completions".into(),
                ..model.clone()
            },
        ] {
            assert_eq!(estimate_message_tokens(&message, Some(&target)), 2);
        }
        let unsigned = json!({"id": "u", "role": "assistant", "provider": "chatgpt", "api": "openai-responses",
                              "model": "reasoning-fixture", "content": [{"type": "text", "text": "answer"}],
                              "stopReason": "stop", "usage": {"output": 8_000}, "timestamp": 1});
        assert_eq!(estimate_message_tokens(&unsigned, Some(&model)), 2);
        let other_api = {
            let mut m = signed("signed", 8_000);
            m["api"] = json!("anthropic-messages");
            m
        };
        assert_eq!(
            estimate_message_tokens(
                &other_api,
                Some(&ModelIdentity {
                    api: "anthropic-messages".into(),
                    ..model.clone()
                })
            ),
            2
        );
        // Invalid output readings never floor (missing/0/negative/fraction/
        // non-number represent TS's undefined/0/-1/0.5/NaN/Infinity/"8000";
        // MAX_SAFE+1 is 9007199254740992 as a JS number).
        for output in [
            json!(null),
            json!(0),
            json!(-1),
            json!(0.5),
            json!(9_007_199_254_740_992u64),
            json!("8000"),
        ] {
            let mut m = signed("invalid", 8_000);
            m["usage"] = json!({"output": output});
            assert_eq!(
                estimate_message_tokens(&m, Some(&model)),
                2,
                "output {output}"
            );
        }
        let mut missing = signed("invalid", 8_000);
        missing["usage"] = json!({});
        assert_eq!(estimate_message_tokens(&missing, Some(&model)), 2);
        // …while MAX_SAFE_INTEGER itself is a valid floor.
        let maxed = signed("maxed", 9_007_199_254_740_991);
        assert_eq!(
            estimate_message_tokens(&maxed, Some(&model)),
            9_007_199_254_740_991
        );
        for stop_reason in ["error", "aborted"] {
            let mut m = signed(stop_reason, 8_000);
            m["stopReason"] = json!(stop_reason);
            assert_eq!(estimate_message_tokens(&m, Some(&model)), 2);
        }
        // The cut advances for reasoning-heavy history.
        let pending = json!({"id": "pending", "role": "assistant", "provider": "chatgpt",
                             "api": "openai-responses", "model": "reasoning-fixture",
                             "content": [
                                 {"type": "thinking", "thinking": "", "thinkingSignature": "opaque-pending"},
                                 {"type": "toolCall", "id": "question", "name": "quiz", "arguments": {"question": "Q?"}}
                             ],
                             "stopReason": "toolUse", "usage": {"output": 10_000}, "timestamp": 1});
        let messages = vec![signed("old-1", 10_000), signed("old-2", 10_000), pending];
        assert_eq!(compaction_cut_index(&messages, KEEP_RECENT_TOKENS, None), 0);
        let cut = compaction_cut_index(&messages, 20_000, Some(&model));
        assert_eq!(cut, 1);
        assert_eq!(estimate_tokens(&messages[cut..], Some(&model)), 20_000);
        // A compaction invalidates the provider usage anchor.
        let kept = signed("kept", 8_000);
        let marker = new_compaction_marker("Earlier work", &details("kept", 150_000.0));
        let messages = vec![signed("old", 100_000), kept, marker];
        assert_eq!(
            estimate_context_tokens(&messages, Some(&model)).last_usage_index,
            None
        );
        // An oversized newest group stays whole.
        let pending_big = json!({"id": "pending", "role": "assistant", "provider": "chatgpt",
                                 "api": "openai-responses", "model": "reasoning-fixture",
                                 "content": [
                                     {"type": "thinking", "thinking": "", "thinkingSignature": "opaque"},
                                     {"type": "toolCall", "id": "question", "name": "quiz", "arguments": {}}
                                 ],
                                 "stopReason": "toolUse", "usage": {"output": 100_000}, "timestamp": 1});
        let result = json!({"id": "result", "role": "toolResult", "toolCallId": "question", "toolName": "quiz",
                            "content": [{"type": "text", "text": "answer"}], "isError": false, "timestamp": 2});
        let messages = vec![signed("old", 8_000), pending_big, result];
        assert_eq!(compaction_cut_index(&messages, 20_000, Some(&model)), 1);
        assert!(estimate_tokens(&messages[1..], Some(&model)) > 20_000);
    }

    // parity: learnharness/tests/compaction.test.ts:193-228 — spec 03 §6.1
    #[test]
    fn marker_shape_active_scan_and_kept_index() {
        let mut d = details("m9", 180_000.0);
        d.model = Some("openai:gpt-5.2".to_string());
        let marker = new_compaction_marker("  The learner knows X.  ", &d);
        assert_eq!(marker["customType"], "compaction");
        assert_eq!(marker["display"], true);
        assert!(marker["content"]
            .as_str()
            .unwrap()
            .starts_with(COMPACTED_HISTORY_HEADER));
        assert!(marker["content"]
            .as_str()
            .unwrap()
            .ends_with("The learner knows X."));
        assert_eq!(marker["details"]["firstKeptMessageId"], "m9");
        assert_eq!(marker["details"]["tokensBefore"], json!(180_000));
        assert_eq!(marker["details"]["model"], "openai:gpt-5.2");

        // Unknown details fields survive (TurnUsage pattern).
        let mut with_extra = details("m1", 1.0);
        with_extra.extra.insert("futureField".into(), json!(7));
        let m = new_compaction_marker("s", &with_extra);
        assert_eq!(m["details"]["futureField"], 7);
        assert_eq!(
            compaction_details(&m).unwrap().extra.get("futureField"),
            Some(&json!(7))
        );

        // The NEWEST marker rules (chained compactions)…
        let old = new_compaction_marker("old", &details("m1", 1.0));
        let fresh = new_compaction_marker("fresh", &details("m5", 2.0));
        let messages = vec![old, user("x", json!("x")), fresh.clone()];
        assert_eq!(active_compaction_of(&messages), Some(&fresh));

        // …but a malformed newest marker is skipped in the scan (TS
        // continues past it), while a valid one naming a missing id
        // still wins.
        let mut broken = new_compaction_marker("s", &details("m1", 1.0));
        broken["details"] = json!({});
        assert_eq!(active_compaction_of(&[broken.clone()]), None);
        let old_valid = new_compaction_marker("OLD", &details("m1", 1.0));
        let messages = vec![old_valid.clone(), broken];
        assert_eq!(active_compaction_of(&messages), Some(&old_valid));

        // keptIndexFor: found by id; missing → -1.
        let messages = vec![
            user("m1", json!("a")),
            user("m2", json!("b")),
            user("m3", json!("c")),
        ];
        let marker = new_compaction_marker("s", &details("m2", 1.0));
        assert_eq!(kept_index_for(&messages, &marker), 1);
        let gone = new_compaction_marker("s", &details("zzz", 1.0));
        assert_eq!(kept_index_for(&messages, &gone), -1);
    }

    // parity: learnharness/tests/compaction.test.ts:322-369 — spec 03 §6.1
    #[test]
    fn serialize_labels_truncates_and_skips_ui_only() {
        let long = "y".repeat(5_000);
        let messages = vec![
            user("u1", json!("hello")),
            assistant_text("a1", "lecture"),
            result_for("c1", &long),
            json!({"id": "pb", "role": "custom", "customType": "plan-block", "content": "", "display": true, "details": {}, "timestamp": 1}),
        ];
        let text = serialize_for_summary(&messages);
        assert!(text.contains("[LEARNER] hello"));
        assert!(text.contains("[TUTOR] lecture"));
        assert!(text.contains("[RESULT for quiz]"));
        assert!(text.contains("\u{2026}[truncated]"));
        assert!(!text.contains(&"y".repeat(5_000)));
        assert!(!text.to_lowercase().contains("plan-block"));

        // Truncation boundary is strict > 2000 UTF-16 units.
        let exact = serialize_for_summary(&[result_for("c1", &"z".repeat(2_000))]);
        assert!(!exact.contains("[truncated]"));
        let over = serialize_for_summary(&[result_for("c1", &"z".repeat(2_001))]);
        assert!(over.contains("[truncated]"));

        // A compaction marker in the span serializes as a system note.
        let marker = new_compaction_marker("LEGACY SUMMARY", &details("missing", 1.0));
        let text = serialize_for_summary(&[marker]);
        assert!(text.starts_with("[SYSTEM NOTE] [SESSION HISTORY COMPACTED]"));
        assert!(text.contains("LEGACY SUMMARY"));

        // Thinking is skipped; tool calls render in pi's format; error
        // results carry the suffix; non-text blocks stringify whole.
        let messages = vec![
            json!({"id": "a1", "role": "assistant", "content": [
                {"type": "thinking", "thinking": "private scratch"},
                {"type": "text", "text": "hi"},
                {"type": "toolCall", "id": "c9", "name": "quiz", "arguments": {"q": 1}}
            ], "timestamp": 1}),
            json!({"id": "r9", "role": "toolResult", "toolCallId": "c9", "toolName": "quiz",
                   "content": [{"type": "image", "data": "D", "mimeType": "image/png"}],
                   "isError": true, "timestamp": 2}),
        ];
        let text = serialize_for_summary(&messages);
        assert!(
            text.contains("[TUTOR] hi\n(tool call quiz: {\"q\":1})"),
            "{text}"
        );
        assert!(!text.contains("private scratch"));
        assert!(text.contains("[RESULT for quiz (error)] {\"type\":\"image\""));

        // Empty side-question skipped; populated one carries its label.
        let empty_sq = json!({"id": "s0", "role": "custom", "customType": "side-question", "content": "", "display": true, "details": {}, "timestamp": 1});
        let full_sq = json!({"id": "s1", "role": "custom", "customType": "side-question", "content": "helper answer", "display": true, "details": {}, "timestamp": 1});
        let text = serialize_for_summary(&[empty_sq, full_sq]);
        assert_eq!(text, "[LEARNER\u{2013}HELPER CONVERSATION] helper answer");
    }

    // parity: learnharness/tests/compaction.test.ts:345-368 — spec 03 §6.1
    #[test]
    fn prompt_sections_in_order_and_plan_tree_text() {
        let prompt = build_compaction_prompt(
            "TRANSCRIPT",
            Some("- [done] A (a1)\n- A \u{2192} B"),
            "teach",
        );
        let order: Vec<usize> = [
            "The learner's understanding",
            "The teaching arc",
            "The plan dependency tree",
            "The current moment",
        ]
        .iter()
        .map(|s| prompt.find(s).expect("section present"))
        .collect();
        let mut sorted = order.clone();
        sorted.sort_unstable();
        assert_eq!(order, sorted);
        assert!(prompt.contains("TRANSCRIPT"));
        assert!(prompt.contains("- [done] A (a1)"));
        // No plan tree → the absent-section sentence.
        let prompt = build_compaction_prompt("T", None, "practice");
        assert!(prompt.contains("No plan tree exists in this session (nothing was persisted)."));

        assert_eq!(plan_tree_to_text(None, &[]), None);
        let tree = PlanTree {
            nodes: vec![
                PlanNode {
                    id: "a".into(),
                    title: "Alpha".into(),
                    summary: Some("first".into()),
                },
                PlanNode {
                    id: "b".into(),
                    title: "Beta".into(),
                    summary: None,
                },
            ],
            edges: vec![PlanEdge {
                from: "a".into(),
                to: "b".into(),
            }],
            version: 1,
        };
        let text = plan_tree_to_text(Some(&tree), &[]).unwrap();
        assert_eq!(
            text,
            "- [upcoming] Alpha (a) \u{2014} first\n- [upcoming] Beta (b)\n- Alpha \u{2192} Beta (a \u{2192} b)"
        );
        // Statuses derive from transcript calls.
        let quiz_b = json!({"id": "m1", "role": "assistant", "content": [
            {"type": "toolCall", "id": "c1", "name": "quiz", "arguments": {"nodeId": "b"}}
        ]});
        let text = plan_tree_to_text(Some(&tree), &[quiz_b]).unwrap();
        assert!(text.contains("- [current] Beta (b)"), "{text}");
    }

    // parity: learnharness/tests/compaction.test.ts:478-520 (serialize
    // halves) — spec 03 §6.1
    #[test]
    fn serialize_citations_become_readable_quotes() {
        let link = serialize_citation(&crate::citations::TutorCitation {
            text: "x y".to_string(),
            start: 0,
            end: 3,
            prefix: String::new(),
            suffix: String::new(),
            chat_id: "c".to_string(),
            message_id: "m".to_string(),
            comment: None,
        });
        let text = serialize_for_summary(&[user("u1", json!(format!("see {link}")))]);
        assert!(
            text.contains("[LEARNER] see \n\n> Tutor quote:\n> x y"),
            "{text}"
        );
        assert!(!text.contains("lh-citation:"));

        let image = json!({"type": "image", "data": "BASE64DATA", "mimeType": "image/png"});
        let with_image = user(
            "u1",
            json!([{"type": "text", "text": format!("see {link}")}, image.clone()]),
        );
        let text = serialize_for_summary(&[with_image]);
        assert!(text.contains("[LEARNER] see \n\n> Tutor quote:\n> x y"));
        assert!(text.contains("[image]"));
        assert!(!text.contains("BASE64DATA") && !text.contains("lh-citation:"));

        let image_only = user("u1", json!([image.clone()]));
        let steer = user("steer_1", json!([{"type": "text", "text": "check"}, image]));
        let text = serialize_for_summary(&[image_only, steer]);
        assert!(text.contains("[LEARNER] [image]"));
        assert!(text.contains("[LEARNER] check\n[image]"));
    }

    // parity: learnharness/src/server/compaction.ts:154-158 — spec 03 §6.1
    #[test]
    fn effective_threshold_is_min_of_setting_and_window_minus_reserve() {
        assert_eq!(effective_threshold_tokens(None, None), 150_000);
        assert_eq!(effective_threshold_tokens(Some(50_000), None), 50_000);
        assert_eq!(
            effective_threshold_tokens(Some(150_000), Some(200_000)),
            150_000
        );
        assert_eq!(
            effective_threshold_tokens(Some(150_000), Some(100_000)),
            83_616
        );
        assert_eq!(effective_threshold_tokens(None, Some(10_000)), 1);
        assert_eq!(
            effective_threshold_tokens(Some(32_000), Some(40_000)),
            23_616
        );
        assert_eq!(COMPACTED_HISTORY_HEADER, "[SESSION HISTORY COMPACTED] The transcript before this point was summarized to fit the context window; the summary below replaces it. Everything after this message is the verbatim recent transcript.");
    }

    /// The prompt template is byte-exact against the TS source (read
    /// the way the lh-agent prompt-composition test reads its oracle).
    /// parity: learnharness/src/core/compaction.ts:412-445 — spec 03 §6.1
    #[test]
    fn compaction_prompt_template_matches_ts_source() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../learnharness/src/core/compaction.ts");
        let src = std::fs::read_to_string(&path).unwrap();
        let start = src.find("return `You are compacting").unwrap() + "return `".len();
        let end = src[start..].find("`;").unwrap() + start;
        let template = &src[start..end];
        let expected = template
            .replacen("${planSection}", "PLAN-HERE", 1)
            .replacen("${input.spanText}", "SPAN-HERE", 1);
        assert_eq!(
            build_compaction_prompt("SPAN-HERE", Some("PLAN-HERE"), "probe"),
            expected
        );
    }
}
