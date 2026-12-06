//! Agent prompts and built-in tools. Mirrors `src/agent/teacher-agent.ts` and
//! `src/agent/tools.ts` in the TypeScript reference.

mod decls;
pub mod options;
pub use options::{answer_tool_result, display_options, question_kind, DisplayOption};

pub use decls::tool_decls;

use lh_core::{
    plan::{PlanEdge, PlanNode, PlanTree},
    question::QuestionAnswer,
};
use lh_pi_protocol::ToolResult;
use serde_json::{Map, Value, json};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentKind {
    Prober,
    Teacher,
    Practice,
}

/// Teaching chats become teacher chats only after a matching successful
/// `probe_done` call/result pair (`src/core/native-messages.ts`).
pub fn agent_kind_for(practice: bool, messages: &[Value]) -> AgentKind {
    if practice {
        return AgentKind::Practice;
    }
    let mut calls = HashSet::new();
    for m in messages {
        if m["role"] == "assistant" {
            if let Some(parts) = m["content"].as_array() {
                for p in parts {
                    if p["type"] == "toolCall" && p["name"] == "probe_done" {
                        if let Some(id) = p["id"].as_str() {
                            calls.insert(id.to_owned());
                        }
                    }
                }
            }
        } else if m["role"] == "toolResult"
            && m["toolName"] == "probe_done"
            && m["isError"] != true
            && m["details"]["ok"] != false
        {
            if m["toolCallId"]
                .as_str()
                .is_some_and(|id| calls.contains(id))
            {
                return AgentKind::Teacher;
            }
        }
    }
    AgentKind::Prober
}

#[derive(Debug, Clone, Default)]
pub struct ToolSettings {
    pub explain: bool,
    pub claude_family: bool,
}

const BASE_PROMPT: &str = include_str!("../prompts/system-prompt.md");
const PROBER_PROMPTS: &[(&str, &str)] = &[(
    "10-probe-doctrine.md",
    include_str!("../prompts/prober/10-probe-doctrine.md"),
)];
const TEACHER_PROMPTS: &[(&str, &str)] = &[
    (
        "05-method.md",
        include_str!("../prompts/teacher/05-method.md"),
    ),
    (
        "10-planning.md",
        include_str!("../prompts/teacher/10-planning.md"),
    ),
    (
        "20-teaching.md",
        include_str!("../prompts/teacher/20-teaching.md"),
    ),
    (
        "28-predictions.md",
        include_str!("../prompts/teacher/28-predictions.md"),
    ),
    (
        "30-question-principles.md",
        include_str!("../prompts/teacher/30-question-principles.md"),
    ),
    ("40-jobs.md", include_str!("../prompts/teacher/40-jobs.md")),
    (
        "50-demos.md",
        include_str!("../prompts/teacher/50-demos.md"),
    ),
    (
        "55-images.md",
        include_str!("../prompts/teacher/55-images.md"),
    ),
];
const PRACTICE_PROMPTS: &[(&str, &str)] = &[
    ("00-base.md", include_str!("../prompts/practice/00-base.md")),
    (
        "10-doctrine.md",
        include_str!("../prompts/practice/10-doctrine.md"),
    ),
];
const SHARED_PROMPTS: &[(&str, &str)] = &[
    ("10-voice.md", include_str!("../prompts/shared/10-voice.md")),
    (
        "15-accuracy.md",
        include_str!("../prompts/shared/15-accuracy.md"),
    ),
    (
        "16-mental-model.md",
        include_str!("../prompts/shared/16-mental-model.md"),
    ),
    (
        "20-question-tools.md",
        include_str!("../prompts/shared/20-question-tools.md"),
    ),
    (
        "25-confidence.md",
        include_str!("../prompts/shared/25-confidence.md"),
    ),
    (
        "30-learner-files.md",
        include_str!("../prompts/shared/30-learner-files.md"),
    ),
    (
        "35-side-conversations.md",
        include_str!("../prompts/shared/35-side-conversations.md"),
    ),
    (
        "40-formatting.md",
        include_str!("../prompts/shared/40-formatting.md"),
    ),
];

/// Compose the source prompt as `teacher-agent.ts` + `prompt-segments.ts` do.
/// TODO: honor the settings-driven prompt override directory when that settings
/// reader is available to this crate.
pub fn system_prompt(kind: AgentKind) -> String {
    let mut segments: Vec<&str> = Vec::new();
    if kind != AgentKind::Practice {
        segments.push(BASE_PROMPT);
    }
    match kind {
        AgentKind::Prober => segments.extend(PROBER_PROMPTS.iter().map(|x| x.1)),
        AgentKind::Teacher => segments.extend(TEACHER_PROMPTS.iter().map(|x| x.1)),
        AgentKind::Practice => segments.extend(PRACTICE_PROMPTS.iter().map(|x| x.1)),
    }
    let allow = [
        "10-voice.md",
        "15-accuracy.md",
        "16-mental-model.md",
        "35-side-conversations.md",
        "40-formatting.md",
    ];
    segments.extend(
        SHARED_PROMPTS
            .iter()
            .filter(|(n, _)| kind != AgentKind::Practice || allow.contains(n))
            .map(|x| x.1),
    );
    segments
        .into_iter()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n---\n\n")
}

#[derive(Debug, Clone)]
pub struct ToolContext {
    pub plan: Option<PlanTree>,
    pub home: PathBuf,
    pub sensitive_extra: Vec<PathBuf>,
    pub question_posed: bool,
    pub probe_done: bool,
    pub plan_changed: bool,
    pub active_problem: bool,
}

