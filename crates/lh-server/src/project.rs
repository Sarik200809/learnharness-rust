//! Record → UI view. TS: `projectView` in `src/core/view.ts` (first slice).

use std::collections::HashMap;

use lh_core::chat::{ChatKind, ChatRecord};
use lh_core::messages;
use serde_json::Value;

use crate::view::*;

const QUESTION_TOOLS: [&str; 5] = ["probe", "quiz", "recall", "explain", "ask_user_question"];

pub(crate) fn project_view(record: &ChatRecord, running: bool, streaming: Option<String>, error: Option<String>) -> SessionView {
    let msgs = record.messages();
    let results: HashMap<&str, &Value> = msgs
        .iter()
        .filter(|m| messages::role(m) == "toolResult")
        .filter_map(|m| Some((m.get("toolCallId")?.as_str()?, m)))
        .collect();

    let mut items = Vec::new();
    let mut last_problem_solution: Option<String> = None;
    let mut plan_nodes: Vec<(String, String)> = Vec::new();
    let mut plan_edges: Vec<(String, String)> = Vec::new();
    let mut had_problem = false;
    let mut active_problem = false;

    for m in msgs {
        let id = messages::id(m).unwrap_or_default().to_string();
        match messages::role(m) {
            "user" => {
                let text = messages::text_of(m);
                if !text.is_empty() {
                    items.push(ViewItem::User { id, text });
                }
            }
            "assistant" => {
                let thinking = thinking_of(m);
                let text = messages::text_of(m);
                if !text.trim().is_empty() || thinking.is_some() {
                    items.push(ViewItem::Assistant { id: id.clone(), markdown: text, thinking: thinking.clone() });
                }
                for call in messages::tool_calls(m) {
                    let call_id = call.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
                    let name = call.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
                    let args = call.get("arguments").cloned().unwrap_or(Value::Null);
                    let result = results.get(call_id.as_str()).copied();
                    if name == "problem" {
                        had_problem = true;
                        active_problem = true;
                        last_problem_solution = args
                            .get("modelSolution")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                    } else if name == "conclude" {
                        active_problem = false;
                    }
                    let item = project_call(&call_id, &name, &args, result, last_problem_solution.as_deref());
                    if let ViewItem::Plan { nodes, edges } = &item {
                        plan_nodes = nodes.clone();
                        plan_edges = edges.clone();
                    }
                    items.push(item);
                }
                if let Some(err) = m.get("errorMessage").and_then(Value::as_str) {
                    if m.get("stopReason").and_then(Value::as_str) == Some("error") {
                        items.push(ViewItem::Notice { text: format!("The model request failed: {err}") });
                    }
                }
            }
            "custom" => {
                let ct = m.get("customType").and_then(Value::as_str).unwrap_or_default();
                let display = m.get("display").and_then(Value::as_bool).unwrap_or(false);
                match ct {
                    "compaction" => {
                        items.push(ViewItem::Notice { text: "Context compacted".to_string() });
                    }
                    "probe-handoff" => {
                        items.push(ViewItem::PhaseDivider { phase: "plan".to_string(), node_count: None });
                    }
                    "practice-thinking" => {
                        let text = m
                            .pointer("/details/text")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| messages::text_of(m));
                        if !text.trim().is_empty() {
                            items.push(ViewItem::UserThinking { text });
                        }
                    }
                    "practice-next" => {
                        items.push(ViewItem::Notice { text: "→ Next problem".to_string() });
                    }
                    "problem-dismissed" => {
                        active_problem = false;
                    }
                    "plan-block" => {
                        if let Some(tree) = m.pointer("/details/tree") {
                            let (ns, es) = extract_tree(tree);
                            if !ns.is_empty() {
                                plan_nodes = ns;
                                plan_edges = es;
                            }
                        }
                    }
                    "graph-context" | "subagent-steer" | "subagent-abort" => {}
                    _ if display => {
                        let text = short(&messages::text_of(m), 280);
                        if !text.trim().is_empty() {
                            items.push(ViewItem::Notice { text });
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    let practice = record.kind() == ChatKind::Practice;
    let context_tokens = last_context_tokens(msgs);
    let total_cost = total_recorded_cost(record);
    let session_model = session_model_of(record);
    let practice_pause = practice && had_problem && !active_problem && !running;

    SessionView {
        chat_id: record.id().to_string(),
        title: record.title().to_string(),
        practice,
        items,
        running,
        streaming: streaming.filter(|s| !s.is_empty()),
        error,
        phase: phase_of(msgs),
        plan_nodes,
        plan_edges,
        context_tokens,
        total_cost,
        session_model,
        practice_pause,
    }
}

/// The phase of a native record. TS `phaseAt3Lh` (`src/core/phases.ts:148`):
/// probe → plan at the clean `probe_done` result; plan → teach at the first
/// assistant message carrying a `quiz`/`explain` call with a non-empty `nodeId`.
/// Plugin question annotations are not ported yet.
pub(crate) fn phase_of(msgs: &[Value]) -> &'static str {
    let mut probe_done_calls = std::collections::HashSet::new();
    let mut phase = "probe";
    for m in msgs {
        match messages::role(m) {
            "assistant" => {
                for c in messages::tool_calls(m) {
                    let name = c.get("name").and_then(Value::as_str).unwrap_or_default();
                    if name == "probe_done" {
                        if let Some(id) = c.get("id").and_then(Value::as_str) {
                            probe_done_calls.insert(id.to_string());
                        }
                    }
                    if phase == "plan"
                        && (name == "quiz" || name == "explain")
                        && c.pointer("/arguments/nodeId").and_then(Value::as_str).is_some_and(|s| !s.is_empty())
                    {
                        phase = "teach";
                    }
                }
            }
            "toolResult" if phase == "probe" => {
                let clean = m.get("toolName").and_then(Value::as_str) == Some("probe_done")
                    && m.get("isError") != Some(&Value::Bool(true))
                    && m.pointer("/details/ok") != Some(&Value::Bool(false));
                if clean && m.get("toolCallId").and_then(Value::as_str).is_some_and(|id| probe_done_calls.contains(id)) {
                    phase = "plan";
                }
            }
            _ => {}
        }
    }
    phase
}

/// An unanswered question call exists. TS `danglingQuestionOf`.
pub(crate) fn has_pending_question(msgs: &[Value]) -> bool {
    messages::unanswered_tool_calls(msgs)
        .iter()
        .any(|c| c.get("name").and_then(Value::as_str).is_some_and(lh_agent::is_question_tool))
}

/// Practice: the last `problem` call has no later `conclude`. TS `activeProblemOf` (simplified).
pub(crate) fn has_pending_problem(msgs: &[Value]) -> bool {
    let mut open = false;
    for m in msgs.iter().filter(|m| messages::role(m) == "assistant") {
        for c in messages::tool_calls(m) {
            match c.get("name").and_then(Value::as_str) {
                Some("problem") => open = true,
                Some("conclude") => open = false,
                _ => {}
            }
        }
    }
    open
}

fn thinking_of(m: &Value) -> Option<String> {
    let t: Vec<&str> = m
        .get("content")?
        .as_array()?
        .iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("thinking"))
        .filter_map(|b| b.get("thinking").and_then(Value::as_str))
        .collect();
    (!t.is_empty()).then(|| t.join("\n\n"))
}

fn extract_tree(tree: &Value) -> (Vec<(String, String)>, Vec<(String, String)>) {
    let nodes = tree
        .get("nodes")
        .and_then(Value::as_array)
        .map(|ns| ns.iter().map(|n| (str_of(n, "id"), str_of(n, "title"))).collect())
        .unwrap_or_default();
    let edges = tree
        .get("edges")
        .and_then(Value::as_array)
        .map(|es| es.iter().map(|e| (str_of(e, "from"), str_of(e, "to"))).collect())
        .unwrap_or_default();
    (nodes, edges)
}

fn last_context_tokens(msgs: &[Value]) -> Option<u64> {
    for m in msgs.iter().rev() {
        if messages::role(m) == "custom" && m.get("customType").and_then(Value::as_str) == Some("compaction") {
            return None;
        }
        if messages::role(m) == "assistant" {
            if let Some(u) = m.get("usage").and_then(Value::as_object) {
                if let Some(t) = u.get("totalTokens").and_then(Value::as_u64) {
                    if t > 0 {
                        return Some(t);
                    }
                }
                let sum = u.get("input").and_then(Value::as_u64).unwrap_or(0)
                    + u.get("output").and_then(Value::as_u64).unwrap_or(0)
                    + u.get("cacheRead").and_then(Value::as_u64).unwrap_or(0)
                    + u.get("cacheWrite").and_then(Value::as_u64).unwrap_or(0);
                if sum > 0 {
                    return Some(sum);
                }
            }
        }
    }
    None
}

fn total_recorded_cost(record: &ChatRecord) -> Option<f64> {
    let has_turns = record
        .0
        .get("turns")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    if !has_turns {
        return None;
    }
    let mut sum = 0.0_f64;
    let mut priced = false;
    for m in record.messages() {
        if messages::role(m) == "assistant" {
            if let Some(c) = m.pointer("/usage/cost/total").and_then(Value::as_f64) {
                sum += c;
                priced = true;
            }
        }
    }
    priced.then_some(sum)
}

fn session_model_of(record: &ChatRecord) -> Option<(String, String, Option<String>)> {
    let s = record.0.get("settings")?;
    let m = s.get("model")?;
    let provider = m.get("provider").and_then(Value::as_str)?.to_string();
    let id = m.get("id").and_then(Value::as_str)?.to_string();
    let thinking = s
        .get("thinkingLevel")
        .and_then(Value::as_str)
        .map(str::to_string);
    Some((provider, id, thinking))
}

fn project_call(
    call_id: &str,
    name: &str,
    args: &Value,
    result: Option<&Value>,
    last_problem_solution: Option<&str>,
) -> ViewItem {
    let is_error = result.and_then(|r| r.get("isError")).and_then(Value::as_bool).unwrap_or(false);
    if QUESTION_TOOLS.contains(&name) && !is_error {
        return ViewItem::Question(question_view(call_id, name, args, result));
    }
    if name == "problem" && !is_error {
        return ViewItem::Problem {
            statement: args.get("statement").and_then(Value::as_str).unwrap_or_default().to_string(),
        };
    }
    if name == "conclude" && !is_error {
        let outcome = args.get("outcome").and_then(Value::as_str).unwrap_or_default().to_string();
        let verdict = args.get("verdict").and_then(Value::as_str).unwrap_or_default().to_string();
        let model_solution = result
            .and_then(|r| r.pointer("/details/modelSolution"))
            .and_then(Value::as_str)
            .or_else(|| args.get("solutionReveal").and_then(Value::as_str))
            .or(last_problem_solution)
            .unwrap_or_default()
            .to_string();
        return ViewItem::Conclude { outcome, verdict, model_solution };
    }
    if name == "send_to_user" && !is_error {
        return ViewItem::Assistant {
            id: call_id.to_string(),
            markdown: args.get("message").and_then(Value::as_str).unwrap_or_default().to_string(),
            thinking: None,
        };
    }
    if name == "plan_init" && !is_error {
        if let Some(tree) = result.and_then(|r| r.get("details")).and_then(|d| d.get("tree")) {
            let (nodes, edges) = extract_tree(tree);
            return ViewItem::Plan { nodes, edges };
        }
    }
    let summary = match (name, args) {
        ("read" | "ls", a) => a.get("path").and_then(Value::as_str).unwrap_or("~").to_string(),
        ("find" | "grep", a) => a.get("pattern").and_then(Value::as_str).unwrap_or_default().to_string(),
        ("list_propositions", a) => a.get("sessionId").and_then(Value::as_str).unwrap_or_default().to_string(),
        ("research" | "demo" | "visual" | "pdf", _) => {
            if result.is_some() {
                "Dispatched".to_string()
            } else {
                String::new()
            }
        }
        (_, a) if is_error => {
            let _ = a;
            result.map(messages::text_of).map(|t| short(&t, 200)).unwrap_or_default()
        }
        _ => String::new(),
    };
    ViewItem::Tool { tool_call_id: call_id.to_string(), name: name.to_string(), summary, is_error }
}

fn question_view(call_id: &str, name: &str, args: &Value, result: Option<&Value>) -> QuestionView {
    // Display order: quiz/probe options are shuffled by the call id exactly
    // as the TS dock does (`questionDisplayOptions`); an answered card shows
    // the snapshot saved with the answer, whose indices the answer uses.
    let (display, _) = lh_agent::display_options(name, call_id, args);
    let snapshot: Option<Vec<OptionView>> = result
        .and_then(|r| r.pointer("/details/options"))
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .map(|a| {
            a.iter()
                .enumerate()
                .map(|(i, o)| {
                    let label = o.get("label").and_then(Value::as_str).unwrap_or_default().to_string();
                    let description = display.iter().find(|d| d.label == label).and_then(|d| d.description.clone());
                    OptionView { index: o.get("index").and_then(Value::as_u64).map(|n| n as usize).unwrap_or(i + 1), label, description }
                })
                .collect()
        });
    let options: Vec<OptionView> = snapshot.unwrap_or_else(|| {
        display
            .iter()
            .enumerate()
            .map(|(i, o)| OptionView { index: i + 1, label: o.label.clone(), description: o.description.clone() })
            .collect()
    });
    let args_correct_indices: Vec<usize> =
        if lh_agent::question_kind(name) == "quiz" { lh_agent::options::correct_indices(args, &display) } else { vec![] };
    let answer = result.map(|r| {
        let d = r.get("details").cloned().unwrap_or(Value::Null);
        let dismissed = d.get("dismissed").and_then(Value::as_bool) == Some(true);
        let dont_know = d.get("dontKnow").and_then(Value::as_bool) == Some(true);
        let selected_indices: Vec<usize> = d
            .get("answers")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.get("index").and_then(Value::as_u64).map(|v| v as usize))
                    .collect()
            })
            .unwrap_or_default();
        let correct_indices: Vec<usize> = d
            .get("correctIndices")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|x| x.as_u64().map(|v| v as usize)).collect())
            .filter(|v: &Vec<usize>| !v.is_empty())
            .unwrap_or_else(|| args_correct_indices.clone());
        let text = d
            .get("text")
            .or_else(|| d.get("answer"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let other = d
            .get("other")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let summary = if dismissed {
            "Skipped".to_string()
        } else if dont_know {
            "I don't know".to_string()
        } else {
            let labels: Vec<String> = d
                .get("answers")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|x| x.get("label").and_then(Value::as_str).map(str::to_string)).collect())
                .unwrap_or_default();
            let extra = text.as_ref().or(other.as_ref());
            match (labels.is_empty(), extra) {
                (false, Some(t)) => format!("{} — {}", labels.join("; "), t),
                (false, None) => labels.join("; "),
                (true, Some(t)) => t.clone(),
                (true, None) => short(&messages::text_of(r), 200),
            }
        };
        let correct = d.get("correct").and_then(Value::as_bool).or_else(|| {
            let text = messages::text_of(r);
            serde_json::from_str::<Value>(&text).ok()?.get("correct")?.as_bool()
        });
        let confidence = d.get("confidence").and_then(Value::as_u64).map(|v| v.min(100) as u8);
        let thinking = d
            .get("thinking")
            .or_else(|| d.get("note"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let reading_thinking = d
            .get("readingThinking")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let committed = d
            .get("committed")
            .and_then(Value::as_str)
            .or_else(|| args.get("committed").and_then(Value::as_str))
            .or_else(|| args.get("answer").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        AnswerView {
            summary,
            correct,
            explanation: d
                .get("explanation")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| args.get("explanation").and_then(Value::as_str).map(str::to_string)),
            selected_indices,
            correct_indices,
            dont_know,
            dismissed,
            confidence,
            thinking,
            reading_thinking,
            committed,
            text,
            other,
        }
    });
    QuestionView {
        tool_call_id: call_id.to_string(),
        tool: name.to_string(),
        question_type: args
            .get("questionType")
            .or_else(|| args.get("type"))
            .and_then(Value::as_str)
            .map(str::to_string),
        free_text: matches!(name, "recall" | "explain"),
        graded: name != "ask_user_question",
        question: args.get("question").and_then(Value::as_str).unwrap_or_default().to_string(),
        details: args.get("details").and_then(Value::as_str).map(str::to_string),
        options,
        multi_select: args.get("multiSelect").and_then(Value::as_bool).unwrap_or(false),
        answer,
    }
}

