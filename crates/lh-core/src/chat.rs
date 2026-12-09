//! Chat records. TS: `src/core/contracts/chat.ts` (`ChatRecord`).
//!
//! A record is kept as an ordered JSON object so unknown fields and key order
//! survive a read → write round trip (data compatibility rule). Typed
//! accessors cover the fields the Rust app uses.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::graph::EmissionStats;
use crate::plan::PlanTree;

/// The chat record format this build writes and understands.
/// TS: `CURRENT_CHAT_VERSION` in `src/core/contracts/chat.ts`.
pub const CURRENT_CHAT_VERSION: u64 = 2;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ChatRecord(pub Map<String, Value>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatKind {
    Teach,
    Practice,
}

impl ChatRecord {
    /// A new, empty record (TS `createChat`): id, title, createdAt, updatedAt, messages.
    pub fn new(id: String, title: String, now_iso: String) -> Self {
        let mut m = Map::new();
        m.insert("id".into(), Value::String(id));
        m.insert("title".into(), Value::String(title));
        m.insert("createdAt".into(), Value::String(now_iso.clone()));
        m.insert("updatedAt".into(), Value::String(now_iso));
        m.insert("messages".into(), Value::Array(vec![]));
        Self(m)
    }

    fn str_field(&self, k: &str) -> &str {
        self.0.get(k).and_then(Value::as_str).unwrap_or_default()
    }
    pub fn id(&self) -> &str {
        self.str_field("id")
    }
    pub fn title(&self) -> &str {
        self.str_field("title")
    }
    pub fn set_title(&mut self, t: impl Into<String>) {
        self.0.insert("title".into(), Value::String(t.into()));
    }
    pub fn created_at(&self) -> &str {
        self.str_field("createdAt")
    }
    pub fn updated_at(&self) -> &str {
        self.str_field("updatedAt")
    }
    pub fn touch(&mut self, now_iso: String) {
        self.0.insert("updatedAt".into(), Value::String(now_iso));
    }
    /// Absent `kind` reads as teaching.
    pub fn kind(&self) -> ChatKind {
        match self.0.get("kind").and_then(Value::as_str) {
            Some("practice") => ChatKind::Practice,
            _ => ChatKind::Teach,
        }
    }
    /// Absent version reads as 1.
    pub fn version(&self) -> u64 {
        self.0.get("version").and_then(Value::as_u64).unwrap_or(1)
    }
    pub fn messages(&self) -> &[Value] {
        self.0
            .get("messages")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
    pub fn messages_mut(&mut self) -> &mut Vec<Value> {
        let entry = self
            .0
            .entry("messages")
            .or_insert_with(|| Value::Array(vec![]));
        if !entry.is_array() {
            *entry = Value::Array(vec![]);
        }
        entry.as_array_mut().expect("messages is an array")
    }
    pub fn tree(&self) -> Option<PlanTree> {
        self.0
            .get("tree")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    }
    pub fn set_tree(&mut self, tree: &PlanTree) {
        self.0.insert(
            "tree".into(),
            serde_json::to_value(tree).unwrap_or(Value::Null),
        );
    }
    /// Per-chat model override `{provider, id}` and thinking level.
    pub fn model_override(&self) -> Option<(String, String)> {
        let m = self.0.get("settings")?.get("model")?;
        Some((
            m.get("provider")?.as_str()?.to_string(),
            m.get("id")?.as_str()?.to_string(),
        ))
    }
    pub fn thinking_override(&self) -> Option<String> {
        self.0
            .get("settings")?
            .get("thinkingLevel")?
            .as_str()
            .map(str::to_string)
    }
    /// The persisted side-question threads (`sideChats`). Absent reads as
    /// empty; entries that do not deserialize as a thread are skipped.
    /// TS: `ChatRecord.sideChats` in `src/core/contracts/chat.ts:111-162`.
    pub fn side_chats(&self) -> Vec<SideChatThread> {
        let Some(threads) = self.0.get("sideChats").and_then(Value::as_array) else {
            return Vec::new();
        };
        threads
            .iter()
            .filter_map(|v| serde_json::from_value(v.clone()).ok())
            .collect()
    }
    /// Replace the persisted side-question threads. An empty list removes
    /// the key (TS `updateSideChats` deletes `sideChats` when empty);
    /// a non-empty list inserts at the key's existing position, or appends
    /// as a new last key when absent — the TS assignment order.
    pub fn set_side_chats(&mut self, threads: Vec<SideChatThread>) {
        if threads.is_empty() {
            self.0.shift_remove("sideChats");
        } else {
            let value = serde_json::to_value(&threads).unwrap_or(Value::Null);
            self.0.insert("sideChats".into(), value);
        }
    }
}

/// Where a side thread sits in the transcript. TS: `SideChatAnchor` in
/// `src/core/contracts/chat.ts:111-121`. Field order is the TS writer's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SideChatAnchor {
    /// The native assistant message carrying the prose.
    pub message_id: String,
    /// projectView's text-part identity (`<messageId>-t<n>`).
    pub part_id: String,
    /// 0-based block index inside that part's rendered markdown.
    pub block_index: i64,
    /// The block's markdown source when the thread was opened.
    pub block_text: String,
    /// Fields this build does not know yet; preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One message in a side thread. TS: `SideChatMessage` in
/// `src/core/contracts/chat.ts:125-148`. Optional fields are omitted on
/// the wire when absent (`undefined` in TS), never written as `null`.
/// Field order is the TS writers': the user question is
/// `{id, role, text, quotes?, at}` (`newSideQuestion`,
/// `src/core/side-chat.ts:314-316`) with `quoteCitations` assigned
/// after it (`src/server/side-chat.ts:170`); the settled assistant is
/// `{id, role, text, at, model, requestId, stopped?|error?}`
/// (`src/server/side-chat.ts:203-207`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SideChatMessage {
    pub id: String,
    /// `"user"` or `"assistant"` (kept as the wire string).
    pub role: String,
    /// The learner's question, or the side answer (markdown).
    pub text: String,
    /// User only: the passages the learner attached to this question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quotes: Option<Vec<String>>,
    /// ISO time the message was saved.
    pub at: String,
    /// Matching canonical Tutor quote links, one per quote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote_citations: Option<Vec<String>>,
    /// Assistant only: provider-qualified model ("provider:id").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Idempotency identity of the ask/retry producing this reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Assistant only: the learner stopped the answer; `text` is partial.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<bool>,
    /// Delivery snapshot only: this reply was still generating at capture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<bool>,
    /// Assistant only: the call failed; `text` is whatever arrived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Fields this build does not know yet; preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One side thread per explanation and associated question.
/// TS: `SideChatThread` in `src/core/contracts/chat.ts:152-162`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SideChatThread {
    pub id: String,
    pub anchor: SideChatAnchor,
    /// Saved open/closed state for this thread.
    pub open: bool,
    pub created_at: String,
    pub messages: Vec<SideChatMessage>,
    /// Compatibility snapshot retained when reading records that use a
    /// one-shot context cutoff.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_snapshot: Option<Vec<SideChatMessage>>,
    /// Fields this build does not know yet; preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Persisted token accounting for one model call.
/// TS: `CallUsage` in `src/core/contracts/chat.ts:166-179`.
///
/// The five `number | undefined` fields are `None` when the provider did not
/// report them: absence must not be read as zero, so `None` serializes as an
/// omitted key, never `0` or `null` (spec 01 §3.3.3). `cacheWrite1hTokens`
/// is plain-optional in TS: missing on older logs, `0` on new native
/// captures (the collector fills it — spec 03 §6.2). Token counts are f64
/// because TS numbers are; the store's JS formatter prints whole counts as
/// integers.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CallUsage {
    /// Pi-normalized fresh input tokens; cache buckets are disjoint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<f64>,
    /// Cached input tokens READ (billed at the cache-read rate, if any).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<f64>,
    /// Input tokens written to the cache this call; not reported = `None`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<f64>,
    /// Subset of `cacheWriteTokens` written with one-hour retention.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_1h_tokens: Option<f64>,
    /// The reasoning portion of the output tokens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<f64>,
    /// Fields this build does not know yet; preserved verbatim (spec 01 §3.3).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Usage for one conversation-handler invocation.
/// TS: `TurnUsage` in `src/core/contracts/chat.ts:185-198`.
///
/// One entry per handler invocation in the record's append-only `turns`
/// log, idempotent per `id`. Cost is never stored: it is inferred from
/// `model` + `steps` at read time (spec 03 §6.2).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TurnUsage {
    /// Request identity; the log's idempotency key.
    pub id: String,
    /// The first assistant message the turn produced (provenance).
    pub message_id: String,
    /// ISO wall-clock when the turn settled.
    pub at: String,
    /// Provider-qualified model ("provider:id") for catalog lookup at read time.
    pub model: String,
    /// One entry per agent step (model call) in this turn.
    pub steps: Vec<CallUsage>,
    /// Fields this build does not know yet; preserved verbatim (spec 01 §3.3).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One pipeline stage's model usage — the stage's model + every step it
/// billed (`CallUsage` per agent step). Steps, not a sum: the cost fold
/// happens at read time. TS: `ExtractionStageUsage` in
/// `src/core/contracts/chat.ts:78-83`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExtractionStageUsage {
    /// The model that ran this stage, provider-qualified ("provider:id").
    pub model: String,
    /// One entry per agent step (model call) in this stage.
    pub steps: Vec<CallUsage>,
    /// Fields this build does not know yet; preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The two extraction stages' usage, in pipeline order (the merger is
/// deterministic — no model call, no entry). TS: the inline `stages`
/// object of `ExtractionRunUsage` (`src/core/contracts/chat.ts:98-101`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtractionStages {
    pub extractor: ExtractionStageUsage,
    pub auditor: ExtractionStageUsage,
    /// Fields this build does not know yet; preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One finished (or failed mid-flight) extraction run's usage record,
/// appended to the chat's (or notes source's) `extractions` log when the
/// run ends — success or failure, because money was spent either way;
/// `stats` is present only when the merger actually ran.
/// TS: `ExtractionRunUsage` in `src/core/contracts/chat.ts:89-102`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExtractionRunUsage {
    /// The run's registry startedAt (`Date.now()`, minted monotonic) —
    /// the idempotency key.
    pub started_at: i64,
    /// ISO wall-clock when the run finished.
    pub at: String,
    /// `Math.round(performance.now() - t0)` at the persist seam.
    pub duration_ms: i64,
    /// What the run merged into the graph; absent when it failed first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stats: Option<EmissionStats>,
    /// Model usage per stage (extractor, then auditor).
    pub stages: ExtractionStages,
    /// Fields this build does not know yet; preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One upright, metadata-free picture, stored once per session.
/// TS: `ImageSnapshot` in `src/core/contracts/chat.ts:328-333`.
/// Field order (`mimeType`, `data`, `width`, `height`) is the stored
/// key order the TS writer emits (chats.ts:150-152).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageSnapshot {
    pub mime_type: String,
    pub data: String,
    pub width: u32,
    pub height: u32,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    #[test]
    fn new_record_shape_and_defaults() {
        let r = ChatRecord::new(
            "chat_x".into(),
            "t".into(),
            "2026-01-01T00:00:00.000Z".into(),
        );
        assert_eq!(r.id(), "chat_x");
        assert_eq!(r.kind(), ChatKind::Teach);
        assert_eq!(r.version(), 1);
        let keys: Vec<_> = r.0.keys().cloned().collect();
        assert_eq!(keys, ["id", "title", "createdAt", "updatedAt", "messages"]);
    }

    // parity: learnharness/src/core/contracts/chat.ts:166-179 — spec 01 §2.4, spec 03 §6.2
    #[test]
    fn call_usage_unreported_fields_are_omitted_not_zero() {
        let usage = CallUsage {
            input_tokens: Some(6359.0),
            output_tokens: Some(436.0),
            ..Default::default()
        };
        let v = serde_json::to_value(&usage).unwrap();
        let o = v.as_object().unwrap();
        assert_eq!(o["inputTokens"].as_f64(), Some(6359.0));
        assert_eq!(o["outputTokens"].as_f64(), Some(436.0));
        // number | undefined: absent on the wire, never 0 and never null.
        for key in [
            "cacheReadTokens",
            "cacheWriteTokens",
            "cacheWrite1hTokens",
            "reasoningTokens",
        ] {
            assert!(!o.contains_key(key), "{key} must be omitted, got {o:?}");
        }

        // A fully reported step, cacheWrite1hTokens included, reads back exact.
        let reported: CallUsage = serde_json::from_value(json!({
            "inputTokens": 100, "outputTokens": 20, "cacheReadTokens": 30,
            "cacheWriteTokens": 40, "cacheWrite1hTokens": 15, "reasoningTokens": 7
        }))
        .unwrap();
        assert_eq!(reported.input_tokens, Some(100.0));
        assert_eq!(reported.cache_write_1h_tokens, Some(15.0));
        assert_eq!(reported.reasoning_tokens, Some(7.0));

        // Older logs lack cacheWrite1hTokens: it reads as None, not zero (spec 03 §6.2).
        let legacy: CallUsage =
            serde_json::from_value(json!({"inputTokens": 1, "outputTokens": 2})).unwrap();
        assert_eq!(legacy.cache_write_1h_tokens, None);
    }

    // parity: learnharness/src/core/contracts/chat.ts:185-198 — spec 01 §2.4
    #[test]
    fn turn_usage_round_trips_and_keeps_unknown_fields() {
        let text = r#"{"id":"turn_1","messageId":"msg_1","at":"2026-01-02T00:00:00.000Z","model":"openrouter:deepseek/deepseek-v4.1-flash","steps":[{"inputTokens":6359,"outputTokens":436,"cacheReadTokens":0,"cacheWriteTokens":0,"reasoningTokens":333,"futureCall":true}],"futureTurn":{"keep":1}}"#;
        let turn: TurnUsage = serde_json::from_str(text).unwrap();
        assert_eq!(turn.id, "turn_1");
        assert_eq!(turn.message_id, "msg_1");
        assert_eq!(turn.model, "openrouter:deepseek/deepseek-v4.1-flash");
        assert_eq!(turn.steps.len(), 1);
        assert_eq!(turn.steps[0].reasoning_tokens, Some(333.0));
        assert_eq!(turn.extra.get("futureTurn"), Some(&json!({"keep": 1})));
        assert_eq!(turn.steps[0].extra.get("futureCall"), Some(&json!(true)));

        let back = serde_json::to_value(&turn).unwrap();
        assert_eq!(back["futureTurn"], json!({"keep": 1}));
        assert_eq!(back["steps"][0]["futureCall"], json!(true));
        assert_eq!(back["steps"][0]["reasoningTokens"].as_f64(), Some(333.0));
    }

    // parity: learnharness/src/core/contracts/chat.ts:78-102 — spec 04 §2.6.
    // Field order is the TS writer's: startedAt, at, durationMs, stats,
    // stages{extractor, auditor}; a stage is {model, steps}.
    #[test]
    fn extraction_run_usage_round_trips_in_ts_key_order() {
        let text = r#"{"startedAt":1790779691113,"at":"2026-09-30T14:51:12.468Z","durationMs":181354,"stats":{"nodes":30,"chains":14},"stages":{"extractor":{"model":"openrouter:deepseek/deepseek-v4.1-flash","steps":[{"inputTokens":9299,"outputTokens":12570,"cacheReadTokens":0,"cacheWriteTokens":0,"reasoningTokens":10182}]},"auditor":{"model":"unknown","steps":[]}},"futureRun":true}"#;
        let usage: ExtractionRunUsage = serde_json::from_str(text).unwrap();
        assert_eq!(usage.started_at, 1_790_779_691_113);
        assert_eq!(usage.duration_ms, 181_354);
        assert_eq!(
            usage.stats,
            Some(crate::graph::EmissionStats {
                nodes: 30,
                chains: Some(14),
                dropped_chains: None,
                extra: Default::default(),
            })
        );
        assert_eq!(
            usage.stages.extractor.steps[0].reasoning_tokens,
            Some(10182.0)
        );
        // Older steps lack cacheWrite1hTokens: reads as None, not zero.
        assert_eq!(usage.stages.extractor.steps[0].cache_write_1h_tokens, None);
        assert_eq!(usage.extra.get("futureRun"), Some(&json!(true)));

        // Serializing a fresh record writes the TS key order; the absent
        // stats key is omitted (failed runs), extra keys ride last.
        let fresh = ExtractionRunUsage {
            started_at: 7,
            at: "2026-01-01T00:00:00.000Z".into(),
            duration_ms: 3,
            stats: None,
            stages: ExtractionStages {
                extractor: ExtractionStageUsage {
                    model: "p:m".into(),
                    steps: vec![],
                    extra: Default::default(),
                },
                auditor: ExtractionStageUsage::default(),
                extra: Default::default(),
            },
            extra: Default::default(),
        };
        assert_eq!(
            serde_json::to_string(&fresh).unwrap(),
            r#"{"startedAt":7,"at":"2026-01-01T00:00:00.000Z","durationMs":3,"stages":{"extractor":{"model":"p:m","steps":[]},"auditor":{"model":"","steps":[]}}}"#
        );
    }

    // parity: learnharness/src/core/contracts/chat.ts:328-333 — spec 04
    #[test]
    fn image_snapshot_serializes_in_ts_key_order() {
        let snap = ImageSnapshot {
            mime_type: "image/png".into(),
            data: "AAAA".into(),
            width: 40,
            height: 30,
        };
        let text = serde_json::to_string(&snap).unwrap();
        assert_eq!(
            text,
            r#"{"mimeType":"image/png","data":"AAAA","width":40,"height":30}"#
        );
        let back: ImageSnapshot = serde_json::from_str(&text).unwrap();
        assert_eq!(back, snap);
    }
}
