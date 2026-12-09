//! Record → UI view. TS: `projectView` in `src/core/view.ts` (first slice).

use std::collections::HashMap;

use lh_core::chat::{ChatKind, ChatRecord, TurnUsage};
use lh_core::messages;
use serde_json::Value;

use crate::pricing::PriceCatalog;
use crate::view::*;

const QUESTION_TOOLS: [&str; 5] = ["probe", "quiz", "recall", "explain", "ask_user_question"];

pub(crate) fn project_view(
    record: &ChatRecord,
    catalog: &PriceCatalog,
    running: bool,
    streaming: Option<String>,
    error: Option<String>,
) -> SessionView {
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
    // Insertion index (into `items`) just after the last successful
    // `plan_init` call of the FOLLOWING assistant group — the splice
    // target for a plan-block marker. TS `lastSuccessfulPlanInit`
    // (`src/core/view.ts:130-138`) + the marker case at
    // `src/core/view.ts:521-530`: the marker splices its frozen block
    // into the preceding assistant group iff that group carries a
    // successful plan_init, and nowhere else. Reset at every group
    // boundary (a pushed user/marker row).
    let mut group_plan_pos: Option<usize> = None;
    let mut had_problem = false;
    let mut active_problem = false;

    // The active compaction (owner round 14): the fold emits the CUT
    // DIVIDER immediately BEFORE the first kept message (TS view.ts:185-202).
    // Everything before it stays visible; only the MODEL's context jumps.
    let active_compaction = lh_core::compaction::active_compaction_of(msgs).cloned();
    let active_details = active_compaction
        .as_ref()
        .and_then(lh_core::compaction::compaction_details);

    for m in msgs {
        let id = messages::id(m).unwrap_or_default().to_string();
        if let (Some(marker), Some(details)) = (&active_compaction, &active_details) {
            if id == details.first_kept_message_id && !details.first_kept_message_id.is_empty() {
                items.push(ViewItem::CompactionCut {
                    id: format!("cut_{}", messages::id(marker).unwrap_or_default()),
                    content: messages::text_of(marker),
                    details: details.clone(),
                });
            }
        }
        match messages::role(m) {
            "user" => {
                let text = messages::text_of(m);
                if !text.is_empty() {
                    items.push(ViewItem::User { id, text });
                }
                // A user row ends the assistant group: a later marker
                // has no preceding group to splice into (TS
                // `projectView` grouping, `src/core/view.ts:16-20`).
                group_plan_pos = None;
            }
            "assistant" => {
                let thinking = thinking_of(m);
                let text = messages::text_of(m);
                if !text.trim().is_empty() || thinking.is_some() {
                    items.push(ViewItem::Assistant {
                        id: id.clone(),
                        markdown: text,
                        thinking: thinking.clone(),
                    });
                }
                for call in messages::tool_calls(m) {
                    let call_id = call
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let name = call
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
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
                    if name == "plan_init" {
                        let is_error = result
                            .and_then(|r| r.get("isError"))
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        // TS `lastSuccessfulPlanInit`
                        // (`src/core/view.ts:130-138`): a plan_init part
                        // whose applied result `output.ok === true`
                        // (an errored result never sets `output`).
                        let ok = !is_error
                            && result.and_then(|r| r.pointer("/details/ok"))
                                == Some(&Value::Bool(true));
                        if ok {
                            // The call renders no row of its own: the
                            // presentation is the marker's frozen block,
                            // spliced right after this call
                            // (`src/core/view.ts:521-530`).
                            group_plan_pos = Some(items.len());
                        }
                        // Top-level plan (popup source): the latest
                        // plan_init tool output's tree (TS
                        // `src/core/contracts/plan.ts:111-113`).
                        if !is_error {
                            if let Some(tree) = result
                                .and_then(|r| r.get("details"))
                                .and_then(|d| d.get("tree"))
                            {
                                let (ns, es) = extract_tree(tree);
                                plan_nodes = ns;
                                plan_edges = es;
                            }
                        }
                        if ok {
                            continue;
                        }
                        // Failed or still-pending plan_init falls
                        // through as a plain tool row.
                    }
                    let item = project_call(
                        &call_id,
                        &name,
                        &args,
                        result,
                        last_problem_solution.as_deref(),
                    );
                    items.push(item);
                }
                if let Some(err) = m.get("errorMessage").and_then(Value::as_str) {
                    if m.get("stopReason").and_then(Value::as_str) == Some("error") {
                        items.push(ViewItem::Notice {
                            text: format!("The model request failed: {err}"),
                        });
                    }
                }
            }
            "custom" => {
                let ct = m
                    .get("customType")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let display = m.get("display").and_then(Value::as_bool).unwrap_or(false);
                match ct {
                    "compaction" => {
                        // THE MOMENT DIVIDER (TS `data-compaction`,
                        // view.ts:502-519): minimal centered text at the
                        // compaction moment, carrying {content, details}.
                        group_plan_pos = None;
                        items.push(ViewItem::CompactionMoment {
                            id: id.clone(),
                            content: messages::text_of(m),
                            details: m.get("details").cloned().unwrap_or(Value::Null),
                        });
                    }
                    "probe-handoff" => {
                        group_plan_pos = None;
                        items.push(ViewItem::PhaseDivider {
                            phase: "plan".to_string(),
                            node_count: None,
                        });
                    }
                    "practice-thinking" => {
                        let text = m
                            .pointer("/details/text")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| messages::text_of(m));
                        if !text.trim().is_empty() {
                            group_plan_pos = None;
                            items.push(ViewItem::UserThinking { text });
                        }
                    }
                    "practice-next" => {
                        group_plan_pos = None;
                        items.push(ViewItem::Notice {
                            text: "→ Next problem".to_string(),
                        });
                    }
                    "problem-dismissed" => {
                        active_problem = false;
                    }
                    "plan-block" => {
                        // Splice the marker's frozen block into the
                        // preceding assistant group, in flow right
                        // after its last successful plan_init call —
                        // and nowhere else: no preceding group, or a
                        // group with no successful plan_init, drops
                        // the marker (TS `src/core/view.ts:521-530`).
                        // The block rides at `details.block`
                        // (`src/core/native-messages.ts:286-299`),
                        // NEVER re-derived at render. TS ignores
                        // `details.planCallId` for position; so do we.
                        if let Some(pos) = group_plan_pos {
                            if let Some(block) =
                                m.pointer("/details/block").and_then(extract_plan_block)
                            {
                                items.insert(pos, ViewItem::Plan { block });
                            }
                        }
                    }
                    "graph-context" | "subagent-steer" | "subagent-abort" => {}
                    _ if display => {
                        let text = short(&messages::text_of(m), 280);
                        if !text.trim().is_empty() {
                            group_plan_pos = None;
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
    let total_cost = total_cost_of(record, catalog);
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
                        && c.pointer("/arguments/nodeId")
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.is_empty())
                    {
                        phase = "teach";
                    }
                }
            }
            "toolResult" if phase == "probe" => {
                let clean = m.get("toolName").and_then(Value::as_str) == Some("probe_done")
                    && m.get("isError") != Some(&Value::Bool(true))
                    && m.pointer("/details/ok") != Some(&Value::Bool(false));
                if clean
                    && m.get("toolCallId")
                        .and_then(Value::as_str)
                        .is_some_and(|id| probe_done_calls.contains(id))
                {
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
    messages::unanswered_tool_calls(msgs).iter().any(|c| {
        c.get("name")
            .and_then(Value::as_str)
            .is_some_and(lh_agent::is_question_tool)
    })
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
        .map(|ns| {
            ns.iter()
                .map(|n| (str_of(n, "id"), str_of(n, "title")))
                .collect()
        })
        .unwrap_or_default();
    let edges = tree
        .get("edges")
        .and_then(Value::as_array)
        .map(|es| {
            es.iter()
                .map(|e| (str_of(e, "from"), str_of(e, "to")))
                .collect()
        })
        .unwrap_or_default();
    (nodes, edges)
}

/// Parse a plan-block marker's frozen `details.block` snapshot. TS
/// `PlanBlockData` (`src/core/contracts/chat.ts:277-290`): `kind`
/// (`"full"`), `at`, `current` (`null` = none), `nodes[{id,title,
/// status}]`, `edges[{from,to}]`. `None` when the snapshot is absent
/// (a malformed marker splices nothing, as the dead `details.tree`
/// read spliced nothing before it).
fn extract_plan_block(block: &Value) -> Option<PlanBlockView> {
    let nodes = block.get("nodes")?.as_array()?;
    Some(PlanBlockView {
        kind: str_of(block, "kind"),
        at: str_of(block, "at"),
        current: block
            .get("current")
            .and_then(Value::as_str)
            .map(str::to_string),
        nodes: nodes
            .iter()
            .map(|n| PlanNodeView {
                id: str_of(n, "id"),
                title: str_of(n, "title"),
                status: str_of(n, "status"),
            })
            .collect(),
        edges: block
            .get("edges")
            .and_then(Value::as_array)
            .map(|es| {
                es.iter()
                    .map(|e| (str_of(e, "from"), str_of(e, "to")))
                    .collect()
            })
            .unwrap_or_default(),
    })
}

fn last_context_tokens(msgs: &[Value]) -> Option<u64> {
    for m in msgs.iter().rev() {
        if messages::role(m) == "custom"
            && m.get("customType").and_then(Value::as_str) == Some("compaction")
        {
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

/// The record's `turns` usage log, parsed per entry (a malformed
/// entry is skipped, as the old projection tolerated). TS:
/// `ChatRecord.turns` (`src/core/contracts/chat.ts:39`).
fn record_turns(record: &ChatRecord) -> Vec<TurnUsage> {
    record
        .0
        .get("turns")
        .and_then(Value::as_array)
        .map(|turns| {
            turns
                .iter()
                .filter_map(|t| serde_json::from_value::<TurnUsage>(t.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// Read-time session cost over the `turns` log — never the stamped
/// `usage.cost.total` on messages (TS money-channel law, D11).
/// `Some(cost)` only when at least one turn priced; otherwise `None`
/// (the view renders "—", never a fake $0): no turns, or every turn
/// unpriced/subscription. TS: `sessionCost` (`src/core/prices.ts:78`)
/// gated by StatsBar's priced-count rule
/// (`components/stats-bar.tsx:100-106`).
fn total_cost_of(record: &ChatRecord, catalog: &PriceCatalog) -> Option<f64> {
    let turns = record_turns(record);
    if turns.is_empty() {
        return None;
    }
    let pricing = catalog.session_cost(&turns);
    (pricing.priced_count(turns.len()) > 0).then_some(pricing.cost)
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
    let is_error = result
        .and_then(|r| r.get("isError"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if QUESTION_TOOLS.contains(&name) && !is_error {
        return ViewItem::Question(question_view(call_id, name, args, result));
    }
    if name == "problem" && !is_error {
        return ViewItem::Problem {
            statement: args
                .get("statement")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        };
    }
    if name == "conclude" && !is_error {
        let outcome = args
            .get("outcome")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let verdict = args
            .get("verdict")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let model_solution = result
            .and_then(|r| r.pointer("/details/modelSolution"))
            .and_then(Value::as_str)
            .or_else(|| args.get("solutionReveal").and_then(Value::as_str))
            .or(last_problem_solution)
            .unwrap_or_default()
            .to_string();
        return ViewItem::Conclude {
            outcome,
            verdict,
            model_solution,
        };
    }
    if name == "send_to_user" && !is_error {
        return ViewItem::Assistant {
            id: call_id.to_string(),
            markdown: args
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            thinking: None,
        };
    }
    // A successful `plan_init` renders no row here: its presentation
    // is the plan-block marker's frozen snapshot, spliced by the
    // caller (see the `plan_init` pre-handling in `project_view`).
    // Failed/pending plan_inits fall through to the tool row below.
    let summary = match (name, args) {
        ("read" | "ls", a) => a
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("~")
            .to_string(),
        ("find" | "grep", a) => a
            .get("pattern")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        ("list_propositions", a) => a
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        ("research" | "demo" | "visual" | "pdf", _) => {
            if result.is_some() {
                "Dispatched".to_string()
            } else {
                String::new()
            }
        }
        (_, a) if is_error => {
            let _ = a;
            result
                .map(messages::text_of)
                .map(|t| short(&t, 200))
                .unwrap_or_default()
        }
        _ => String::new(),
    };
    ViewItem::Tool {
        tool_call_id: call_id.to_string(),
        name: name.to_string(),
        summary,
        is_error,
    }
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
                    let label = o
                        .get("label")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let description = display
                        .iter()
                        .find(|d| d.label == label)
                        .and_then(|d| d.description.clone());
                    OptionView {
                        index: o
                            .get("index")
                            .and_then(Value::as_u64)
                            .map(|n| n as usize)
                            .unwrap_or(i + 1),
                        label,
                        description,
                    }
                })
                .collect()
        });
    let options: Vec<OptionView> = snapshot.unwrap_or_else(|| {
        display
            .iter()
            .enumerate()
            .map(|(i, o)| OptionView {
                index: i + 1,
                label: o.label.clone(),
                description: o.description.clone(),
            })
            .collect()
    });
    let args_correct_indices: Vec<usize> = if lh_agent::question_kind(name) == "quiz" {
        lh_agent::options::correct_indices(args, &display)
    } else {
        vec![]
    };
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
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_u64().map(|v| v as usize))
                    .collect()
            })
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
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.get("label").and_then(Value::as_str).map(str::to_string))
                        .collect()
                })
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
            serde_json::from_str::<Value>(&text)
                .ok()?
                .get("correct")?
                .as_bool()
        });
        let confidence = d
            .get("confidence")
            .and_then(Value::as_u64)
            .map(|v| v.min(100) as u8);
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
                .or_else(|| {
                    args.get("explanation")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                }),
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
        question: args
            .get("question")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        details: args
            .get("details")
            .and_then(Value::as_str)
            .map(str::to_string),
        options,
        multi_select: args
            .get("multiSelect")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        answer,
    }
}

fn str_of(v: &Value, k: &str) -> String {
    v.get(k)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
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
        let path = format!(
            "{}/../../learnharness/tests/fixtures/golden-data/chats/{name}",
            env!("CARGO_MANIFEST_DIR")
        );
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn projects_the_golden_teaching_chat() {
        let v = project_view(
            &golden("chat_mv27rrra_feff23b6.json"),
            &PriceCatalog::empty(),
            false,
            None,
            None,
        );
        assert!(v.items.iter().any(|i| matches!(i, ViewItem::User { .. })));
        let questions: Vec<_> = v
            .items
            .iter()
            .filter_map(|i| {
                if let ViewItem::Question(q) = i {
                    Some(q)
                } else {
                    None
                }
            })
            .collect();
        assert!(
            questions.len() >= 4,
            "golden chat has several answered questions"
        );
        let ask = questions
            .iter()
            .find(|q| q.tool == "ask_user_question")
            .unwrap();
        assert!(!ask.graded);
        assert!(ask.answer.is_some());
        let probe = questions
            .iter()
            .find(|q| q.tool == "probe" && q.answer.as_ref().and_then(|a| a.correct) == Some(true));
        assert!(probe.is_some(), "a correctly answered probe is projected");
        // parity: learnharness/src/core/view.ts:521-530 — the golden
        // record carries two plan-block markers (details.block,
        // src/core/native-messages.ts:286-299); each splices its
        // FROZEN snapshot in flow after the group's last successful
        // plan_init. Statuses ride the snapshot, never re-derived.
        let plans: Vec<&PlanBlockView> = v
            .items
            .iter()
            .filter_map(|i| {
                if let ViewItem::Plan { block } = i {
                    Some(block)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(plans.len(), 2, "one plan block per plan-block marker");
        assert_eq!(plans[0].kind, "full");
        assert_eq!(plans[0].at, "2026-10-10T10:01:17.871Z");
        assert_eq!(plans[0].nodes.len(), 14);
        assert_eq!(plans[0].edges.len(), 16);
        assert_eq!(plans[0].current.as_deref(), Some("predict"));
        assert!(plans[0]
            .nodes
            .iter()
            .all(|n| n.status == "upcoming" || n.id == "predict"));
        assert_eq!(
            plans[0]
                .nodes
                .iter()
                .find(|n| n.id == "predict")
                .map(|n| n.status.as_str()),
            Some("current")
        );
        assert_eq!(plans[1].nodes.len(), 14);
        assert_eq!(plans[1].edges.len(), 19);
        assert_eq!(plans[1].current.as_deref(), Some("correct"));
        let visited: Vec<&str> = plans[1]
            .nodes
            .iter()
            .filter(|n| n.status == "visited")
            .map(|n| n.id.as_str())
            .collect();
        assert_eq!(visited, ["transition", "predict"]);
        assert_eq!(
            plans[1]
                .nodes
                .iter()
                .find(|n| n.id == "correct")
                .map(|n| n.status.as_str()),
            Some("current")
        );
        // In-flow position: the first block sits BEFORE the quiz that
        // follows the first plan_init in its group (golden msg 47 —
        // the splice is after the plan_init part, not at the marker's
        // tail position), and after the preceding quiz (msg 43).
        let first_plan_at = v
            .items
            .iter()
            .position(|i| matches!(i, ViewItem::Plan { .. }))
            .unwrap();
        let following_question = v.items[first_plan_at + 1..]
            .iter()
            .find_map(|i| {
                if let ViewItem::Question(q) = i {
                    Some(q.tool_call_id.clone())
                } else {
                    None
                }
            })
            .expect("a question follows the first plan block");
        assert_eq!(following_question, "call_76af6ec5735347128c9bff1c72867e20");
        // Immediately before the block sits the plan_init message's
        // own prose row (golden msg 45: "…never registered —
        // registering it now"): the splice lands right after the
        // plan_init call part, before the next quiz (msg 47).
        assert!(matches!(
            &v.items[first_plan_at - 1],
            ViewItem::Assistant { markdown, .. } if markdown.contains("Registering it now")
        ));
    }

    #[test]
    fn projects_the_golden_practice_chat() {
        let v = project_view(
            &golden("chat_mv293wv5_10656952.json"),
            &PriceCatalog::empty(),
            false,
            None,
            None,
        );
        assert!(v.practice);
        assert!(!v.items.is_empty());
    }

    // parity: learnharness/src/core/view.ts:180-202 (cut divider before
    // the first kept message) + view.ts:502-519 (moment divider at each
    // marker) — spec 03 §3.4/§6.1.
    #[test]
    fn compaction_cut_and_moment_dividers_carry_content_and_details() {
        use lh_core::compaction::{new_compaction_marker, CompactionDetails};
        let details = CompactionDetails {
            first_kept_message_id: "m2".into(),
            tokens_before: 99_000.0,
            model: Some("faux:test".into()),
            at: "2026-10-05T00:00:00.000Z".into(),
            extra: Default::default(),
        };
        let marker = new_compaction_marker("SUMMARY TEXT", &details);
        let marker = {
            let mut m = marker.clone();
            m.as_object_mut()
                .unwrap()
                .insert("id".into(), serde_json::json!("marker_1"));
            m
        };
        let record: ChatRecord = serde_json::from_value(serde_json::json!({
            "id": "chat_div", "title": "t", "createdAt": "x", "updatedAt": "x",
            "version": 2,
            "messages": [
                {"id": "m1", "role": "user", "content": "old", "timestamp": 1},
                {"id": "m2", "role": "user", "content": "kept", "timestamp": 2},
                marker,
                {"id": "m3", "role": "user", "content": "latest", "timestamp": 3},
            ],
        }))
        .unwrap();
        let v = project_view(&record, &PriceCatalog::empty(), false, None, None);
        let cut_at = v
            .items
            .iter()
            .position(|i| matches!(i, ViewItem::CompactionCut { .. }))
            .expect("cut divider emitted");
        match &v.items[cut_at] {
            ViewItem::CompactionCut {
                id,
                content,
                details,
            } => {
                assert_eq!(
                    id, "cut_marker_1",
                    "TS cut id: cut_<marker.id> (view.ts:192)"
                );
                assert!(content.contains("SUMMARY TEXT"));
                assert_eq!(details.first_kept_message_id, "m2");
                assert_eq!(details.tokens_before, 99_000.0);
                assert_eq!(details.model.as_deref(), Some("faux:test"));
            }
            _ => unreachable!(),
        }
        // Cut divider sits immediately before the first kept message.
        assert!(
            matches!(&v.items[cut_at + 1], ViewItem::User { id, .. } if id == "m2"),
            "cut before kept: {:?}",
            v.items
        );
        // Moment divider at the marker's own position, carrying raw details.
        let moment_at = v
            .items
            .iter()
            .position(|i| matches!(i, ViewItem::CompactionMoment { .. }))
            .expect("moment divider emitted");
        match &v.items[moment_at] {
            ViewItem::CompactionMoment {
                id,
                content,
                details,
            } => {
                assert_eq!(id, "marker_1");
                assert!(content.contains("SUMMARY TEXT"));
                assert_eq!(details["firstKeptMessageId"], "m2");
            }
            _ => unreachable!(),
        }
        assert!(matches!(&v.items[moment_at + 1], ViewItem::User { id, .. } if id == "m3"));

        // Unresolved firstKept (missing id): no cut divider, moment still rides.
        let orphan: ChatRecord = serde_json::from_value(serde_json::json!({
            "id": "chat_div2", "title": "t", "createdAt": "x", "updatedAt": "x",
            "version": 2,
            "messages": [
                {"id": "m1", "role": "user", "content": "old", "timestamp": 1},
                {"id": "marker_orphan", "role": "custom", "customType": "compaction",
                 "content": "HEADER\n\nLEGACY", "display": true,
                 "details": {"firstKeptMessageId": "missing", "tokensBefore": 5, "at": "x"}, "timestamp": 2},
            ],
        }))
        .unwrap();
        let v2 = project_view(&orphan, &PriceCatalog::empty(), false, None, None);
        assert!(
            !v2.items
                .iter()
                .any(|i| matches!(i, ViewItem::CompactionCut { .. })),
            "no kept message → no cut divider"
        );
        assert!(v2
            .items
            .iter()
            .any(|i| matches!(i, ViewItem::CompactionMoment { .. })));
    }

    fn synthetic_plan_record(with_marker: bool, marker_after_user: bool) -> ChatRecord {
        use serde_json::json;
        let tree = json!({
            "nodes": [{"id": "a", "title": "Alpha"}, {"id": "b", "title": "Beta"}],
            "edges": [{"from": "a", "to": "b"}],
            "version": 1,
        });
        let mut msgs = vec![
            json!({"id": "m1", "role": "user", "content": "teach me x", "timestamp": 1}),
            json!({"id": "m2", "role": "assistant", "timestamp": 2, "content": [
                {"type": "text", "text": "Planning."},
                {"type": "toolCall", "id": "call_plan", "name": "plan_init",
                 "arguments": {"mermaid": "graph TD\na[Alpha] --> b[Beta]"}},
            ]}),
            json!({"id": "m3", "role": "toolResult", "toolCallId": "call_plan",
                   "toolName": "plan_init", "isError": false, "timestamp": 3,
                   "content": [{"type": "text", "text": "saved"}],
                   "details": {"ok": true, "tree": tree}}),
            json!({"id": "m4", "role": "assistant", "timestamp": 4, "content": [
                {"type": "toolCall", "id": "call_quiz", "name": "quiz",
                 "arguments": {"question": "Q?", "nodeId": "b",
                               "options": [{"label": "x", "value": "x"}, {"label": "y", "value": "y"}],
                               "correctAnswer": "x", "explanation": "because"}},
            ]}),
        ];
        if marker_after_user {
            msgs.push(json!({"id": "m5u", "role": "user", "content": "hello?", "timestamp": 5}));
        }
        if with_marker {
            // TS marker shape: src/core/native-messages.ts:286-299.
            msgs.push(json!({
                "id": "pb_x", "role": "custom", "customType": "plan-block",
                "content": "", "display": true, "timestamp": 6,
                "details": {"planCallId": "call_plan", "block": {
                    "kind": "full", "at": "2026-10-10T10:01:17.871Z", "current": "b",
                    "nodes": [
                        {"id": "a", "title": "Alpha", "status": "visited"},
                        {"id": "b", "title": "Beta", "status": "current"},
                    ],
                    "edges": [{"from": "a", "to": "b"}],
                }},
            }));
        }
        serde_json::from_value(json!({
            "id": "chat_syn", "title": "t", "createdAt": "x", "updatedAt": "x",
            "version": 2, "messages": msgs,
        }))
        .unwrap()
    }

    // parity: learnharness/src/core/view.ts:521-530 + 130-138 — the
    // marker's frozen `details.block` splices in flow right after the
    // preceding group's last successful plan_init (here: after the
    // "Planning." assistant row, before the quiz the splice precedes),
    // carrying kind/at/current/statuses verbatim.
    #[test]
    fn plan_block_marker_splices_frozen_snapshot_in_flow() {
        let v = project_view(
            &synthetic_plan_record(true, false),
            &PriceCatalog::empty(),
            false,
            None,
            None,
        );
        let plan_at = v
            .items
            .iter()
            .position(|i| matches!(i, ViewItem::Plan { .. }))
            .expect("plan block spliced");
        match &v.items[plan_at] {
            ViewItem::Plan { block } => {
                assert_eq!(block.kind, "full");
                assert_eq!(block.at, "2026-10-10T10:01:17.871Z");
                assert_eq!(block.current.as_deref(), Some("b"));
                assert_eq!(
                    block.nodes,
                    vec![
                        PlanNodeView {
                            id: "a".into(),
                            title: "Alpha".into(),
                            status: "visited".into()
                        },
                        PlanNodeView {
                            id: "b".into(),
                            title: "Beta".into(),
                            status: "current".into()
                        },
                    ]
                );
                assert_eq!(block.edges, vec![("a".to_string(), "b".to_string())]);
            }
            _ => unreachable!(),
        }
        assert!(
            matches!(&v.items[plan_at - 1], ViewItem::Assistant { markdown, .. } if markdown.contains("Planning"))
        );
        assert!(
            matches!(&v.items[plan_at + 1], ViewItem::Question(q) if q.tool_call_id == "call_quiz")
        );
        // Top level still tracks the latest tool-output tree.
        assert_eq!(
            v.plan_nodes,
            vec![
                ("a".to_string(), "Alpha".to_string()),
                ("b".to_string(), "Beta".to_string())
            ]
        );
        assert_eq!(v.plan_edges, vec![("a".to_string(), "b".to_string())]);
    }

    // parity: learnharness/src/core/view.ts:521-530 — TS derives the
    // in-flow block SOLELY from markers: a legacy record with only the
    // toolResult tree shows no Plan row (the tree still feeds the
    // top-level popup fields), and a marker whose preceding group is
    // gone (user row in between) or lacks a successful plan_init is
    // dropped.
    #[test]
    fn no_marker_no_plan_block_and_marker_after_group_boundary_dropped() {
        let legacy = project_view(
            &synthetic_plan_record(false, false),
            &PriceCatalog::empty(),
            false,
            None,
            None,
        );
        assert!(
            !legacy
                .items
                .iter()
                .any(|i| matches!(i, ViewItem::Plan { .. })),
            "toolResult tree alone splices nothing: {:?}",
            legacy.items
        );
        assert_eq!(legacy.plan_nodes.len(), 2);
        assert_eq!(legacy.plan_edges, vec![("a".to_string(), "b".to_string())]);

        let orphaned = project_view(
            &synthetic_plan_record(true, true),
            &PriceCatalog::empty(),
            false,
            None,
            None,
        );
        assert!(
            !orphaned
                .items
                .iter()
                .any(|i| matches!(i, ViewItem::Plan { .. })),
            "marker after a user boundary has no group to splice into: {:?}",
            orphaned.items
        );
    }

    // parity: prices.ts sessionCost + stats-bar.tsx:100-106 priced-count
    // gate — dollars inferred read-time from turns[], never stamped
    // message costs (D11); unpriced/subscription-only reads as None.
    #[test]
    fn total_cost_is_read_time_session_cost_or_none() {
        use lh_pi_protocol::{ModelCost, ModelInfo};
        let glm = ModelInfo {
            provider: "openrouter".into(),
            id: "z-ai/glm-5.3-flash".into(),
            name: None,
            api: None,
            reasoning: false,
            input: vec![],
            context_window: None,
            max_tokens: None,
            thinking_levels: vec![],
            key_present: false,
            cost: Some(ModelCost {
                input: 0.15,
                output: 0.5,
                cache_read: 0.03,
                cache_write: 0.0,
                image_output: None,
                tiers: None,
            }),
            input_limits: None,
        };
        let catalog = PriceCatalog::from_models(&[glm]);

        let with_turns = |turns: serde_json::Value| -> ChatRecord {
            serde_json::from_value(serde_json::json!({
                "id": "chat_cost", "title": "t", "createdAt": "x", "updatedAt": "x",
                "version": 2, "messages": [], "turns": turns,
            }))
            .unwrap()
        };
        let step = serde_json::json!({"inputTokens": 10_000, "outputTokens": 2_000, "cacheReadTokens": 0, "cacheWriteTokens": 0, "cacheWrite1hTokens": 0, "reasoningTokens": 0});
        let priced = with_turns(serde_json::json!([
            {"id": "turn_1", "messageId": "m1", "at": "x", "model": "openrouter:z-ai/glm-5.3-flash", "steps": [step]}
        ]));
        let v = project_view(&priced, &catalog, false, None, None);
        let expected = (0.15 / 1e6) * 10_000.0 + (0.5 / 1e6) * 2_000.0;
        assert!(
            (v.total_cost.unwrap() - expected).abs() < 1e-12,
            "got {:?}",
            v.total_cost
        );

        // Unpriced-only turns: None ("—"), never Some(0).
        let unpriced = with_turns(serde_json::json!([
            {"id": "turn_1", "messageId": "m1", "at": "x", "model": "unknown:missing", "steps": [{"inputTokens": 1, "outputTokens": 1}]}
        ]));
        assert_eq!(
            project_view(&unpriced, &catalog, false, None, None).total_cost,
            None
        );

        // No turns log at all (legacy record): None.
        let legacy = with_turns(serde_json::json!([]));
        assert_eq!(
            project_view(&legacy, &catalog, false, None, None).total_cost,
            None
        );
    }
}