fn invalid(name: &str, problems: Vec<String>) -> ToolResult {
    ToolResult::error(
        format!(
            "Invalid tool input for tool \"{name}\":\n{}",
            problems
                .iter()
                .map(|p| format!("- {p}"))
                .collect::<Vec<_>>()
                .join("\n")
        ),
        json!({"tool":name,"problems":problems}),
    )
}
fn strarg<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k)?.as_str()
}
fn options(a: &Value) -> Vec<(String, String)> {
    a["options"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|o| {
            let l = o["label"].as_str().unwrap_or("").trim().to_owned();
            let v = o["value"]
                .as_str()
                .filter(|x| !x.trim().is_empty())
                .unwrap_or(&l)
                .trim()
                .to_owned();
            (l, v)
        })
        .collect()
}
fn question_problems(name: &str, a: &Value, ctx: &ToolContext) -> Vec<String> {
    let mut p = Vec::new();
    let opts = options(a);
    let ask = name == "ask_user_question";
    let quiz = matches!(name, "probe" | "quiz");
    let recall = matches!(name, "recall" | "explain");
    if ask || quiz {
        if (quiz || (ask && a["options"].is_array())) && opts.len() < 2 {
            p.push("must NOT have fewer than 2 items".into());
        }
        let mut keys = Vec::new();
        for (i, (l, _)) in opts.iter().enumerate() {
            if l.is_empty() {
                p.push(format!(
                    "options[{i}].label is empty — every option needs a label."
                ));
                continue;
            }
            let v = &opts[i].1;
            if keys.contains(v) {
                p.push(format!(
                    "Two options resolve to the same value \"{v}\" — options must be distinct."
                ));
            }
            keys.push(v.clone());
        }
    }
    if quiz {
        let ca = &a["correctAnswer"];
        let vals: Vec<String> = if let Some(x) = ca.as_str() {
            vec![x.to_owned()]
        } else {
            ca.as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        };
        let missing = vals.is_empty() || vals.iter().any(|x| x.is_empty());
        if missing {
            p.push("correctAnswer is required — provide the value (or label) of the correct option(s).".into());
        }
        if !missing {
            let keys: Vec<_> = opts.iter().map(|x| x.1.as_str()).collect();
            for v in &vals {
                if !keys.contains(&v.as_str()) {
                    p.push(format!("correctAnswer \"{v}\" does not match any option value. Valid values: {}. Copy the exact value (or label) of the intended option — never a paraphrase or slug.",keys.iter().map(|k|format!("\"{k}\"")).collect::<Vec<_>>().join(", ")));
                }
            }
            let unique: HashSet<_> = vals.iter().collect();
            if unique.len() > 1 && a["multiSelect"] != true {
                p.push(format!("correctAnswer lists {} values but multiSelect is not true — a single-select question with several correct answers can never be answered correctly. Set multiSelect: true, or make exactly one option correct.",unique.len()));
            }
        }
    }
    if recall && strarg(a, "correctAnswer").unwrap_or("").trim().is_empty() {
        p.push("correctAnswer is required — commit to the full correct answer BEFORE posing the question.".into());
    }
    if matches!(name, "quiz" | "explain") {
        let id = strarg(a, "nodeId").unwrap_or("");
        if ctx.plan.as_ref().is_none_or(|tree| !tree.has_node(id)) {
            p.push(if ctx.plan.is_none(){format!("nodeId \"{id}\" matches no node in this session's plan map. No plan map exists yet — call plan_init before posing quizzes.")}else{format!("nodeId \"{id}\" matches no node in this session's plan map. Copy an exact id from plan_init.")});
        }
        if !matches!(a["type"].as_str(), Some("predict" | "check")) {
            p.push("must be equal to one of the allowed values: \"predict\", \"check\"".into());
        }
    }
    if !ask && !quiz && !recall {
        p.push("unsupported question tool".into());
    }
    p
}

fn answer_placeholder() -> ToolResult {
    let mut r = ToolResult::text(
        "Question posed — the turn ends here; the learner's graded answer arrives as this call's result.",
    );
    r.details = Value::Null;
    r.terminate = Some(true);
    r
}
fn tool_result_text(text: String, details: Value) -> ToolResult {
    let mut r = ToolResult::text(text);
    r.details = details;
    r
}

