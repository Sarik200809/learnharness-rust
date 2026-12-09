//! The user settings record. TS: `src/core/settings.ts` (`UserSettings`).
//!
//! The record is delta-shaped: it stores explicit user choices only, and an
//! absent key resolves to the factory default. It is kept as an ordered JSON
//! object so unknown keys survive a read → write round trip.
//!
//! The accessors here read the record the way the TS read sanitizer
//! (`sanitizeUserSettings`) would see it: an invalid known value counts as
//! absent.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// TS: `CURRENT_SETTINGS_VERSION` in `src/core/settings.ts`.
pub const CURRENT_SETTINGS_VERSION: u64 = 1;

/// TS: `MODEL_SLOTS` in `src/core/settings.ts`.
pub const MODEL_SLOTS: [&str; 3] = ["strong", "cheap", "vision"];

/// TS: `BACKGROUND_MODEL_ROLES` in `src/core/settings.ts` — the roles whose
/// per-role overrides `agent.models` may carry.
pub const BACKGROUND_MODEL_ROLES: [&str; 6] = [
    "researcher",
    "demoBuilder",
    "visualMaker",
    "extractor",
    "auditor",
    "sideQuestion",
];

/// TS: `THINKING_LEVELS` in `src/core/settings.ts`.
pub const THINKING_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// TS: `FACTORY_SETTINGS.compaction.thresholdTokens`.
pub const DEFAULT_COMPACTION_THRESHOLD_TOKENS: u64 = 150_000;

/// TS: `COMPACTION_THRESHOLD_FLOOR`.
pub const COMPACTION_THRESHOLD_FLOOR: u64 = 32_000;

/// TS: `FACTORY_SETTINGS.agent.workerRequestConcurrency`.
pub const DEFAULT_WORKER_REQUEST_CONCURRENCY: u64 = 8;

/// The whole settings record. TS: `UserSettings` in `src/core/settings.ts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Settings(pub Map<String, Value>);

impl Default for Settings {
    /// First boot: `{"version": 1}`, every knob at its factory default.
    fn default() -> Self {
        let mut m = Map::new();
        m.insert("version".into(), Value::from(CURRENT_SETTINGS_VERSION));
        Self(m)
    }
}

/// A configured model slot. TS: `ModelSlot` in `src/core/settings.ts`,
/// resolved as `resolveSlot` in `src/core/settings-resolution.ts` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSlot {
    pub provider: String,
    pub id: String,
    pub thinking_level: Option<String>,
}

/// Return `parent[key]` as an object, replacing anything that is not one.
fn object_entry<'a>(parent: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    let entry = parent
        .entry(key.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    match entry {
        Value::Object(map) => map,
        _ => unreachable!("the entry was just made an object"),
    }
}

impl Settings {
    /// `models.<slot>`. `None` when the slot holds no well-formed model (a
    /// level-only slot is inert). TS: `sanitizeRoleOverride` + `resolveSlot`.
    pub fn model_slot(&self, slot: &str) -> Option<ModelSlot> {
        if !MODEL_SLOTS.contains(&slot) {
            return None;
        }
        let entry = self.0.get("models")?.get(slot)?;
        let model = entry.get("model")?;
        Some(ModelSlot {
            provider: model.get("provider")?.as_str()?.to_string(),
            id: model.get("id")?.as_str()?.to_string(),
            thinking_level: entry
                .get("thinkingLevel")
                .and_then(Value::as_str)
                .filter(|level| THINKING_LEVELS.contains(level))
                .map(str::to_string),
        })
    }

    /// Replace the model and thinking level of one slot. `None` (or a level
    /// outside the TS enum, which the TS sanitizer drops) removes
    /// `thinkingLevel`. Other keys in the slot, such as `cacheRetention`, stay.
    /// Unknown slot names are ignored, as the TS sanitizer drops them.
    pub fn set_model_slot(
        &mut self,
        slot: &str,
        provider: &str,
        id: &str,
        thinking_level: Option<&str>,
    ) {
        if !MODEL_SLOTS.contains(&slot) {
            return;
        }
        let models = object_entry(&mut self.0, "models");
        let entry = object_entry(models, slot);
        let old = std::mem::take(entry);

        let mut model = Map::new();
        model.insert("provider".into(), Value::from(provider));
        model.insert("id".into(), Value::from(id));
        // Key order of the TS sanitizer: model, thinkingLevel, then the rest.
        entry.insert("model".into(), Value::Object(model));
        if let Some(level) = thinking_level.filter(|level| THINKING_LEVELS.contains(level)) {
            entry.insert("thinkingLevel".into(), Value::from(level));
        }
        for (key, value) in old {
            if key != "model" && key != "thinkingLevel" {
                entry.insert(key, value);
            }
        }
    }

