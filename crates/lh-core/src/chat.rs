//! Chat records. TS: `src/core/contracts/chat.ts` (`ChatRecord`).
//!
//! A record is kept as an ordered JSON object so unknown fields and key order
//! survive a read → write round trip (data compatibility rule). Typed
//! accessors cover the fields the Rust app uses.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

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
        self.0.get("messages").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
    }
    pub fn messages_mut(&mut self) -> &mut Vec<Value> {
        let entry = self.0.entry("messages").or_insert_with(|| Value::Array(vec![]));
        if !entry.is_array() {
            *entry = Value::Array(vec![]);
        }
        entry.as_array_mut().expect("messages is an array")
    }
    pub fn tree(&self) -> Option<PlanTree> {
        self.0.get("tree").and_then(|v| serde_json::from_value(v.clone()).ok())
    }
    pub fn set_tree(&mut self, tree: &PlanTree) {
        self.0.insert("tree".into(), serde_json::to_value(tree).unwrap_or(Value::Null));
    }
    /// Per-chat model override `{provider, id}` and thinking level.
    pub fn model_override(&self) -> Option<(String, String)> {
        let m = self.0.get("settings")?.get("model")?;
        Some((m.get("provider")?.as_str()?.to_string(), m.get("id")?.as_str()?.to_string()))
    }
    pub fn thinking_override(&self) -> Option<String> {
        self.0.get("settings")?.get("thinkingLevel")?.as_str().map(str::to_string)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn new_record_shape_and_defaults() {
        let r = ChatRecord::new("chat_x".into(), "t".into(), "2026-01-01T00:00:00.000Z".into());
        assert_eq!(r.id(), "chat_x");
        assert_eq!(r.kind(), ChatKind::Teach);
        assert_eq!(r.version(), 1);
        let keys: Vec<_> = r.0.keys().cloned().collect();
        assert_eq!(keys, ["id", "title", "createdAt", "updatedAt", "messages"]);
    }
}