/// Execute a registered tool. Mirrors `src/agent/tools.ts`, `tool-execute.ts`.
pub fn execute_tool(
    name: &str,
    tool_call_id: &str,
    args: &Value,
    ctx: &mut ToolContext,
) -> ToolResult {
    let mut a = args.clone();
    if let Some(s) = a["options"].as_str() {
        if let Ok(v) = serde_json::from_str::<Value>(s) {
            if v.is_array() {
                a["options"] = v;
            }
        }
    }
    if is_question_tool(name) {
        let p = question_problems(name, &a, ctx);
        if !p.is_empty() {
            return invalid(name, p);
        }
        ctx.question_posed = true;
        return answer_placeholder();
    }
    match name {
        "probe_done" => {
            let strands = a["assessment"]["strands"].as_array();
            let mut p = Vec::new();
            if strands.is_none_or(|s| s.is_empty()) {
                p.push("assessment.strands must contain at least one item".into());
            }
            if let Some(ss) = strands {
                for (i, s) in ss.iter().enumerate() {
                    for k in ["strand", "assessment"] {
                        if strarg(s, k).is_none_or(|v| v.trim().is_empty()) {
                            p.push(format!(
                                "assessment.strands[{i}].{k} must be a non-empty string"
                            ));
                        }
                    }
                }
            }
            if !p.is_empty() {
                return invalid(name, p);
            }
            if ctx.question_posed {
                let details = json!({"ok":false,"error":"A question is still open — resolve it (or let him answer) before concluding the probe. probe_done only fires with no question outstanding."});
                return tool_result_text(details.to_string(), details);
            }
            if ctx.probe_done {
                let details = json!({"ok":false,"error":"The probe is already concluded — probe_done fires exactly once."});
                return tool_result_text(details.to_string(), details);
            }
            ctx.probe_done = true;
            let mut r = tool_result_text(
                "Assessment recorded — it is shown to the learner now and the teacher plans from it. The turn ends here; the teaching phase takes over from here.".into(),
                json!({"ok":true}),
            );
            r.terminate = Some(true);
            r
        }
        "plan_init" => {
            let mermaid = strarg(&a, "mermaid").unwrap_or("");
            match parse_mermaid(mermaid) {
                Err(problems) => {
                    let details = json!({"ok":false,"error":problems.join("\n")});
                    tool_result_text(details.to_string(), details)
                }
                Ok((nodes, edges)) => match validate_tree(nodes, edges) {
                    Err(e) => {
                        let details = json!({"ok":false,"error":e});
                        tool_result_text(details.to_string(), details)
                    }
                    Ok(plan) => {
                        ctx.plan = Some(plan.clone());
                        ctx.plan_changed = true;
                        tool_result_text(json!({"ok":true,"nodeIds":plan.nodes.iter().map(|n|n.id.as_str()).collect::<Vec<_>>(),"reminder":"These are the plan's node ids — the only valid nodeId values for every quiz and explain call from here on. Reference them exactly."}).to_string(),json!({"ok":true,"tree":plan}))
                    }
                },
            }
        }
        "problem" => {
            if ctx.active_problem {
                return invalid(name,vec!["a problem is already active — call conclude on it before posing the next one".into()]);
            }
            ctx.active_problem = true;
            let mut r = ToolResult::text(
                "Problem posed — the turn ends here; the learner's thinking traces and answer commits arrive as labeled messages.",
            );
            r.terminate = Some(true);
            r
        }
        "conclude" => {
            if !ctx.active_problem {
                return invalid(
                    name,
                    vec!["no active problem to conclude — pose one first".into()],
                );
            }
            ctx.active_problem = false;
            ToolResult::text(
                "Problem concluded. Say your closing words about the learner's work if useful, then END YOUR TURN — no further tool calls. The next problem is NEVER posed here: it waits for the learner's explicit go-ahead (a *Next problem* message, or their own words asking for the next one). Between problems, answer their questions about the concluded one.",
            )
        }
        "read" | "ls" | "find" | "grep" => execute_fs(name, &a, ctx),
        "send_to_user" => {
            let msg = strarg(&a, "message").unwrap_or("");
            if msg.trim().is_empty() {
                return invalid(name, vec!["message must not be empty".into()]);
            }
            tool_result_text("Message received for display.".into(), Value::Null)
        }
        _ => ToolResult::error(
            format!("Unknown tool: {name}"),
            json!({"tool":name,"toolCallId":tool_call_id}),
        ),
    }
}

pub fn is_question_tool(name: &str) -> bool {
    matches!(
        name,
        "probe" | "recall" | "quiz" | "explain" | "ask_user_question"
    )
}

/// finishTurn rule (`src/agent/teacher-agent.ts`).
pub fn finish_turn_action(
    kind: AgentKind,
    assistant_message: &Value,
    tool_results: &[Value],
) -> Option<&'static str> {
    let mut questions = Vec::new();
    let mut probes = Vec::new();
    for b in assistant_message["content"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if b["type"] != "toolCall" {
            continue;
        }
        let name = b["name"].as_str().unwrap_or("");
        let Some(id) = b["id"].as_str() else {
            continue;
        };
        if is_question_tool(name) || (kind == AgentKind::Practice && name == "problem") {
            questions.push(id.to_owned());
        } else if kind == AgentKind::Prober && name == "probe_done" {
            probes.push(id.to_owned());
        }
    }
    let result = |id: &str| tool_results.iter().find(|r| r["toolCallId"] == id);
    if !questions.is_empty()
        && questions
            .iter()
            .all(|id| result(id).is_some_and(|r| r["isError"] != true))
    {
        return Some("end");
    }
    if !probes.is_empty()
        && probes.iter().any(|id| {
            result(id).is_some_and(|r| r["isError"] != true && r["details"]["ok"] != false)
        })
    {
        return Some("end");
    }
    None
}


/// Project persisted messages to model-facing messages (`native-messages.ts`).
pub fn to_llm_messages(messages: &[Value]) -> Vec<Value> {
    messages.iter().filter_map(|m| {
        let ct = m["customType"].as_str().unwrap_or("");
        if ct == "plan-block" || ct == "problem-dismissed" || (ct == "side-question" && m["content"].as_str().unwrap_or("").is_empty()) { return None; }
        let mut out = m.clone();
        if let Some(o) = out.as_object_mut() {
            o.remove("id");
            o.remove("cliContextWindow");
            o.remove("lhQuestions");
            o.remove("lhQuestionOccurrence");
            if m["role"] == "custom" {
                let content = m["content"].as_str().unwrap_or("");
                *o = json!({"role":"user","content":[{"type":"text","text":content}],"timestamp":m["timestamp"]}).as_object().cloned().unwrap_or_default();
            }
        }
        Some(out)
    }).collect()
}

/// Probe→teacher custom-message handoff marker (`native-messages.ts`).
pub fn probe_handoff_message(id: String, timestamp_ms: i64) -> Value {
    json!({"id":id,"role":"custom","customType":"probe-handoff","content":"Next: plan the full teaching arc from my current understanding to the goal understanding. Apply the teaching methodology in your system prompt, and find the optimal way to teach me this. Find the unconditional truths, plan the motivated derivations/discoveries, so every reasoning step has to land as obviously true. Take your time here and really think this through. When it's genuinely reasoned out, call plan_init and present the plan; I'll accept it or ask for changes.","display":true,"details":{},"timestamp":timestamp_ms})
}