    fn agent_tool(&self, tool: &str) -> Option<bool> {
        self.0.get("agent")?.get("tools")?.get(tool)?.as_bool()
    }

    /// `agent.tools.<tool>`: only an explicit `false` disables a tool.
    /// TS: `filterEnabledTools` in `src/core/pending.ts`.
    pub fn tool_enabled(&self, tool: &str) -> bool {
        self.agent_tool(tool) != Some(false)
    }

    /// `agent.tools.explain === true` switches quizzing to free recall.
    /// TS: `quizMechanics` in `src/agent/tools.ts`.
    pub fn explain_mode(&self) -> bool {
        self.agent_tool("explain") == Some(true)
    }

    /// `compaction.thresholdTokens`: a positive number is floored and clamped
    /// up to [`COMPACTION_THRESHOLD_FLOOR`]; anything else resolves to the
    /// factory default. TS: `sanitizeCompaction` + `resolveSettings`.
    /// `compaction.includeReasoning`: only a declared JSON `true`
    /// counts (the TS sanitizer's bool-or-drop, then `?? false`).
    /// TS: `sanitizeCompaction`/`resolveSettings` in
    /// `src/core/settings.ts:928-937`, `settings-resolution.ts:256`.
    pub fn compaction_include_reasoning(&self) -> bool {
        self.0
            .get("compaction")
            .and_then(|c| c.get("includeReasoning"))
            .and_then(Value::as_bool)
            == Some(true)
    }

    /// `agent.workerRequestConcurrency`: a positive safe whole number is
    /// kept; anything else (absent, zero, negative, fractional, a string,
    /// beyond the JS safe-integer bound) counts as absent and resolves to
    /// the factory default 8 — never clamped. TS: `sanitizeAgent`
    /// (`settings.ts:798-800`, invalid disk values drop) +
    /// `resolveSettings` (`settings-resolution.ts:211`,
    /// `?? FACTORY_SETTINGS.agent.workerRequestConcurrency`).
    pub fn worker_request_concurrency(&self) -> u64 {
        // Integer literals keep their exact serde form (`as_u64`/`as_i64`);
        // float literals (`3.0`) go through f64, where the safe bound is
        // 2^53 — `MAX_SAFE_INTEGER as f64` would round UP to 2^53 and
        // wrongly admit it. `Number.isSafeInteger` rejects 2^53 itself.
        const TWO_POW_53: f64 = 9_007_199_254_740_992.0;
        let kept = self
            .0
            .get("agent")
            .and_then(|a| a.get("workerRequestConcurrency"))
            .and_then(|v| {
                if let Some(u) = v.as_u64() {
                    (u > 0 && u <= crate::plugin_questions::MAX_SAFE_INTEGER).then_some(u)
                } else if let Some(i) = v.as_i64() {
                    (i > 0 && (i as u64) <= crate::plugin_questions::MAX_SAFE_INTEGER)
                        .then_some(i as u64)
                } else if let Some(f) = v.as_f64() {
                    (f.is_finite() && f.fract() == 0.0 && f > 0.0 && f < TWO_POW_53)
                        .then_some(f as u64)
                } else {
                    None
                }
            });
        kept.unwrap_or(DEFAULT_WORKER_REQUEST_CONCURRENCY)
    }