fn str_of(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn short(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn golden(name: &str) -> ChatRecord {
        let path = format!("{}/../../learnharness/tests/fixtures/golden-data/chats/{name}", env!("CARGO_MANIFEST_DIR"));
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn projects_the_golden_teaching_chat() {
        let v = project_view(&golden("chat_mv27rrra_feff23b6.json"), false, None, None);
        assert!(v.items.iter().any(|i| matches!(i, ViewItem::User { .. })));
        let questions: Vec<_> = v.items.iter().filter_map(|i| if let ViewItem::Question(q) = i { Some(q) } else { None }).collect();
        assert!(questions.len() >= 4, "golden chat has several answered questions");
        let ask = questions.iter().find(|q| q.tool == "ask_user_question").unwrap();
        assert!(!ask.graded);
        assert!(ask.answer.is_some());
        let probe = questions.iter().find(|q| q.tool == "probe" && q.answer.as_ref().and_then(|a| a.correct) == Some(true));
        assert!(probe.is_some(), "a correctly answered probe is projected");
        assert!(v.items.iter().any(|i| matches!(i, ViewItem::Plan { nodes, .. } if nodes.len() == 14)));
    }

    #[test]
    fn projects_the_golden_practice_chat() {
        let v = project_view(&golden("chat_mv293wv5_10656952.json"), false, None, None);
        assert!(v.practice);
        assert!(!v.items.is_empty());
    }
}