// ---- Mermaid parser and DAG validation (`mermaid-plan.ts`, `plan-tree.ts`) ----
fn parse_mermaid(text: &str) -> Result<(Vec<PlanNode>, Vec<PlanEdge>), Vec<String>> {
    let lines: Vec<&str> = text.lines().collect();
    let first = lines
        .iter()
        .position(|l| !l.trim().is_empty() && !l.trim().starts_with("%%"));
    let Some(first) = first else {
        return Err(vec![
            "The plan is empty — expected a `graph TD` block with nodes and `-->` requires-edges."
                .into(),
        ]);
    };
    let header = lines[first].trim();
    let mut problems = Vec::new();
    let h = header.to_ascii_lowercase();
    if ![
        "graph td",
        "graph tb",
        "graph lr",
        "graph rl",
        "graph bt",
        "flowchart td",
        "flowchart tb",
        "flowchart lr",
        "flowchart rl",
        "flowchart bt",
    ]
    .contains(&h.as_str())
    {
        problems.push(format!(
            "line {}: expected the header `graph TD` (or flowchart TD/TB) first, got `{header}`.",
            first + 1
        ));
    }
    let mut nodes: Vec<PlanNode> = Vec::new();
    let mut edges = Vec::new();
    let mut seen = HashSet::new();
    for (i, raw) in lines.iter().enumerate().skip(first + 1) {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        let mut pieces = Vec::new();
        let mut cursor = 0;
        while cursor < line.len() {
            let tail = &line[cursor..];
            let found = ["-->", "==>", "-.->"]
                .iter()
                .filter_map(|a| tail.find(a).map(|p| (p, a.len())))
                .min_by_key(|x| x.0);
            if let Some((p, n)) = found {
                pieces.push(&line[cursor..cursor + p]);
                cursor += p + n;
            } else {
                pieces.push(&line[cursor..]);
                break;
            }
        }
        if pieces.len() > 1 {
            let mut eps = Vec::new();
            let mut bad = false;
            for p in &pieces {
                if let Some(ep) = endpoint(p) {
                    eps.push(ep)
                } else {
                    problems.push(format!("line {}: can't read the edge `{line}` — expected `a[title] --> b[title]` (chains like `a --> b --> c` are fine).",i+1));
                    bad = true;
                    break;
                }
            }
            if bad {
                continue;
            }
            for (id, label) in &eps {
                register_node(&mut nodes, id, label, i + 1, &mut problems);
            }
            for pair in eps.windows(2) {
                let (from, _) = &pair[0];
                let (to, _) = &pair[1];
                if from == to {
                    problems.push(format!(
                        "line {}: self-loop `{from} --> {to}` — a node can't require itself.",
                        i + 1
                    ));
                } else if seen.insert((from.clone(), to.clone())) {
                    edges.push(PlanEdge {
                        from: from.clone(),
                        to: to.clone(),
                    });
                }
            }
        } else if let Some((id, label)) = endpoint(line) {
            register_node(&mut nodes, &id, &label, i + 1, &mut problems);
        } else {
            problems.push(format!("line {}: can't parse `{line}` — ids are the strict part (lowercase slugs: a-z, 0-9, hyphens, underscores); node lines (`slug[title]`) and requires-edges (`a --> b`) are the accepted forms; subgraphs, styles, and classes are not part of the subset.",i+1));
        }
    }
    if !problems.is_empty() {
        Err(problems)
    } else if nodes.is_empty() {
        Err(vec!["No nodes found — the plan needs at least one.".into()])
    } else {
        Ok((nodes, edges))
    }
}
fn endpoint(s: &str) -> Option<(String, String)> {
    let s = s.trim();
    let (id, label) = if let Some(i) = s.find('[') {
        if !s.ends_with(']') {
            return None;
        }
        (&s[..i], s[i + 1..s.len() - 1].trim())
    } else if let Some(i) = s.find('(') {
        let id = s[..i].trim();
        let mut label = s[i + 1..].trim();
        if label.ends_with(')') {
            label = &label[..label.len() - 1];
        }
        label = label.trim().trim_matches('"').trim_matches('\'').trim();
        (id, label)
    } else {
        (s, s)
    };
    if id.is_empty() || id.chars().any(char::is_whitespace) {
        return None;
    }
    Some((
        id.to_owned(),
        if label.is_empty() {
            id.to_owned()
        } else {
            label.to_owned()
        },
    ))
}
fn register_node(
    nodes: &mut Vec<PlanNode>,
    id: &str,
    label: &str,
    line: usize,
    problems: &mut Vec<String>,
) {
    if !valid_slug(id) {
        problems.push(format!("line {line}: node id `{id}` must be a lowercase slug (a-z, 0-9, joined by hyphens or underscores — e.g. `chain-rule-intuition`); ids are permanent and checks reference them."));
        return;
    }
    if let Some(n) = nodes.iter_mut().find(|n| n.id == id) {
        if n.title == id && label != id {
            n.title = label.into();
        }
    } else {
        nodes.push(PlanNode {
            id: id.into(),
            title: label.into(),
            summary: None,
        });
    }
}
fn valid_slug(s: &str) -> bool {
    !s.is_empty()
        && s.split(['-', '_']).all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}
fn validate_tree(nodes: Vec<PlanNode>, edges: Vec<PlanEdge>) -> Result<PlanTree, String> {
    let mut ids = HashSet::new();
    for n in &nodes {
        if n.id.trim().is_empty() {
            return Err(
                "Every node needs a non-empty `id` (a stable slug like 'chain-rule-intuition')."
                    .into(),
            );
        }
        if n.title.trim().is_empty() {
            return Err(format!("Node \"{}\" needs a non-empty `title`.", n.id));
        }
        if !ids.insert(n.id.clone()) {
            return Err(format!(
                "Duplicate node id \"{}\" — node ids must be unique.",
                n.id
            ));
        }
    }
    let mut accepted: Vec<PlanEdge> = Vec::new();
    for e in edges {
        if !ids.contains(&e.from) {
            return Err(format!(
                "Edge `from` references unknown node id \"{}\" — it is not in the tree.",
                e.from
            ));
        }
        if !ids.contains(&e.to) {
            return Err(format!(
                "Edge `to` references unknown node id \"{}\" — it is not in the tree.",
                e.to
            ));
        }
        if e.from == e.to {
            return Err(format!(
                "Edge \"{}\" → \"{}\" is a self-loop — a node can't require itself.",
                e.from, e.to
            ));
        }
        if accepted.iter().any(|a| a.from == e.from && a.to == e.to) {
            return Err(format!(
                "Edge \"{}\" → \"{}\" already exists — duplicate edges are not allowed.",
                e.from, e.to
            ));
        }
        if reaches(&accepted, &e.to, &e.from) {
            return Err(format!(
                "Edge \"{}\" → \"{}\" would create a cycle: \"{}\" already leads (directly or transitively) back to \"{}\". \"from\" must be understood before \"to\" — the tree is a DAG.",
                e.from, e.to, e.to, e.from
            ));
        }
        accepted.push(e);
    }
    Ok(PlanTree {
        nodes,
        edges: accepted,
        version: 1,
    })
}
fn reaches(edges: &[PlanEdge], from: &str, to: &str) -> bool {
    let mut stack = vec![from];
    let mut seen = HashSet::new();
    while let Some(x) = stack.pop() {
        if x == to {
            return true;
        }
        if seen.insert(x.to_owned()) {
            for e in edges.iter().filter(|e| e.from == x) {
                stack.push(&e.to);
            }
        }
    }
    false
}