    pub fn compaction_threshold(&self) -> u64 {
        self.0
            .get("compaction")
            .and_then(|c| c.get("thresholdTokens"))
            .and_then(Value::as_f64)
            .filter(|tokens| tokens.is_finite() && *tokens > 0.0)
            // `as` saturates for values beyond u64.
            .map(|tokens| (tokens.floor() as u64).max(COMPACTION_THRESHOLD_FLOOR))
            .unwrap_or(DEFAULT_COMPACTION_THRESHOLD_TOKENS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn settings(v: Value) -> Settings {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn default_is_version_one_and_factory_values() {
        let s = Settings::default();
        assert_eq!(Value::Object(s.0.clone()), json!({"version": 1}));
        assert_eq!(s.model_slot("strong"), None);
        assert!(s.tool_enabled("research"));
        assert!(!s.explain_mode());
        assert_eq!(s.compaction_threshold(), 150_000);
    }

    #[test]
    fn slot_set_and_get() {
        let mut s = Settings::default();
        s.set_model_slot("strong", "openrouter", "a/b", Some("low"));
        assert_eq!(
            s.model_slot("strong"),
            Some(ModelSlot {
                provider: "openrouter".into(),
                id: "a/b".into(),
                thinking_level: Some("low".into())
            })
        );
        assert_eq!(s.model_slot("cheap"), None);
        s.set_model_slot("strong", "anthropic", "c", None);
        assert_eq!(s.model_slot("strong").unwrap().thinking_level, None);
        assert_eq!(
            s.0["models"]["strong"],
            json!({"model": {"provider": "anthropic", "id": "c"}})
        );
    }

    // parity: learnharness/src/core/settings.ts:683 sanitizeModels
    #[test]
    fn slot_set_keeps_other_keys_in_sanitizer_order() {
        let mut s = settings(
            json!({"version": 1, "models": {"cheap": {"cacheRetention": "long"}, "future": 1}}),
        );
        assert_eq!(
            s.model_slot("cheap"),
            None,
            "a slot without a model is inert"
        );
        s.set_model_slot("cheap", "p", "i", Some("high"));
        let keys: Vec<_> = s.0["models"]["cheap"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys, ["model", "thinkingLevel", "cacheRetention"]);
        assert_eq!(s.0["models"]["future"], json!(1));
    }

    #[test]
    fn invalid_values_read_as_absent() {
        let mut s = settings(
            json!({"models": {"strong": {"model": {"provider": "p", "id": "i"}, "thinkingLevel": "huge"}, "cheap": {"model": {"provider": "p"}}}}),
        );
        assert_eq!(s.model_slot("strong").unwrap().thinking_level, None);
        assert_eq!(s.model_slot("cheap"), None);
        s.set_model_slot("nope", "p", "i", None);
        assert_eq!(s.model_slot("nope"), None);
        assert!(s.0["models"].get("nope").is_none());
    }

    // parity: learnharness/src/core/pending.ts:108 filterEnabledTools
    #[test]
    fn tool_toggles() {
        let s = settings(
            json!({"agent": {"tools": {"research": false, "demo": true, "visual": "false", "explain": true}}}),
        );
        assert!(!s.tool_enabled("research"));
        assert!(s.tool_enabled("demo"));
        assert!(s.tool_enabled("visual"));
        assert!(s.tool_enabled("pdf"));
        assert!(s.explain_mode());
        assert!(!settings(json!({"agent": {"tools": {"explain": false}}})).explain_mode());
    }

    // parity: learnharness/src/core/settings.ts:798-800 sanitizeAgent,
    // settings-resolution.ts:211 resolveSettings (spec 03 §4.2) —
    // tests/settings-resolution.test.ts:28-35, tests/settings.test.ts:60-64
    #[test]
    fn worker_request_concurrency_drops_invalid_values() {
        let c = |v: Value| {
            settings(json!({"agent": {"workerRequestConcurrency": v}})).worker_request_concurrency()
        };
        assert_eq!(c(json!(3)), 3);
        assert_eq!(c(json!(1)), 1);
        assert_eq!(c(json!(29)), 29);
        // Absent and every invalid shape resolve to the factory 8.
        assert_eq!(settings(json!({})).worker_request_concurrency(), 8);
        assert_eq!(
            settings(json!({"agent": {}})).worker_request_concurrency(),
            8
        );
        for invalid in [
            json!(0),
            json!(-1),
            json!(1.5),
            json!("2"),
            json!(null),
            json!(true),
        ] {
            assert_eq!(c(invalid), 8);
        }
        assert_eq!(
            c(json!(9_007_199_254_740_992_u64)),
            8,
            "MAX_SAFE_INTEGER + 1 drops"
        );
    }

    // parity: learnharness/src/core/settings.ts:928-937,
    // settings-resolution.ts:256 — spec 03 §6.1
    #[test]
    fn compaction_include_reasoning_is_declared_true_only() {
        let r = |v: Value| {
            settings(json!({"compaction": {"includeReasoning": v}})).compaction_include_reasoning()
        };
        assert!(r(json!(true)));
        assert!(!r(json!(false)));
        assert!(!r(json!("true")));
        assert!(!r(json!(1)));
        assert!(!settings(json!({})).compaction_include_reasoning());
        assert!(!settings(json!({"compaction": {}})).compaction_include_reasoning());
    }

    // parity: learnharness/src/core/settings.ts:911-922
    #[test]
    fn compaction_threshold_clamps_like_the_sanitizer() {
        let t = |v: Value| {
            settings(json!({"compaction": {"thresholdTokens": v}})).compaction_threshold()
        };
        assert_eq!(t(json!(50000)), 50000);
        assert_eq!(t(json!(40000.9)), 40000);
        assert_eq!(t(json!(10)), 32_000);
        assert_eq!(t(json!(0)), 150_000);
        assert_eq!(t(json!(-5)), 150_000);
        assert_eq!(t(json!("90000")), 150_000);
    }
}
