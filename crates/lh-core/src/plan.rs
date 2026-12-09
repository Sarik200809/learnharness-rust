//! Plan tree. TS: `src/core/contracts/plan.ts`.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::plugin_questions::{
    read_plugin_question_message_annotation, PluginQuestionAnnotationRead,
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlanNode {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlanEdge {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct PlanTree {
    pub nodes: Vec<PlanNode>,
    pub edges: Vec<PlanEdge>,
    pub version: u64,
}

impl PlanTree {
    pub fn has_node(&self, id: &str) -> bool {
        self.nodes.iter().any(|n| n.id == id)
    }
}

/// Derived, never stored: status of a node for the panel.
/// TS: `PlanNodeStatus` in `src/core/contracts/plan.ts:43`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanNodeStatus {
    Current,
    Visited,
    Upcoming,
}

impl PlanNodeStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            PlanNodeStatus::Current => "current",
            PlanNodeStatus::Visited => "visited",
            PlanNodeStatus::Upcoming => "upcoming",
        }
    }
}

/// Statuses derived from the transcript's quiz calls (never stored).
/// TS: `DerivedPlanStatuses` in `src/core/contracts/plan.ts:68-73`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DerivedPlanStatuses {
    /// The node of the most recent tagged quiz call; `None` before any.
    pub current: Option<String>,
    /// Nodes referenced by earlier stays — been there, monotonic.
    pub visited: HashSet<String>,
}

/// TS: `derivedNodeStatus` in `src/core/contracts/plan.ts:76-80`.
pub fn derived_node_status(statuses: &DerivedPlanStatuses, node_id: &str) -> PlanNodeStatus {
    if statuses.current.as_deref() == Some(node_id) {
        PlanNodeStatus::Current
    } else if statuses.visited.contains(node_id) {
        PlanNodeStatus::Visited
    } else {
        PlanNodeStatus::Upcoming
    }
}

