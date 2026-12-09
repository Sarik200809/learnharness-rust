//! Per-turn plugin contributions: the snapshot a loaded plugin hands to
//! one native agent turn (instructions + native tools).
//! TS: `PluginAgentContributions` (`src/server/plugin-host.ts:74`),
//! built by `agentContributions` (`src/server/plugin-host.ts:607-712`);
//! registration contracts `PluginInstructions` / `PluginTools`
//! (`src/core/plugins.ts:123-138`). Spec 05 §2.4, §2.5.
//!
//! P1b scope: instructions and generic tools only. Question/problem
//! synthesized descriptors are P2 (see PORT-PLAN G8). Native plugins
//! register their tools once at activation (factory-at-activate model);
//! TS runs fresh per-turn factories — a documented structural
//! deviation candidate for compile-time native plugins.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use lh_pi_protocol::{ToolDecl, ToolResult};
use serde_json::Value;

use crate::AgentKind;

/// Execute one plugin tool call (`toolCallId`, raw args) and produce the
/// Pi tool result. Mirrors the `execute` half of TS `AgentTool`
/// (plugin-host.ts:651-660 wraps it with the activation-live check).
pub type PluginToolExecute =
    Arc<dyn Fn(String, Value) -> Pin<Box<dyn Future<Output = ToolResult> + Send>> + Send + Sync>;

/// One native plugin tool admitted into a turn snapshot: its wire
/// declaration plus its executor.
#[derive(Clone)]
pub struct PluginToolContribution {
    pub decl: ToolDecl,
    pub execute: PluginToolExecute,
}

impl std::fmt::Debug for PluginToolContribution {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginToolContribution")
            .field("name", &self.decl.name)
            .finish_non_exhaustive()
    }
}

impl PluginToolContribution {
    pub fn new(decl: ToolDecl, execute: PluginToolExecute) -> Self {
        Self { decl, execute }
    }
}

/// One turn's admitted plugin loadout for one agent kind: instruction
/// texts in plugin-id order, then tools in admission order.
/// TS: `PluginAgentContributions` (plugin-host.ts:74) minus the
/// question/problem slices (P2).
#[derive(Clone, Default)]
pub struct PluginContributions {
    pub instructions: Vec<String>,
    pub tools: Vec<PluginToolContribution>,
}

impl std::fmt::Debug for PluginContributions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginContributions")
            .field("instructions", &self.instructions)
            .field(
                "tools",
                &self
                    .tools
                    .iter()
                    .map(|t| t.decl.name.as_str())
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// TS: `nativeToolName` (`src/server/plugin-host.ts:109`):
/// `^[A-Za-z_][A-Za-z0-9_-]{0,63}$`.
pub fn is_valid_plugin_tool_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// TS: `operationId` (`src/server/plugin-host.ts:107`):
/// `^[a-zA-Z0-9][a-zA-Z0-9._-]*$`. Used for `handle` operation ids and
/// notification topics.
pub fn is_valid_plugin_operation_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// The TS `PluginAgentKind` spelling of an agent kind.
/// TS: `PluginAgentKind` (`src/core/plugins.ts:121`).
pub fn agent_kind_str(kind: AgentKind) -> &'static str {
    match kind {
        AgentKind::Prober => "prober",
        AgentKind::Teacher => "teacher",
        AgentKind::Practice => "practice",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // parity: plugin-host.ts:107,109 — spec 05 §2.2, §2.4
    #[test]
    fn tool_and_operation_name_rules() {
        assert!(is_valid_plugin_tool_name("echo"));
        assert!(is_valid_plugin_tool_name("_x-1"));
        assert!(is_valid_plugin_tool_name(&"a".repeat(64)));
        assert!(!is_valid_plugin_tool_name("1abc"));
        assert!(!is_valid_plugin_tool_name(""));
        assert!(!is_valid_plugin_tool_name(&"a".repeat(65)));
        assert!(!is_valid_plugin_tool_name("has space"));

        assert!(is_valid_plugin_operation_id("ping"));
        assert!(is_valid_plugin_operation_id("a.b-c_d9"));
        assert!(!is_valid_plugin_operation_id(".ping"));
        assert!(!is_valid_plugin_operation_id(""));
        assert!(!is_valid_plugin_operation_id("a/b"));

        assert_eq!(agent_kind_str(AgentKind::Teacher), "teacher");
    }
}