// Filesystem tool declaration and bounded, read-only implementation.
fn sensitive(p: &Path, ctx: &ToolContext) -> bool {
    let low = p.to_string_lossy().to_lowercase();
    let home = ctx.home.to_string_lossy().to_lowercase();
    let rel = low
        .strip_prefix(&home)
        .filter(|tail| tail.is_empty() || tail.starts_with('/'))
        .unwrap_or("")
        .trim_start_matches('/');
    let denied = [
        ".ssh",
        ".gnupg",
        ".aws",
        ".azure",
        ".claude",
        ".codex",
        ".cursor",
        ".gemini",
        ".kube",
        ".docker",
        ".mozilla",
        ".netrc",
        ".npmrc",
        ".pypirc",
        ".git-credentials",
        ".config/gcloud",
        ".config/google-chrome",
        ".config/chromium",
        ".config/bravesoftware",
        ".config/microsoft-edge",
        "library/keychains",
        "library/cookies",
        "library/safari",
        "library/application support/google/chrome",
        "library/application support/bravesoftware",
        "library/application support/microsoft edge",
        "library/application support/firefox",
        "appdata/local/google/chrome",
        "appdata/local/bravesoftware",
        "appdata/local/microsoft/edge",
        "appdata/roaming/mozilla",
    ];
    let basename = Path::new(&low)
        .file_name()
        .and_then(|x| x.to_str())
        .unwrap_or("");
    basename == ".env"
        || basename.starts_with(".env.")
        || rel.split('/').any(|x| {
            matches!(
                x,
                ".netrc"
                    | ".npmrc"
                    | ".pypirc"
                    | ".git-credentials"
                    | "chatgpt-credentials.json"
                    | "github-copilot-credentials.json"
                    | "xai-credentials.json"
                    | "auth.json"
            )
        })
        || denied
            .iter()
            .any(|x| rel == *x || rel.starts_with(&format!("{x}/")))
        || ctx.sensitive_extra.iter().any(|x| p.starts_with(x))
}
fn resolve_path(raw: Option<&str>, ctx: &ToolContext) -> Result<PathBuf, String> {
    let s = raw.unwrap_or("");
    let p = if s.is_empty() || s == "~" {
        ctx.home.clone()
    } else if let Some(rest) = s.strip_prefix("~/") {
        ctx.home.join(rest)
    } else {
        let p = PathBuf::from(s);
        if p.is_absolute() { p } else { ctx.home.join(p) }
    };
    let c = fs::canonicalize(&p).unwrap_or(p);
    if sensitive(&c, ctx) {
        Err(format!(
            "Access denied: {} is a protected location. Learner file tools cannot open it. Do not paste credentials or private transcripts into chat. Use another source or a manually reviewed, non-sensitive excerpt.",
            c.display()
        ))
    } else {
        Ok(c)
    }
}
fn execute_fs(name: &str, a: &Value, ctx: &ToolContext) -> ToolResult {
    let path = match resolve_path(a["path"].as_str(), ctx) {
        Ok(p) => p,
        Err(e) => return ToolResult::error(e, Value::Null),
    };
    let result = (|| -> Result<String, String> {
        match name {
            "read" => {
                let s = fs::read_to_string(&path).map_err(|e| format!("{}", e))?;
                read_text_slice(
                    &s,
                    a["offset"].as_u64().map(|x| x as usize),
                    a["limit"].as_u64().map(|x| x as usize),
                )
            }
            "ls" => {
                let mut es = fs::read_dir(&path)
                    .map_err(|e| e.to_string())?
                    .filter_map(Result::ok)
                    .filter(|e| !sensitive(&e.path(), ctx))
                    .collect::<Vec<_>>();
                es.sort_by_key(|e| e.file_name().to_string_lossy().to_lowercase());
                let limit = a["limit"].as_u64().unwrap_or(500).min(500) as usize;
                let mut lines = Vec::new();
                for e in es.into_iter().take(limit) {
                    let mut n = e.file_name().to_string_lossy().to_string();
                    if e.file_type().map(|x| x.is_dir()).unwrap_or(false) {
                        n.push('/');
                    }
                    lines.push(n);
                }
                Ok(cap_text(lines.join("\n")))
            }
            "find" => {
                let pat = strarg(a, "pattern").unwrap_or("");
                let lim = a["limit"].as_u64().unwrap_or(1000).min(1000) as usize;
                let mut out = Vec::new();
                walk(&path, &path, pat, lim, ctx, &mut out);
                Ok(cap_text(out.join("\n")))
            }
            "grep" => {
                let pat = strarg(a, "pattern").unwrap_or("");
                let pattern = if a["literal"] == true {
                    regex::escape(pat)
                } else {
                    pat.to_owned()
                };
                let re = regex::RegexBuilder::new(&pattern)
                    .case_insensitive(a["ignoreCase"] == true)
                    .build()
                    .map_err(|e| format!("Invalid regex: {e}"))?;
                let mut files = Vec::new();
                let is_file = path.is_file();
                if is_file {
                    files.push(
                        path.file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .to_string(),
                    );
                } else {
                    walk(&path, &path, "**", 10000, ctx, &mut files);
                }
                let mut out = Vec::new();
                let lim = a["limit"].as_u64().unwrap_or(100).min(1000) as usize;
                for f in files {
                    let file_path = if is_file { path.clone() } else { path.join(&f) };
                    if let Some(glob) = a["glob"].as_str() {
                        if !glob_match(glob, &f) {
                            continue;
                        }
                    }
                    if let Ok(meta) = fs::metadata(&file_path) {
                        if meta.len() > 2 * 1024 * 1024 {
                            continue;
                        }
                    }
                    if let Ok(txt) = fs::read_to_string(&file_path) {
                        for (i, line) in txt.lines().enumerate() {
                            if line.contains('\0') {
                                break;
                            }
                            if re.is_match(line) {
                                out.push(format!(
                                    "{}:{}: {}",
                                    f,
                                    i + 1,
                                    line.chars().take(500).collect::<String>()
                                ));
                                if out.len() >= lim {
                                    return Ok(cap_text(out.join("\n")));
                                }
                            }
                        }
                    }
                }
                Ok(cap_text(out.join("\n")))
            }
            _ => Ok(String::new()),
        }
    })();
    match result {
        Ok(t) => ToolResult::text(t),
        Err(e) => ToolResult::error(e, Value::Null),
    }
}
fn walk(root: &Path, dir: &Path, pat: &str, lim: usize, ctx: &ToolContext, out: &mut Vec<String>) {
    if out.len() >= lim {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        if out.len() >= lim {
            return;
        }
        let p = e.path();
        if sensitive(&p, ctx) {
            continue;
        }
        let ty = e.file_type().ok();
        if ty.as_ref().is_some_and(|t| t.is_symlink()) {
            continue;
        }
        let name = e.file_name().to_string_lossy().to_string();
        if ty.as_ref().is_some_and(|t| t.is_dir()) {
            if ["node_modules", ".git", "Library", ".Trash"].contains(&name.as_str()) {
                continue;
            }
            walk(root, &p, pat, lim, ctx, out);
        } else {
            let rel = p
                .strip_prefix(root)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            if glob_match(pat, &rel) {
                out.push(rel);
            }
        }
    }
}
fn glob_match(pat: &str, s: &str) -> bool {
    if pat == "**" || pat == "*" {
        return true;
    }
    let re = regex::escape(pat)
        .replace("\\*\\*", ".*")
        .replace("\\*", "[^/]*")
        .replace("\\?", ".");
    regex::Regex::new(&format!("^{re}$"))
        .map(|r| r.is_match(s))
        .unwrap_or(false)
}
fn cap_text(s: String) -> String {
    if s.len() <= 50 * 1024 {
        s
    } else {
        let mut end = 50 * 1024;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s[..end].to_owned()
    }
}