/// The same derivation over the native record: quiz CALLS only (any
/// state — a dangling call still moves position; results feed nothing).
/// A posed plugin teach question tags position through its snapshot
/// input; attempt/unreadable annotations never do.
/// TS: `derivePlanStatusesLh` in `src/core/contracts/plan.ts:135-155`.
pub fn derive_plan_statuses_lh(tree: &PlanTree, messages: &[Value]) -> DerivedPlanStatuses {
    let ids: HashSet<&str> = tree.nodes.iter().map(|n| n.id.as_str()).collect();
    let mut runs: Vec<String> = Vec::new();
    for m in messages {
        if m.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(content) = m.get("content").and_then(Value::as_array) else {
            continue;
        };
        for (content_index, block) in content.iter().enumerate() {
            if block.get("type").and_then(Value::as_str) != Some("toolCall") {
                continue;
            }
            let annotation = read_plugin_question_message_annotation(m, content_index);
            let input: &Value = match &annotation {
                PluginQuestionAnnotationRead::Posed { snapshot } => {
                    if snapshot.variant != "teach" {
                        continue;
                    }
                    &snapshot.input
                }
                PluginQuestionAnnotationRead::Absent => {
                    let name = block.get("name").and_then(Value::as_str).unwrap_or("");
                    if name != "quiz" && name != "explain" {
                        continue;
                    }
                    block.get("arguments").unwrap_or(&Value::Null)
                }
                PluginQuestionAnnotationRead::Attempt { .. }
                | PluginQuestionAnnotationRead::Unreadable { .. } => continue,
            };
            let Some(node_id) = input.get("nodeId").and_then(Value::as_str) else {
                continue;
            };
            if !ids.contains(node_id) {
                continue; // untagged/unknown — moves nothing
            }
            if runs.last().is_none_or(|last| last != node_id) {
                runs.push(node_id.to_string());
            }
        }
    }
    let current = runs.last().cloned();
    let visited = if runs.len() > 1 {
        runs[..runs.len() - 1].iter().cloned().collect()
    } else {
        HashSet::new()
    };
    DerivedPlanStatuses { current, visited }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tree() -> PlanTree {
        PlanTree {
            nodes: [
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
            ]
            .to_vec(),
            edges: vec![PlanEdge {
                from: "a".into(),
                to: "b".into(),
            }],
            version: 1,
        }
    }

    fn quiz(node_id: &str) -> Value {
        json!({"id": "m1", "role": "assistant", "content": [
            {"type": "toolCall", "id": "c1", "name": "quiz", "arguments": {"nodeId": node_id}}
        ], "timestamp": 1})
    }

    // parity: learnharness/src/core/contracts/plan.ts:135-155 — spec 03 §6.1
    #[test]
    fn statuses_derive_from_calls_only_with_consecutive_collapse() {
        let t = tree();
        let msgs = vec![quiz("a"), quiz("a"), quiz("b"), quiz("a")];
        let s = derive_plan_statuses_lh(&t, &msgs);
        assert_eq!(s.current.as_deref(), Some("a"));
        assert!(s.visited.contains("a") && s.visited.contains("b"));
        assert_eq!(derived_node_status(&s, "a"), PlanNodeStatus::Current);
        assert_eq!(derived_node_status(&s, "b"), PlanNodeStatus::Visited);

        let s = derive_plan_statuses_lh(&t, &[]);
        assert_eq!(s.current, None);
        assert!(s.visited.is_empty());
        assert_eq!(derived_node_status(&s, "a"), PlanNodeStatus::Upcoming);

        // Unknown node ids move nothing; explain tags like quiz.
        let explain = json!({"id": "m2", "role": "assistant", "content": [
            {"type": "toolCall", "id": "c2", "name": "explain", "arguments": {"nodeId": "b"}}
        ]});
        let s = derive_plan_statuses_lh(&t, &[quiz("nope"), explain]);
        assert_eq!(s.current.as_deref(), Some("b"));
    }

    fn posed_message(variant: &str, node_id: &str) -> Value {
        json!({
            "id": "pm1", "role": "assistant",
            "content": [{"type": "toolCall", "id": "pc1", "name": "plugin_quiz", "arguments": {}}],
            "lhQuestions": {"0": {
                "protocolVersion": 1, "pluginId": "p1", "typeId": "t1",
                "label": "L", "variant": variant,
                "questionId": "q1",
                "occurrence": {"messageId": "pm1", "contentIndex": 0, "toolCallId": "pc1", "toolName": "plugin_quiz"},
                "contractVersion": 1,
                "input": {"question": "Q?", "payload": {}, "type": "check", "nodeId": node_id},
                "questionSchema": {"type": "object"}, "answerSchema": {"type": "object"},
                "showThinking": true, "requiresAnswerRefinement": false
            }},
            "timestamp": 1
        })
    }

    // parity: learnharness/src/core/contracts/plan.ts:143-146 — spec 03 §6.1
    #[test]
    fn plugin_teach_poses_tag_position_probe_does_not() {
        let t = tree();
        let s = derive_plan_statuses_lh(&t, &[posed_message("teach", "b")]);
        assert_eq!(
            s.current.as_deref(),
            Some("b"),
            "snapshot input tags, any tool name"
        );
        let s = derive_plan_statuses_lh(&t, &[posed_message("probe", "b")]);
        assert_eq!(s.current, None, "probe-variant poses never tag");

        // A visibility-only attempt on a quiz-named call never tags.
        let mut attempt: Value = posed_message("teach", "b");
        let q = attempt["lhQuestions"]["0"].as_object_mut().unwrap();
        for field in [
            "questionId",
            "occurrence",
            "contractVersion",
            "input",
            "questionSchema",
            "answerSchema",
            "showThinking",
            "requiresAnswerRefinement",
        ] {
            q.remove(field);
        }
        attempt["content"][0]["name"] = json!("quiz");
        let s = derive_plan_statuses_lh(&t, &[attempt]);
        assert_eq!(
            s.current, None,
            "attempt annotations are skipped even for quiz calls"
        );
    }
}