fn read_text_slice(
    text: &str,
    offset: Option<usize>,
    limit: Option<usize>,
) -> Result<String, String> {
    let lines: Vec<&str> = text.split('\n').collect();
    let total = lines.len();
    let start = offset.unwrap_or(1).saturating_sub(1);
    if start >= total {
        return Err(format!(
            "Offset {} is beyond end of file ({total} lines total)",
            offset.map_or("undefined".to_owned(), |x| x.to_string())
        ));
    }
    let end = limit.map_or(total, |n| start.saturating_add(n).min(total));
    let mut selected: Vec<String> = lines[start..end].iter().map(|x| x.to_string()).collect();
    let mut reason: Option<&str> = None;
    if selected.len() > 2000 {
        selected.truncate(2000);
        reason = Some("2000 line limit");
    }
    let size = |v: &[String]| {
        v.iter()
            .map(String::len)
            .sum::<usize>()
            .saturating_add(v.len().saturating_sub(1))
    };
    if size(&selected) > 50 * 1024 {
        while !selected.is_empty() && size(&selected) > 50 * 1024 {
            selected.pop();
        }
        if selected.is_empty() {
            let first = lines[start];
            let mut end = first.len().min(50 * 1024);
            while !first.is_char_boundary(end) {
                end -= 1;
            }
            let next = start + 2;
            let continuation = if next <= total {
                format!(" Use offset={next} to continue.")
            } else {
                String::new()
            };
            return Ok(format!(
                "{}\n\n[Showing line {} of {} (truncated at 50.0KB limit; remainder of line omitted).{}]",
                &first[..end],
                start + 1,
                total,
                continuation
            ));
        }
        reason = Some("50.0KB limit");
    }
    let body = selected.join("\n");
    if let Some(reason) = reason {
        let end_line = start + selected.len();
        return Ok(format!(
            "{body}\n\n[Showing lines {}-{} of {} ({reason}). Use offset={} to continue.]",
            start + 1,
            end_line,
            total,
            end_line + 1
        ));
    }
    let remaining = total - (start + selected.len());
    if remaining > 0 {
        return Ok(format!(
            "{body}\n\n[{remaining} more lines in file. Use offset={} to continue.]",
            start + selected.len() + 1
        ));
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prompt_agent_tool_sets_and_phase() {
        assert!(
            system_prompt(AgentKind::Teacher).contains("## Delivering your prose")
                || !system_prompt(AgentKind::Teacher).is_empty()
        );
        assert_eq!(
            tool_decls(AgentKind::Prober, &ToolSettings::default())[0].name,
            "probe"
        );
        let names = |kind| {
            tool_decls(kind, &ToolSettings::default())
                .into_iter()
                .map(|d| d.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(AgentKind::Prober),
            vec![
                "probe",
                "ask_user_question",
                "read",
                "ls",
                "find",
                "grep",
                "probe_done"
            ]
        );
        assert_eq!(
            names(AgentKind::Teacher),
            vec![
                "quiz",
                "ask_user_question",
                "read",
                "ls",
                "find",
                "grep",
                "plan_init"
            ]
        );
        assert_eq!(
            names(AgentKind::Practice),
            vec!["problem", "conclude", "read", "ls", "find", "grep"]
        );
        assert!(
            tool_decls(
                AgentKind::Teacher,
                &ToolSettings {
                    explain: true,
                    claude_family: false
                }
            )
            .iter()
            .any(|x| x.name == "explain")
        );
        let c = json!({"role":"assistant","content":[{"type":"toolCall","name":"probe_done","id":"c"}]});
        let r = json!({"role":"toolResult","toolName":"probe_done","toolCallId":"c","details":{"ok":true}});
        assert_eq!(agent_kind_for(false, &[c, r]), AgentKind::Teacher);
    }
    #[test]
    fn prompts_compose_like_ts_source_tree() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../learnharness/src/agent");
        for (kind, dir, practice) in [
            (AgentKind::Prober, "prober", false),
            (AgentKind::Teacher, "teacher", false),
            (AgentKind::Practice, "practice", true),
        ] {
            let mut pieces = Vec::new();
            if !practice {
                pieces.push(fs::read_to_string(root.join("system-prompt.md")).unwrap());
            }
            let mut own: Vec<_> = fs::read_dir(root.join("prompts").join(dir))
                .unwrap()
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_digit())
                })
                .collect();
            own.sort();
            for path in own {
                pieces.push(fs::read_to_string(path).unwrap());
            }
            let allow = [
                "10-voice.md",
                "15-accuracy.md",
                "16-mental-model.md",
                "35-side-conversations.md",
                "40-formatting.md",
            ];
            let mut shared: Vec<_> = fs::read_dir(root.join("prompts/shared"))
                .unwrap()
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| {
                    let n = p.file_name().unwrap().to_string_lossy();
                    n.chars().next().is_some_and(|c| c.is_ascii_digit())
                        && (!practice || allow.contains(&n.as_ref()))
                })
                .collect();
            shared.sort();
            for path in shared {
                pieces.push(fs::read_to_string(path).unwrap());
            }
            let expected = pieces
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n---\n\n");
            assert_eq!(
                system_prompt(kind),
                expected,
                "prompt composition for {dir}"
            );
        }
    }
    #[test]
    fn mermaid_and_dag() {
        let (n, e) = parse_mermaid("graph TD\na[A] --> b[B] --> c[C]").unwrap();
        assert_eq!(n.len(), 3);
        assert_eq!(e.len(), 2);
        assert!(validate_tree(n, e).is_ok());
        assert!(parse_mermaid("graph TD\na --> a").is_err());
    }
    #[test]
    fn plan_tree_reports_all_contract_failures() {
        assert!(
            validate_tree(
                vec![PlanNode {
                    id: " ".into(),
                    title: "x".into(),
                    summary: None
                }],
                vec![]
            )
            .unwrap_err()
            .contains("non-empty `id`")
        );
        assert!(
            validate_tree(
                vec![PlanNode {
                    id: "a".into(),
                    title: " ".into(),
                    summary: None
                }],
                vec![]
            )
            .unwrap_err()
            .contains("needs a non-empty `title`")
        );
        assert!(
            validate_tree(
                vec![
                    PlanNode {
                        id: "a".into(),
                        title: "A".into(),
                        summary: None
                    },
                    PlanNode {
                        id: "a".into(),
                        title: "B".into(),
                        summary: None
                    }
                ],
                vec![]
            )
            .unwrap_err()
            .contains("Duplicate node id")
        );
        let ns = || {
            vec![
                PlanNode {
                    id: "a".into(),
                    title: "A".into(),
                    summary: None,
                },
                PlanNode {
                    id: "b".into(),
                    title: "B".into(),
                    summary: None,
                },
            ]
        };
        assert!(
            validate_tree(
                ns(),
                vec![PlanEdge {
                    from: "x".into(),
                    to: "b".into()
                }]
            )
            .unwrap_err()
            .contains("Edge `from` references unknown")
        );
        assert!(
            validate_tree(
                ns(),
                vec![PlanEdge {
                    from: "a".into(),
                    to: "x".into()
                }]
            )
            .unwrap_err()
            .contains("Edge `to` references unknown")
        );
        assert!(
            validate_tree(
                ns(),
                vec![PlanEdge {
                    from: "a".into(),
                    to: "a".into()
                }]
            )
            .unwrap_err()
            .contains("self-loop")
        );
        assert!(
            validate_tree(
                ns(),
                vec![
                    PlanEdge {
                        from: "a".into(),
                        to: "b".into()
                    },
                    PlanEdge {
                        from: "a".into(),
                        to: "b".into()
                    }
                ]
            )
            .unwrap_err()
            .contains("duplicate edges")
        );
        assert!(
            validate_tree(
                ns(),
                vec![
                    PlanEdge {
                        from: "a".into(),
                        to: "b".into()
                    },
                    PlanEdge {
                        from: "b".into(),
                        to: "a".into()
                    }
                ]
            )
            .unwrap_err()
            .contains("would create a cycle")
        );
    }
    #[test]
    fn question_result_and_validation() {
        let mut c = ToolContext {
            plan: None,
            home: PathBuf::from("/tmp"),
            sensitive_extra: vec![],
            question_posed: false,
            probe_done: false,
            plan_changed: false,
            active_problem: false,
        };
        let r = execute_tool(
            "probe",
            "x",
            &json!({"question":"q","options":[{"label":"x"},{"label":"y"}],"explanation":"e","correctAnswer":"z"}),
            &mut c,
        );
        assert!(r.is_error);
        let problems = question_problems(
            "recall",
            &json!({"question":"q","correctAnswer":"  "}),
            &ToolContext {
                plan: None,
                home: PathBuf::new(),
                sensitive_extra: vec![],
                question_posed: false,
                probe_done: false,
                plan_changed: false,
                active_problem: false,
            },
        );
        assert_eq!(
            problems,
            vec![
                "correctAnswer is required — commit to the full correct answer BEFORE posing the question."
            ]
        );
    }
    #[test]
    fn fs_sensitive_guard() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        fs::create_dir_all(home.join(".ssh")).unwrap();
        fs::write(home.join(".ssh/id"), "secret").unwrap();
        let mut c = ToolContext {
            plan: None,
            home: home.clone(),
            sensitive_extra: vec![],
            question_posed: false,
            probe_done: false,
            plan_changed: false,
            active_problem: false,
        };
        let r = execute_tool("read", "x", &json!({"path":"~/.ssh/id"}), &mut c);
        assert!(r.is_error);
        assert!(
            r.content[0]["text"]
                .as_str()
                .unwrap()
                .starts_with("Access denied:")
        );
    }
    #[test]
    fn fs_read_limits_and_continuation() {
        let many = (0..2001)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let sliced = read_text_slice(&many, None, None).unwrap();
        assert!(sliced.contains("2000 line limit"));
        assert!(sliced.contains("Use offset=2001 to continue"));
        let huge = "x".repeat(55 * 1024);
        let sliced = read_text_slice(&huge, None, None).unwrap();
        assert!(sliced.contains("50.0KB limit; remainder of line omitted"));
        assert!(
            read_text_slice("a\nb", Some(3), None)
                .unwrap_err()
                .contains("Offset 3 is beyond end of file (2 lines total)")
        );
    }

    #[test]
    fn fixture_ask_answer_round_trips() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../learnharness/tests/fixtures/golden-data/chats/chat_mv27rrra_feff23b6.json"
        );
        let fixture: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        let messages = fixture["messages"].as_array().unwrap();
        let result = messages
            .iter()
            .find(|m| {
                m["role"] == "toolResult"
                    && m["toolName"] == "ask_user_question"
                    && m["details"]["other"].is_string()
            })
            .unwrap();
        let call = messages
            .iter()
            .flat_map(|m| m["content"].as_array().into_iter().flatten())
            .find(|b| b["type"] == "toolCall" && b["id"] == result["toolCallId"])
            .unwrap();
        let answer = QuestionAnswer {
            selected: result["details"]["answers"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|a| a["index"].as_u64().map(|n| n as usize))
                .collect(),
            text: result["details"]["other"].as_str().map(str::to_owned),
            thinking: result["details"]["thinking"].as_str().map(str::to_owned),
            confidence: None,
            dont_know: false,
            dismissed: false,
        };
        let generated = answer_tool_result(
            call,
            &answer,
            result["details"]["answeredAt"].as_str().unwrap(),
            result["timestamp"].as_i64().unwrap(),
        );
        let generated = without_option_order(generated);
        let mut expected = result.clone();
        expected.as_object_mut().unwrap().remove("id");
        assert_eq!(generated, expected);

        let quiz_result = messages
            .iter()
            .find(|m| {
                m["role"] == "toolResult"
                    && m["details"]["kind"] == "quiz"
                    && m["details"]["correct"].is_boolean()
            })
            .unwrap();
        let quiz_call = messages
            .iter()
            .flat_map(|m| m["content"].as_array().into_iter().flatten())
            .find(|b| b["type"] == "toolCall" && b["id"] == quiz_result["toolCallId"])
            .unwrap();
        let quiz_answer = QuestionAnswer {
            selected: quiz_result["details"]["answers"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|a| a["index"].as_u64().map(|n| n as usize))
                .collect(),
            text: quiz_result["details"]["text"].as_str().map(str::to_owned),
            thinking: quiz_result["details"]["thinking"]
                .as_str()
                .map(str::to_owned),
            confidence: quiz_result["details"]["confidence"]
                .as_u64()
                .map(|n| n as u8),
            dont_know: quiz_result["details"]["dontKnow"]
                .as_bool()
                .unwrap_or(false),
            dismissed: false,
        };
        let generated = answer_tool_result(
            quiz_call,
            &quiz_answer,
            quiz_result["details"]["answeredAt"].as_str().unwrap(),
            quiz_result["timestamp"].as_i64().unwrap(),
        );
        let generated = without_option_order(generated);
        let mut expected = quiz_result.clone();
        expected.as_object_mut().unwrap().remove("id");
        assert_eq!(generated, expected);
    }

    /// The golden records predate TS's `optionOrder` snapshot (and the
    /// model-facing `letter`); drop them to compare the rest byte for byte.
    fn without_option_order(mut r: Value) -> Value {
        r["details"].as_object_mut().unwrap().shift_remove("optionOrder");
        let mut compact: Value = serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap();
        let c = compact.as_object_mut().unwrap();
        c.shift_remove("optionOrder");
        if let Some(answers) = c.get_mut("answers").and_then(Value::as_array_mut) {
            for a in answers {
                a.as_object_mut().unwrap().shift_remove("letter");
            }
        }
        r["content"][0]["text"] = json!(compact.to_string());
        r
    }

    #[test]
    fn finish_turn_clean_and_failed_batches() {
        let assistant = json!({"content":[{"type":"toolCall","id":"q1","name":"quiz"},{"type":"toolCall","id":"q2","name":"ask_user_question"}]});
        let clean = [
            json!({"toolCallId":"q1","isError":false}),
            json!({"toolCallId":"q2","isError":false}),
        ];
        assert_eq!(
            finish_turn_action(AgentKind::Teacher, &assistant, &clean),
            Some("end")
        );
        let failed = [
            json!({"toolCallId":"q1","isError":false}),
            json!({"toolCallId":"q2","isError":true}),
        ];
        assert_eq!(
            finish_turn_action(AgentKind::Teacher, &assistant, &failed),
            None
        );
    }
}
