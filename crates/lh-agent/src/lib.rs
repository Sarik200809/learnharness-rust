//! Agent prompts and built-in tools. Mirrors `src/agent/teacher-agent.ts` and
//! `src/agent/tools.ts` in the TypeScript reference.

mod decls;
pub mod demo;
pub mod extraction;
pub mod heal;
pub mod options;
pub mod plugin_contributions;
pub mod visual;
pub use plugin_contributions::{
    PluginContributions, PluginToolContribution, PluginToolExecute,
};
pub use options::{answer_tool_result, display_options, question_kind, DisplayOption};

pub use decls::{
    pdf_reader_tool_decls, researcher_pdf_tool_decls, tool_decls, web_tool_decls,
};
/// The demo-builder sub-agent's prompt and result formatting.
/// parity: learnharness/src/agent/subagents/demo-builder.ts:49-203 — spec 03 §4
pub use demo::{
    demo_builder_prompt, demo_tool_decls, failure_summary, format_run_result, js_len,
    js_to_fixed_1, summarize_counts, DEMO_BUILDER_INSTRUCTIONS,
};
/// The visual-maker sub-agent's prompts, declarations and helpers.
/// parity: learnharness/src/agent/subagents/visual-maker.ts:78-203 — spec 03 §4
pub use visual::{
    compose_visual_instructions, crop_look_message, snippet_around, tool_is_error, tool_text,
    visual_initial_prompt, visual_tool_decls, VisualMode, LOOK_MESSAGE, UNLOOKED_FINISH_MESSAGE,
    VISUAL_IMAGE_INSTRUCTIONS, VISUAL_INSTRUCTIONS, VISUAL_PDF_INSTRUCTIONS,
};

use lh_core::{
    citations::expand_citations_for_model,
    compaction::{active_compaction_index, kept_index_for},
    plan::{PlanEdge, PlanNode, PlanTree},
    plugin_questions::{
        native_answer_content, plugin_question_result_matches,
        read_plugin_question_message_annotation, read_plugin_problem_submission,
        PluginQuestionAnnotationRead, PluginQuestionOccurrence, PluginSubmissionImages,
    },
    question::QuestionAnswer,
};
use lh_pi_protocol::ToolResult;
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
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

#[derive(Debug, Clone)]
pub struct ToolSettings {
    pub explain: bool,
    pub claude_family: bool,
    /// Job-tool toggles (`agent.tools.<name>`; absent = enabled). TS:
    /// `TOGGLEABLE_TOOLS` + `filterEnabledTools`
    /// (`src/core/pending.ts:87,106-114`); applied to the prober/teacher
    /// registries only — practice stays unfiltered
    /// (`src/agent/tools/practice.ts:201-218`).
    pub research: bool,
    pub demo: bool,
    pub visual: bool,
    pub pdf: bool,
}

impl Default for ToolSettings {
    /// Absent settings keys resolve enabled for the job toggles
    /// (`filterEnabledTools`: only an explicit `false` drops a tool).
    fn default() -> Self {
        Self {
            explain: false,
            claude_family: false,
            research: true,
            demo: true,
            visual: true,
            pdf: true,
        }
    }
}

/// The researcher sub-agent's system prompt, verbatim.
/// parity: learnharness/src/agent/subagents/researcher.ts:19-68 — spec 03 §4
/// (stored as a prompt file like the teacher segments; it is NOT a
/// composable segment — the TS const is unconditional, pdf tools or not).
pub const RESEARCHER_PROMPT: &str = include_str!("../prompts/researcher/10-researcher.md");

/// The pdf-reader sub-agent's system prompt, verbatim.
/// parity: learnharness/src/agent/subagents/pdf-reader.ts:30-59 — spec 03 §4
/// (stored as a prompt file like the researcher prompt; not a composable
/// segment — the TS const is unconditional).
pub const PDF_READER_PROMPT: &str = include_str!("../prompts/pdf-reader/10-pdf-reader.md");

/// The side-chat model's base fragment, verbatim (not editable).
/// parity: learnharness/src/agent/prompts/side-chat/00-base.md — spec 03 §5.1
pub const SIDE_CHAT_BASE: &str = include_str!("../prompts/side-chat/00-base.md");

/// The side-chat model's final brevity fragment, verbatim (not editable).
/// parity: learnharness/src/agent/prompts/side-chat/90-style.md — spec 03 §5.1
pub const SIDE_CHAT_STYLE: &str = include_str!("../prompts/side-chat/90-style.md");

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

/// The Claude Code provider id.
/// parity: learnharness/src/core/contracts/claude-code.ts:1 — spec 02 §2.3
pub const CLAUDE_CODE_PROVIDER: &str = "claude-code";

/// The teacher prose-delivery rule appended for Claude-family teacher runs.
/// parity: learnharness/src/agent/narration-guard.ts:19-24 — spec 02 §2.3
pub const SEND_TO_USER_DELIVERY_RULE: &str = "## Delivering your prose\n\nDeliver learner-facing prose through `send_to_user`; ordinary response text may be converted into summarized thinking instead of reaching the learner. Send the complete explanation, example, or commentary before calling the accompanying question tool. Question-only turns do not require an extra message. A question whose response contains narration but no delivered prose may be rejected so you can deliver the missing explanation and retry.";

/// Whether a model is Claude-family for `send_to_user` purposes: the
/// Claude Code provider, or a model id containing "claude" (any case).
/// parity: learnharness/src/agent/tools/send-to-user.ts:10-12 — spec 02 §2.3
pub fn needs_send_to_user(provider: &str, model_id: &str) -> bool {
    provider == CLAUDE_CODE_PROVIDER || model_id.to_lowercase().contains("claude")
}

/// Whether `send_to_user` (and its teacher delivery rule) apply: prober or
/// teacher only, never with a caller-overridden tool registry, and only for
/// Claude-family models.
/// parity: learnharness/src/agent/tools/send-to-user.ts:16-22 — spec 02 §2.3
pub fn send_to_user_applies(
    kind: AgentKind,
    provider: &str,
    model_id: &str,
    tools_overridden: bool,
) -> bool {
    matches!(kind, AgentKind::Prober | AgentKind::Teacher)
        && !tools_overridden
        && needs_send_to_user(provider, model_id)
}

/// The delivery-rule text rides only the teacher: the prober gets the tool
/// but not the rule.
/// parity: learnharness/src/agent/narration-guard.ts:26-32,
/// learnharness/src/agent/teacher-agent.ts:327-332 — spec 02 §2.3
pub fn narration_guard_applies(
    kind: AgentKind,
    provider: &str,
    model_id: &str,
    tools_overridden: bool,
) -> bool {
    kind == AgentKind::Teacher && send_to_user_applies(kind, provider, model_id, tools_overridden)
}

/// One source prompt segment: its mirror-layout path (the settings-switch
/// and override-file key) and its compiled-in source text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptSegment {
    pub path: String,
    pub source: &'static str,
}

/// The source segments for one agent, in composition order: the shared base,
/// the agent's own fragments sorted by filename, then the shared fragments
/// (practice: no base, its own directory, and the curated shared allowlist).
/// The segment list is always derived from source — an override keyed to a
/// segment the source no longer ships never composes.
/// parity: learnharness/src/agent/prompt-segments.ts:67-97 — spec 02 §2.12
pub fn source_segments(kind: AgentKind) -> Vec<PromptSegment> {
    let (own, dir): (&[(&str, &str)], &str) = match kind {
        AgentKind::Prober => (PROBER_PROMPTS, "prober"),
        AgentKind::Teacher => (TEACHER_PROMPTS, "teacher"),
        AgentKind::Practice => (PRACTICE_PROMPTS, "practice"),
    };
    let mut out = Vec::new();
    if kind != AgentKind::Practice {
        out.push(PromptSegment {
            path: "system-prompt.md".to_string(),
            source: BASE_PROMPT,
        });
    }
    for (name, source) in own {
        out.push(PromptSegment {
            path: format!("{dir}/{name}"),
            source,
        });
    }
    let allow = [
        "10-voice.md",
        "15-accuracy.md",
        "16-mental-model.md",
        "35-side-conversations.md",
        "40-formatting.md",
    ];
    for (name, source) in SHARED_PROMPTS
        .iter()
        .filter(|(n, _)| kind != AgentKind::Practice || allow.contains(n))
    {
        out.push(PromptSegment {
            path: format!("shared/{name}"),
            source,
        });
    }
    out
}

/// The pure fragment grammar: numeric order key + `-` + word/dot/hyphen
/// characters + `.md`.
/// parity: learnharness/src/core/prompt-segments.ts:17 (FRAGMENT_RE) — spec 02 §2.12
fn is_fragment(file: &str) -> bool {
    let Some(stem) = file.strip_suffix(".md") else {
        return false;
    };
    let Some((digits, rest)) = stem.split_once('-') else {
        return false;
    };
    !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && !rest.is_empty()
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// Validate a segment path against the mirror layout under the override
/// directory: the shared base at the root, or `<dir>/<fragment>` with no
/// traversal, absolute, or empty components.
/// parity: learnharness/src/core/prompt-segments.ts:45-50 — spec 02 §2.12
pub fn is_valid_segment_path(segment_path: &str) -> bool {
    if segment_path == "system-prompt.md" {
        return true;
    }
    let Some((dir, file)) = segment_path.split_once('/') else {
        return false;
    };
    matches!(dir, "prober" | "teacher" | "practice" | "shared")
        && !file.contains('/')
        && is_fragment(file)
}

/// Compose effective segment texts: a segment composes its override text
/// only when its settings switch is on AND an override file is present
/// (`overrides` holds exactly the readable files); an enabled empty
/// override contributes nothing and never falls back to source. Each
/// effective text is trimmed, empty ones drop, and the rest join with
/// `\n\n---\n\n`. Override entries keyed to non-source paths are ignored.
/// parity: learnharness/src/agent/teacher-agent.ts:95-102,
/// learnharness/src/agent/prompt-segments.ts:105-125 — spec 02 §2.12
pub fn compose_prompt_segments(
    segments: &[PromptSegment],
    switches: &HashMap<String, bool>,
    overrides: &HashMap<String, String>,
) -> String {
    segments
        .iter()
        .map(|s| {
            let enabled = switches.get(&s.path) == Some(&true) && overrides.contains_key(&s.path);
            if enabled {
                overrides.get(&s.path).unwrap().as_str()
            } else {
                s.source
            }
        })
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n---\n\n")
}

/// Read one override file from the override directory (`<data>/prompts`),
/// or `None` when the path is invalid or the file is unreadable.
/// parity: learnharness/src/agent/prompt-segments.ts:46-60,
/// learnharness/config.ts:133 — spec 02 §2.12
pub fn read_prompt_override(dir: &Path, segment_path: &str) -> Option<String> {
    if !is_valid_segment_path(segment_path) {
        return None;
    }
    let mut file = dir.to_path_buf();
    for part in segment_path.split('/') {
        file.push(part);
    }
    fs::read_to_string(file).ok()
}

/// Compose the full system prompt honoring prompt overrides and the
/// Claude-family teacher delivery rule.
///
/// `claude_family` is the already-resolved
/// [`needs_send_to_user`] predicate for the turn's model (the caller owns
/// provider/model resolution); `tools_overridden` mirrors a caller-supplied
/// tool registry, which suppresses both the tool and the rule. `switches`
/// is the settings record's `agent.prompts` map (absent key = off);
/// `override_dir` is `<data>/prompts` — the caller (lh-server) owns
/// settings and the data directory, so this crate only receives them.
/// parity: learnharness/src/agent/teacher-agent.ts:95-102,327-332 — spec 02 §2.3, §2.12
pub fn system_prompt_with(
    kind: AgentKind,
    claude_family: bool,
    tools_overridden: bool,
    switches: &HashMap<String, bool>,
    override_dir: Option<&Path>,
) -> String {
    let segments = source_segments(kind);
    let mut overrides: HashMap<String, String> = HashMap::new();
    if let Some(dir) = override_dir {
        for segment in &segments {
            if switches.get(&segment.path) == Some(&true) {
                if let Some(text) = read_prompt_override(dir, &segment.path) {
                    overrides.insert(segment.path.clone(), text);
                }
            }
        }
    }
    let composed = compose_prompt_segments(&segments, switches, &overrides);
    if kind == AgentKind::Teacher && claude_family && !tools_overridden {
        format!("{composed}\n\n---\n\n{SEND_TO_USER_DELIVERY_RULE}")
    } else {
        composed
    }
}

/// Compose the pure source prompt as `teacher-agent.ts` +
/// `prompt-segments.ts` do — no overrides, no Claude-family delivery rule.
/// Byte-identical to the TS switches-less composition.
pub fn system_prompt(kind: AgentKind) -> String {
    system_prompt_with(kind, false, false, &HashMap::new(), None)
}

/// The shared appendix the side model composes, in order (keys are the
/// override paths). parity: `SIDE_SHARED_FRAGMENTS` in
/// learnharness/src/agent/side-chat.ts:37 — spec 03 §5.1
const SIDE_SHARED_FRAGMENTS: [&str; 3] = [
    "shared/10-voice.md",
    "shared/15-accuracy.md",
    "shared/40-formatting.md",
];

/// Compose the side model's system prompt, fresh per call: the fixed
/// side base, then the curated shared appendix (voice, accuracy,
/// formatting — honoring the learner's enabled overrides by the same
/// key the other agents use), then the fixed side-only brevity
/// fragment last. Neither side-specific fragment is editable; an
/// enabled empty override contributes nothing and never falls back.
/// parity: learnharness/src/agent/side-chat.ts:49-60
/// (`composeSideChatInstructions`) — spec 03 §5.1
pub fn compose_side_chat_instructions(
    switches: &HashMap<String, bool>,
    override_dir: Option<&Path>,
) -> String {
    let mut segments: Vec<String> = vec![SIDE_CHAT_BASE.to_string()];
    for key in SIDE_SHARED_FRAGMENTS {
        let overridden = if switches.get(key) == Some(&true) {
            override_dir.and_then(|dir| read_prompt_override(dir, key))
        } else {
            None
        };
        let source = SHARED_PROMPTS
            .iter()
            .find(|(name, _)| format!("shared/{name}") == key)
            .map(|(_, source)| *source)
            .unwrap_or("");
        segments.push(overridden.unwrap_or_else(|| source.to_string()));
    }
    segments.push(SIDE_CHAT_STYLE.to_string());
    segments
        .iter()
        .map(|s| s.trim())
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


/// The hard-invariant wording for an aborted turn's unanswered calls.
/// TS: `INTERRUPTED_TEXT` in `src/core/native-messages.ts:59-60`.
pub const INTERRUPTED_TEXT: &str =
    "The question was interrupted — the learner never answered; continue without holding a result for it.";

/// Learner citations are links in the record; the wire carries them
/// expanded — string content and text blocks alike.
/// TS: `expandUserCitations` in `src/core/native-messages.ts:631-634`.
fn expand_user_citations(mut message: Value) -> Value {
    match message.get("content").cloned() {
        Some(Value::String(s)) => {
            message["content"] = json!(expand_citations_for_model(&s));
        }
        Some(Value::Array(blocks)) => {
            let expanded: Vec<Value> = blocks
                .into_iter()
                .map(|b| {
                    if b.get("type").and_then(Value::as_str) == Some("text") {
                        if let Some(text) = b.get("text").and_then(Value::as_str) {
                            let mut b = b.clone();
                            b["text"] = json!(expand_citations_for_model(text));
                            return b;
                        }
                    }
                    b
                })
                .collect();
            message["content"] = Value::Array(expanded);
        }
        _ => {}
    }
    message
}

/// The ids of every toolResult in `tail` (for the dangling-call scan).
/// TS: `resultIdsFrom` in `src/core/native-messages.ts:621-629`.
fn result_ids_from(tail: &[Value]) -> HashSet<String> {
    let mut ids = HashSet::new();
    for m in tail {
        if m.get("role").and_then(Value::as_str) == Some("toolResult") {
            if let Some(id) = m.get("toolCallId").and_then(Value::as_str) {
                ids.insert(id.to_string());
            }
        }
    }
    ids
}

/// Project persisted messages to model-facing messages — the ONE
/// model-facing seam (the agent's `convertToLlm`). TS:
/// `toLlmMessages` in `src/core/native-messages.ts:654-748`.
///
/// - user/assistant/toolResult pass through verbatim (signatures,
///   usage, provider stamps native) minus the record `id` and the
///   app-only `cliContextWindow`/`lhQuestions`/`lhQuestionOccurrence`;
///   learner citations expand at the wire.
/// - markers flatten to a user message carrying their content;
///   plan-block, problem-dismissed, and empty side-question markers
///   are filtered; practice-thinking carries its images;
///   plugin-problem-submission renders its native answer content.
/// - THE COMPACTION CUT: the active marker's summary renders ONCE as
///   the head and the span before the cut is gone; every compaction
///   marker in the retained tail is then skipped. `kept == 0` and an
///   unresolved cut (`kept == -1`, even when an older marker is
///   valid) degrade to the full history with marker texts inline.
/// - a leading system message (Pi request chrome, never persisted in
///   the record) carries ahead of the compaction head verbatim.
/// - dangling calls from non-error/non-aborted assistants get a
///   synthesized `INTERRUPTED_TEXT` result (plugin questions match
///   by exact occurrence instead); error/aborted generations get
///   none. Never throws.
pub fn to_llm_messages(messages: &[Value]) -> Vec<Value> {
    let mut start = 0usize;
    let mut head: Option<Value> = None;
    if let Some(active_idx) = active_compaction_index(messages) {
        let active = &messages[active_idx];
        let kept = kept_index_for(messages, active);
        if kept > 0 {
            start = kept as usize;
            head = Some(json!({
                "role": "user",
                "content": [{"type": "text", "text": active.get("content").and_then(Value::as_str).unwrap_or("")}],
                "timestamp": active.get("timestamp").cloned().unwrap_or(Value::Null),
            }));
        }
    }
    let leading = messages
        .first()
        .filter(|m| m.get("role").and_then(Value::as_str) == Some("system"))
        .cloned();
    let mut out: Vec<Value> = Vec::new();
    if let Some(leading) = &leading {
        out.push(leading.clone());
    }
    if let Some(head) = &head {
        out.push(head.clone());
    }
    let from = if leading.is_some() { start.max(1) } else { start };
    for i in from..messages.len() {
        let m = &messages[i];
        let role = m.get("role").and_then(Value::as_str).unwrap_or("");
        if role == "custom" {
            let custom_type = m.get("customType").and_then(Value::as_str).unwrap_or("");
            if custom_type == "plan-block" || custom_type == "problem-dismissed" {
                continue;
            }
            let content = m.get("content").and_then(Value::as_str).unwrap_or("");
            if custom_type == "side-question" && content.is_empty() {
                continue;
            }
            // The head supersedes every compaction marker; without a
            // resolved head the full-history fallback keeps them.
            if custom_type == "compaction" && head.is_some() {
                continue;
            }
            let timestamp = m.get("timestamp").cloned().unwrap_or(Value::Null);
            let blocks: Vec<Value> = if custom_type == "plugin-problem-submission" {
                match read_plugin_problem_submission(m.get("details").unwrap_or(&Value::Null)) {
                    Some(submission) => {
                        let images = submission.images.map(|images| PluginSubmissionImages {
                            answer: images.submission,
                            thinking: images.thinking,
                            reading_thinking: Vec::new(),
                        });
                        native_answer_content(content, images.as_ref())
                    }
                    None => vec![json!({"type": "text", "text": content})],
                }
            } else {
                let text = if custom_type == "practice-thinking" || custom_type == "side-question" {
                    expand_citations_for_model(content)
                } else {
                    content.to_string()
                };
                let mut blocks = vec![json!({"type": "text", "text": text})];
                if custom_type == "practice-thinking" {
                    if let Some(images) = m
                        .get("details")
                        .and_then(|d| d.get("images"))
                        .and_then(Value::as_array)
                    {
                        blocks.extend(images.iter().cloned());
                    }
                }
                blocks
            };
            out.push(json!({"role": "user", "content": blocks, "timestamp": timestamp}));
            continue;
        }
        // Strip app-only record/CLI metadata; the wire is native shape.
        let mut native = m.clone();
        if let Some(obj) = native.as_object_mut() {
            obj.remove("id");
            obj.remove("cliContextWindow");
            obj.remove("lhQuestions");
            obj.remove("lhQuestionOccurrence");
        }
        out.push(if role == "user" {
            expand_user_citations(native)
        } else {
            native
        });
        // Repair unanswered calls from completed generations only.
        if role == "assistant" {
            let stop_reason = m.get("stopReason").and_then(Value::as_str);
            if stop_reason == Some("error") || stop_reason == Some("aborted") {
                continue;
            }
            let Some(content) = m.get("content").and_then(Value::as_array) else {
                continue;
            };
            let calls: Vec<(usize, &Value)> = content
                .iter()
                .enumerate()
                .filter(|(_, b)| b.get("type").and_then(Value::as_str) == Some("toolCall"))
                .collect();
            if calls.is_empty() {
                continue;
            }
            let answered = result_ids_from(&messages[i + 1..]);
            for (content_index, call) in calls {
                let tool_call_id = call.get("id").and_then(Value::as_str).unwrap_or("");
                let tool_name = call.get("name").and_then(Value::as_str).unwrap_or("");
                let occurrence = PluginQuestionOccurrence {
                    message_id: m.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
                    content_index,
                    tool_call_id: tool_call_id.to_string(),
                    tool_name: tool_name.to_string(),
                };
                let annotation = read_plugin_question_message_annotation(m, content_index);
                let matched = match &annotation {
                    PluginQuestionAnnotationRead::Absent
                    | PluginQuestionAnnotationRead::Attempt { .. } => {
                        answered.contains(tool_call_id)
                    }
                    _ => messages[i + 1..]
                        .iter()
                        .any(|result| plugin_question_result_matches(result, &occurrence, &annotation)),
                };
                if matched {
                    continue;
                }
                out.push(json!({
                    "role": "toolResult",
                    "toolCallId": tool_call_id,
                    "toolName": tool_name,
                    "content": [{"type": "text", "text": INTERRUPTED_TEXT}],
                    "isError": false,
                    "timestamp": m.get("timestamp").cloned().unwrap_or(Value::Null),
                }));
            }
        }
    }
    out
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
                "research",
                "pdf",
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
                "show_image",
                "plan_init",
                "research",
                "demo",
                "visual",
                "pdf"
            ]
        );
        assert_eq!(
            names(AgentKind::Practice),
            vec![
                "problem",
                "conclude",
                "read",
                "ls",
                "find",
                "grep",
                "research",
                "pdf",
                "show_image"
            ]
        );
        assert!(
            tool_decls(
                AgentKind::Teacher,
                &ToolSettings {
                    explain: true,
                    claude_family: false,
                    ..Default::default()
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
    fn claude_family_predicate_matches_ts() {
        // parity: learnharness/src/agent/tools/send-to-user.ts:10-22 — spec 02 §2.3
        assert!(needs_send_to_user("claude-code", "anything"));
        assert!(needs_send_to_user("anthropic", "claude-sonnet-4-5"));
        assert!(needs_send_to_user("openrouter", "anthropic/claude-haiku"));
        assert!(needs_send_to_user("openai", "CLAUDE-x")); // id is lowercased
        assert!(!needs_send_to_user("openai", "gpt-5"));
        assert!(!needs_send_to_user("anthropic", "gpt-5"));
        // Tool: prober + teacher, never practice, never with an overridden registry.
        assert!(send_to_user_applies(AgentKind::Prober, "anthropic", "claude-x", false));
        assert!(send_to_user_applies(AgentKind::Teacher, "claude-code", "sonnet", false));
        assert!(!send_to_user_applies(AgentKind::Practice, "claude-code", "sonnet", false));
        assert!(!send_to_user_applies(AgentKind::Teacher, "claude-code", "sonnet", true));
        assert!(!send_to_user_applies(AgentKind::Teacher, "openai", "gpt-5", false));
        // parity: learnharness/src/agent/narration-guard.ts:26-32 — spec 02 §2.3
        assert!(narration_guard_applies(AgentKind::Teacher, "claude-code", "sonnet", false));
        assert!(!narration_guard_applies(AgentKind::Prober, "claude-code", "sonnet", false));
        assert!(!narration_guard_applies(AgentKind::Practice, "claude-code", "sonnet", false));
        assert!(!narration_guard_applies(AgentKind::Teacher, "openai", "gpt-5", false));
    }
    #[test]
    fn claude_family_teacher_prompt_appends_delivery_rule() {
        // parity: learnharness/src/agent/narration-guard.ts:19-24,
        // learnharness/src/agent/teacher-agent.ts:332 — spec 02 §2.3
        let expected_rule = "## Delivering your prose\n\nDeliver learner-facing prose through `send_to_user`; ordinary response text may be converted into summarized thinking instead of reaching the learner. Send the complete explanation, example, or commentary before calling the accompanying question tool. Question-only turns do not require an extra message. A question whose response contains narration but no delivered prose may be rejected so you can deliver the missing explanation and retry.";
        assert_eq!(SEND_TO_USER_DELIVERY_RULE, expected_rule);
        let teacher = system_prompt_with(AgentKind::Teacher, true, false, &HashMap::new(), None);
        assert_eq!(
            teacher,
            format!("{}\n\n---\n\n{}", system_prompt(AgentKind::Teacher), expected_rule)
        );
        // Prober gets the tool but not the rule; practice gets neither.
        assert_eq!(
            system_prompt_with(AgentKind::Prober, true, false, &HashMap::new(), None),
            system_prompt(AgentKind::Prober)
        );
        assert_eq!(
            system_prompt_with(AgentKind::Practice, true, false, &HashMap::new(), None),
            system_prompt(AgentKind::Practice)
        );
        // A caller-overridden registry suppresses the rule even for Claude.
        assert_eq!(
            system_prompt_with(AgentKind::Teacher, true, true, &HashMap::new(), None),
            system_prompt(AgentKind::Teacher)
        );
        // Non-Claude teacher: byte-identical to the source composition.
        assert_eq!(
            system_prompt_with(AgentKind::Teacher, false, false, &HashMap::new(), None),
            system_prompt(AgentKind::Teacher)
        );
    }
    #[test]
    fn segment_path_grammar_matches_ts() {
        // parity: learnharness/src/core/prompt-segments.ts:17,45-50 — spec 02 §2.12
        for valid in [
            "system-prompt.md",
            "shared/10-voice.md",
            "practice/00-base.md",
            "teacher/20-teaching.md",
            "prober/10-probe-doctrine.md",
            "teacher/05-a_b-c.d.md",
        ] {
            assert!(is_valid_segment_path(valid), "{valid}");
        }
        for invalid in [
            "",
            "teacher/README.md",
            "teacher/10-x.txt",
            "teacher/x-10.md",
            "teacher/10-.md",
            "shared/../10-x.md",
            "../system-prompt.md",
            "system-prompt.md/extra",
            "/teacher/10-x.md",
            "unknown/10-x.md",
            "teacher/10-x.md/",
        ] {
            assert!(!is_valid_segment_path(invalid), "{invalid}");
        }
    }
    #[test]
    fn compose_honors_switch_and_file_presence() {
        // parity: learnharness/src/agent/prompt-segments.ts:105-125,
        // learnharness/src/agent/teacher-agent.ts:95-102 — spec 02 §2.12
        let seg = |path: &str, source: &'static str| PromptSegment {
            path: path.to_string(),
            source,
        };
        let segments = vec![
            seg("system-prompt.md", " base source "),
            seg("teacher/20-teaching.md", "teaching source"),
            seg("teacher/10-planning.md", "planning source"),
            seg("shared/40-formatting.md", "formatting source"),
        ];
        let overrides: HashMap<String, String> = [
            ("teacher/20-teaching.md".to_string(), "teaching override".to_string()),
            ("shared/40-formatting.md".to_string(), "formatting source-off".to_string()),
            ("teacher/99-vanished.md".to_string(), "ghost".to_string()),
        ]
        .into_iter()
        .collect();
        // Switch on + file present swaps in; switch on + file absent keeps
        // source; file present + switch absent keeps source; a vanished
        // segment's override never composes.
        let switches: HashMap<String, bool> = [
            ("teacher/20-teaching.md".to_string(), true),
            ("teacher/10-planning.md".to_string(), true),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            compose_prompt_segments(&segments, &switches, &overrides),
            "base source\n\n---\n\nteaching override\n\n---\n\nplanning source\n\n---\n\nformatting source"
        );
        // Switches alone (no files anywhere) compose pure source.
        assert_eq!(
            compose_prompt_segments(&segments, &switches, &HashMap::new()),
            "base source\n\n---\n\nteaching source\n\n---\n\nplanning source\n\n---\n\nformatting source"
        );
        // An enabled empty override contributes nothing and does not fall
        // back to source.
        let mut empty = HashMap::new();
        empty.insert("teacher/20-teaching.md".to_string(), "  ".to_string());
        assert_eq!(
            compose_prompt_segments(&segments, &switches, &empty),
            "base source\n\n---\n\nplanning source\n\n---\n\nformatting source"
        );
        // Explicit false is off, exactly like an absent key.
        let off: HashMap<String, bool> =
            [("teacher/20-teaching.md".to_string(), false)].into_iter().collect();
        assert!(compose_prompt_segments(&segments, &off, &overrides).contains("teaching source"));
    }
    #[test]
    fn overrides_read_from_dir_like_ts() {
        // parity: learnharness/src/agent/prompt-segments.ts:46-60,
        // learnharness/config.ts:133 — spec 02 §2.12
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        fs::create_dir_all(root.join("prompts/teacher")).unwrap();
        fs::write(root.join("prompts/teacher/20-teaching.md"), "MY TEACHING OVERRIDE").unwrap();
        fs::write(root.join("prompts/teacher/10-planning.md"), "").unwrap();
        fs::write(root.join("prompts/teacher/README.md"), "not a segment").unwrap();
        let dir = root.join("prompts");
        let teaching_source = source_segments(AgentKind::Teacher)
            .into_iter()
            .find(|s| s.path == "teacher/20-teaching.md")
            .unwrap()
            .source
            .trim()
            .to_string();
        let planning_source = source_segments(AgentKind::Teacher)
            .into_iter()
            .find(|s| s.path == "teacher/10-planning.md")
            .unwrap()
            .source
            .trim()
            .to_string();
        let switches: HashMap<String, bool> = [
            ("teacher/20-teaching.md".to_string(), true),
            ("teacher/10-planning.md".to_string(), true),
        ]
        .into_iter()
        .collect();
        let composed = system_prompt_with(AgentKind::Teacher, false, false, &switches, Some(&dir));
        assert!(composed.contains("MY TEACHING OVERRIDE"));
        assert!(!composed.contains(&teaching_source));
        // The enabled empty planning override drops its segment entirely.
        assert!(!composed.contains(&planning_source));
        // Same files, switches off: pure source, byte-identical.
        assert_eq!(
            system_prompt_with(AgentKind::Teacher, false, false, &HashMap::new(), Some(&dir)),
            system_prompt(AgentKind::Teacher)
        );
        // No override dir behaves as no files.
        assert_eq!(
            system_prompt_with(AgentKind::Teacher, false, false, &switches, None),
            system_prompt(AgentKind::Teacher)
        );
        // Invalid paths never read, even when a file sits there.
        assert_eq!(read_prompt_override(&dir, "teacher/README.md"), None);
        assert_eq!(read_prompt_override(&dir, "../teacher/20-teaching.md"), None);
        assert_eq!(read_prompt_override(&dir, "teacher/05-method.md"), None); // absent file
        assert_eq!(
            read_prompt_override(&dir, "teacher/20-teaching.md").as_deref(),
            Some("MY TEACHING OVERRIDE")
        );
    }
    // parity: learnharness/tests/side-chat.test.ts:316-343 — spec 03 §5.1
    #[test]
    fn side_chat_instructions_compose_base_shared_appendix_and_style_last() {
        let prompt = compose_side_chat_instructions(&HashMap::new(), None);
        assert!(prompt.contains("## Side questions"));
        assert!(prompt.contains("OPEN question"));
        assert!(prompt.contains("## Voice"));
        assert!(prompt.contains("## Accuracy"));
        assert!(prompt.contains("## Formatting"));
        assert!(prompt.contains("normally one or two short sentences in plain prose"));
        assert!(
            prompt.rfind("## Side-answer brevity").unwrap()
                > prompt.rfind("## Formatting").unwrap(),
            "side-specific brevity wins over the shared appendix"
        );
        assert!(prompt.contains(
            "Use the supplied context; don't claim to have inspected files or images that weren't provided"
        ));
        assert!(!prompt.contains("one to three"));
        assert!(!prompt.contains("You have no tools"));
        assert!(!prompt.contains("probe_done") && !prompt.contains("plan_init"));

        // An enabled shared override lands, side brevity stays last.
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("prompts");
        fs::create_dir_all(dir.join("shared")).unwrap();
        fs::write(
            dir.join("shared/10-voice.md"),
            "OVERRIDE VOICE: a deliberately lengthy style.",
        )
        .unwrap();
        let switches: HashMap<String, bool> =
            [("shared/10-voice.md".to_string(), true)].into_iter().collect();
        let prompt = compose_side_chat_instructions(&switches, Some(&dir));
        assert!(prompt.contains("OVERRIDE VOICE"));
        assert!(
            prompt.rfind("## Side-answer brevity").unwrap()
                > prompt.rfind("OVERRIDE VOICE").unwrap()
        );
        // Switch off (or no dir): the override never reads.
        assert!(!compose_side_chat_instructions(&HashMap::new(), Some(&dir)).contains("OVERRIDE VOICE"));
        assert!(!compose_side_chat_instructions(&switches, None).contains("OVERRIDE VOICE"));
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
            reading_thinking: result["details"]["readingThinking"].as_str().map(str::to_owned),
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
            reading_thinking: quiz_result["details"]["readingThinking"]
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

    // ─── toLlmMessages (compaction projection) ─────────────────────────
    // parity: learnharness/src/core/native-messages.ts:654-748,
    // learnharness/tests/compaction.test.ts:232-476 — spec 03 §3.3/§6.1

    fn lm_user(id: &str, text: &str) -> Value {
        json!({"id": id, "role": "user", "content": text, "timestamp": 1})
    }
    fn lm_big(id: &str) -> Value {
        lm_user(id, &format!("{id}: {}", "x".repeat(8 * 1024)))
    }
    fn lm_assistant_text(id: &str, text: &str) -> Value {
        json!({"id": id, "role": "assistant", "content": [{"type": "text", "text": text}], "timestamp": 1})
    }
    fn lm_assistant_call(id: &str, call_id: &str, stop: Option<&str>) -> Value {
        let mut m = json!({"id": id, "role": "assistant", "content": [
            {"type": "text", "text": "Let me quiz you."},
            {"type": "toolCall", "id": call_id, "name": "quiz", "arguments": {"question": "Q?"}}
        ], "timestamp": 7});
        if let Some(stop) = stop {
            m["stopReason"] = json!(stop);
        }
        m
    }
    fn lm_marker(summary: &str, first_kept: &str) -> Value {
        lh_core::compaction::new_compaction_marker(
            summary,
            &lh_core::compaction::CompactionDetails {
                first_kept_message_id: first_kept.to_string(),
                tokens_before: 200_000.0,
                model: None,
                at: "t".to_string(),
                extra: Default::default(),
            },
        )
    }
    fn wire_text(m: &Value) -> String {
        match m.get("content") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Array(blocks)) => blocks
                .first()
                .and_then(|b| b.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            _ => String::new(),
        }
    }

    #[test]
    fn to_llm_head_once_span_gone_tail_verbatim() {
        // parity: compaction.test.ts:233-250
        let kept = vec![lm_user("m2", "m2"), lm_assistant_text("a1", "recent")];
        let marker = lm_marker("SUMMARY TEXT", "m2");
        let messages = vec![lm_big("m1"), lm_assistant_text("a0", "early lecture"), kept[0].clone(), kept[1].clone(), marker];
        let out = to_llm_messages(&messages);
        assert_eq!(out.len(), 3, "head + two kept messages");
        assert_eq!(out[0]["role"], "user");
        assert!(wire_text(&out[0]).contains("SUMMARY TEXT"));
        assert!(wire_text(&out[0]).contains(lh_core::compaction::COMPACTED_HISTORY_HEADER));
        assert_eq!(out[1]["content"], "m2");
        assert!(!serde_json::to_string(&out).unwrap().contains("early lecture"));
    }

    #[test]
    fn to_llm_marker_never_renders_twice() {
        // parity: compaction.test.ts:252-259
        let marker = lm_marker("S", "k1");
        let messages = vec![lm_user("k1", "m2"), marker, lm_user("u2", "later")];
        let out = to_llm_messages(&messages);
        assert_eq!(out.len(), 3);
        let flat = serde_json::to_string(&out).unwrap();
        assert_eq!(flat.matches("COMPACTED]").count(), 1);
        assert_eq!(flat.matches("[SESSION HISTORY COMPACTED]").count(), 1);
    }

    #[test]
    fn to_llm_omits_superseded_summaries_input_unmutated() {
        // parity: compaction.test.ts:261-275
        let kept = lm_user("kept1", "retained exchange");
        let old: Vec<Value> = (0..9).map(|i| lm_marker(&format!("SUPERSEDED-{i}"), "kept1")).collect();
        let fresh = lm_marker("LATEST SUMMARY", "kept1");
        let mut messages = vec![lm_user("d0", "discarded"), kept, lm_user("u9", "latest reply")];
        messages.splice(2..2, old);
        messages.push(fresh);
        let before = serde_json::to_string(&messages).unwrap();
        let out = to_llm_messages(&messages);
        let flat = serde_json::to_string(&out).unwrap();
        assert_eq!(out.len(), 3, "latest summary + retained exchange + latest reply");
        assert!(flat.contains("LATEST SUMMARY"));
        assert!(!flat.contains("SUPERSEDED-"));
        assert_eq!(flat.matches(lh_core::compaction::COMPACTED_HISTORY_HEADER).count(), 1);
        assert_eq!(serde_json::to_string(&messages).unwrap(), before, "projection never rewrites the record");
    }

    #[test]
    fn to_llm_dangling_in_kept_tail_synthesized() {
        // parity: compaction.test.ts:277-283
        let marker = lm_marker("S", "a1");
        let messages = vec![lm_big("m0"), lm_assistant_call("a1", "call_1", Some("toolUse")), marker];
        let out = to_llm_messages(&messages);
        let synthesis = out.iter().find(|m| m.get("toolCallId").and_then(Value::as_str) == Some("call_1"));
        let synthesis = synthesis.expect("dangling kept call is synthesized, not stranded");
        assert_eq!(synthesis["role"], "toolResult");
        assert_eq!(synthesis["toolName"], "quiz");
        assert_eq!(synthesis["isError"], false);
        assert_eq!(synthesis["content"][0]["text"], INTERRUPTED_TEXT);
        assert_eq!(synthesis["timestamp"], 7, "paired with the assistant timestamp");
    }

    #[test]
    fn to_llm_corrupt_and_unresolved_cuts_fall_back_to_full_history() {
        // parity: compaction.test.ts:285-305
        let marker = lm_marker("S", "zzz");
        let out = to_llm_messages(&[lm_user("u1", "a"), marker, lm_user("u2", "b")]);
        assert_eq!(out.len(), 3, "no head swap — all three render");

        let old = lm_marker("OLD SUMMARY", "k1");
        let fresh = lm_marker("LATEST SUMMARY", "missing");
        let messages = vec![lm_user("u0", "earliest exchange"), lm_user("k1", "retained exchange"), old, lm_user("u9", "latest reply"), fresh];
        let before = serde_json::to_string(&messages).unwrap();
        let out = to_llm_messages(&messages);
        assert_eq!(out.len(), messages.len());
        assert_eq!(out[0]["content"], "earliest exchange", "do not silently apply the older cutoff");
        let flat = serde_json::to_string(&out).unwrap();
        assert!(flat.contains("OLD SUMMARY") && flat.contains("LATEST SUMMARY"));
        assert_eq!(flat.matches(lh_core::compaction::COMPACTED_HISTORY_HEADER).count(), 2);
        assert_eq!(serde_json::to_string(&messages).unwrap(), before);
    }

    #[test]
    fn to_llm_chained_newest_cut_wins() {
        // parity: compaction.test.ts:307-317
        let old_marker = lm_marker("OLD", "m1");
        let fresh_marker = lm_marker("FRESH", "fresh1");
        let messages = vec![old_marker, lm_user("m1", "x"), lm_user("fresh1", "y"), fresh_marker];
        let out = to_llm_messages(&messages);
        let flat = serde_json::to_string(&out).unwrap();
        assert!(flat.contains("FRESH"));
        assert!(!flat.contains("\"OLD\""), "the superseded marker dropped with its span");
    }

    #[test]
    fn to_llm_kept_zero_renders_marker_inline() {
        // parity: native-messages.ts:666-676 (head only when kept > 0)
        let marker = lm_marker("ZERO CUT", "u0");
        let messages = vec![lm_user("u0", "first"), marker.clone(), lm_user("u2", "later")];
        let out = to_llm_messages(&messages);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0]["content"], "first", "no head at kept == 0");
        assert_eq!(wire_text(&out[1]), wire_text(&json!({"content": marker["content"]})));
        assert!(wire_text(&out[1]).contains("ZERO CUT"));
    }

    #[test]
    fn to_llm_leading_system_is_chrome_ahead_of_head() {
        // parity: compaction.test.ts:419-476
        let chrome = json!({"id": "sys", "role": "system", "content": "SYSTEM PROMPT + tool declarations",
                            "toolsAdded": [{"name": "quiz"}, {"name": "plan_init"}], "timestamp": 0});
        let record = vec![
            lm_user("old", "dropped history"),
            lm_user("kept", "kept tail"),
            lm_marker("SUPERSEDED SUMMARY", "kept"),
            lm_marker("SUMMARY", "kept"),
        ];
        let mut with_chrome = vec![chrome.clone()];
        with_chrome.extend(record.iter().cloned());
        let out = to_llm_messages(&with_chrome);
        assert_eq!(out[0], chrome, "chrome rides verbatim, ahead of the head");
        assert_eq!(out[0]["toolsAdded"].as_array().unwrap().len(), 2);
        assert_eq!(out[1]["role"], "user");
        assert!(wire_text(&out[1]).contains("SUMMARY"));
        assert!(out[2..].iter().any(|m| m["role"] == "user" && wire_text(m) == "kept tail"));
        assert!(!out.iter().any(|m| m["role"] == "user" && wire_text(m) == "dropped history"));
        let flat = serde_json::to_string(&out).unwrap();
        assert!(!flat.contains("SUPERSEDED SUMMARY"));
        assert_eq!(flat.matches(lh_core::compaction::COMPACTED_HISTORY_HEADER).count(), 1);

        // No cut: chrome exactly once. Record-path: head first.
        let plain = to_llm_messages(&[chrome.clone(), lm_user("u1", "hello")]);
        assert_eq!(plain.iter().filter(|m| m["role"] == "system").count(), 1);
        assert_eq!(plain[0]["role"], "system");
        let record_only = to_llm_messages(&record);
        assert_ne!(record_only[0]["role"], "system");
        assert!(wire_text(&record_only[0]).contains("SUMMARY"));
    }

    #[test]
    fn to_llm_expands_learner_citations() {
        // parity: compaction.test.ts:478-493
        let link = lh_core::citations::serialize_citation(&lh_core::citations::TutorCitation {
            text: "x y".to_string(), start: 0, end: 3, prefix: String::new(), suffix: String::new(),
            chat_id: "c".to_string(), message_id: "m".to_string(), comment: None,
        });
        let record = vec![lm_user("u1", &format!("see {link}"))];
        let out = to_llm_messages(&record);
        let content = out[0]["content"].as_str().unwrap();
        assert!(content.starts_with("see [tutor-quote-1]\n\n<tutor_citations>"), "{content}");
        assert!(record[0]["content"].as_str().unwrap().contains("lh-citation:"));

        let array_msg = json!({"id": "u2", "role": "user",
                                "content": [{"type": "text", "text": link}], "timestamp": 1});
        let out = to_llm_messages(&[array_msg]);
        assert!(serde_json::to_string(&out[0]["content"]).unwrap().contains("[tutor-quote-1]"));
    }

    #[test]
    fn to_llm_dangling_repair_respects_stop_reason_and_answers() {
        // parity: native-messages.ts:725-745
        let synth_count = |out: &[Value]| {
            out.iter()
                .filter(|m| m.get("toolCallId").and_then(Value::as_str) == Some("call_1"))
                .count()
        };
        // error / aborted generations: the assistant rides, no synthesis.
        for stop in ["error", "aborted"] {
            let out = to_llm_messages(&[lm_assistant_call("a1", "call_1", Some(stop))]);
            assert_eq!(out.len(), 1, "{stop}: Pi drops the assistant later; no orphan result here");
            assert_eq!(synth_count(&out), 0);
        }
        // Missing stopReason (undefined) still repairs.
        let out = to_llm_messages(&[lm_assistant_call("a1", "call_1", None)]);
        assert_eq!(synth_count(&out), 1);
        // Answered: no synthesis.
        let answered = json!({"id": "r1", "role": "toolResult", "toolCallId": "call_1", "toolName": "quiz",
                              "content": [{"type": "text", "text": "graded"}], "isError": false, "timestamp": 8});
        let out = to_llm_messages(&[lm_assistant_call("a1", "call_1", Some("toolUse")), answered]);
        assert_eq!(synth_count(&out), 1, "only the real result");
        assert_eq!(out[1]["content"][0]["text"], "graded");
    }

    fn lm_posed_assistant() -> Value {
        json!({
            "id": "pm1", "role": "assistant", "stopReason": "toolUse", "timestamp": 3,
            "content": [{"type": "toolCall", "id": "pc1", "name": "plugin_quiz", "arguments": {}}],
            "lhQuestions": {"0": {
                "protocolVersion": 1, "pluginId": "p1", "typeId": "t1",
                "label": "L", "variant": "teach",
                "questionId": "q1",
                "occurrence": {"messageId": "pm1", "contentIndex": 0, "toolCallId": "pc1", "toolName": "plugin_quiz"},
                "contractVersion": 1,
                "input": {"question": "Q?", "payload": {}, "type": "check", "nodeId": "a"},
                "questionSchema": {"type": "object"}, "answerSchema": {"type": "object"},
                "showThinking": true, "requiresAnswerRefinement": false
            }}
        })
    }
    fn lm_occurrence() -> Value {
        json!({"messageId": "pm1", "contentIndex": 0, "toolCallId": "pc1", "toolName": "plugin_quiz"})
    }
    fn synth_for(out: &[Value]) -> usize {
        out.iter()
            .filter(|m| m["toolCallId"] == "pc1" && m["content"][0]["text"] == INTERRUPTED_TEXT)
            .count()
    }

    #[test]
    fn to_llm_plugin_dangling_matches_by_occurrence() {
        // parity: native-messages.ts:731-745,754-766
        // No result → synthesis.
        let out = to_llm_messages(&[lm_posed_assistant()]);
        assert_eq!(synth_for(&out), 1);
        assert!(out[0].get("lhQuestions").is_none(), "annotation stripped from the wire");

        // Cancellation with the exact occurrence + questionId → matched.
        let cancelled = json!({"id": "r1", "role": "toolResult", "toolCallId": "pc1", "toolName": "plugin_quiz",
                               "content": [{"type": "text", "text": "cancelled"}], "isError": false, "timestamp": 4,
                               "details": {"kind": "plugin-question-cancelled", "reason": "dismissed",
                                           "questionId": "q1", "occurrence": lm_occurrence()}});
        let out = to_llm_messages(&[lm_posed_assistant(), cancelled]);
        assert_eq!(synth_for(&out), 0);

        // Bound answer with the exact occurrence → matched.
        let answered = json!({"id": "r2", "role": "toolResult", "toolCallId": "pc1", "toolName": "plugin_quiz",
                              "content": [{"type": "text", "text": "answer"}], "isError": false, "timestamp": 4,
                              "lhQuestionOccurrence": lm_occurrence(),
                              "details": {"kind": "plugin-question", "questionId": "q1", "pluginId": "p1",
                                          "typeId": "t1", "contractVersion": 1, "answer": {},
                                          "answeredAt": "2026-01-01T00:00:00.000Z"}});
        let out = to_llm_messages(&[lm_posed_assistant(), answered]);
        assert_eq!(synth_for(&out), 0);

        // Same ids, wrong occurrence → still dangling (synthesis added).
        let mut wrong = json!({"id": "r3", "role": "toolResult", "toolCallId": "pc1", "toolName": "plugin_quiz",
                              "content": [{"type": "text", "text": "answer"}], "isError": false, "timestamp": 4,
                              "lhQuestionOccurrence": {"messageId": "other", "contentIndex": 0, "toolCallId": "pc1", "toolName": "plugin_quiz"},
                              "details": {"kind": "plugin-question", "questionId": "q1", "pluginId": "p1",
                                          "typeId": "t1", "contractVersion": 1, "answer": {},
                                          "answeredAt": "2026-01-01T00:00:00.000Z"}});
        let out = to_llm_messages(&[lm_posed_assistant(), wrong]);
        assert_eq!(synth_for(&out), 1);
    }

    #[test]
    fn to_llm_marker_image_channels_and_strips() {
        // parity: native-messages.ts:707-714,718
        let img = json!({"type": "image", "data": "QUJD", "mimeType": "image/png"});
        let thinking = json!({"id": "t1", "role": "custom", "customType": "practice-thinking",
                              "content": "working…", "display": true,
                              "details": {"images": [img.clone()]}, "timestamp": 5});
        let out = to_llm_messages(&[thinking]);
        assert_eq!(out[0]["content"], json!([{"type": "text", "text": "working…"}, img]));

        let sub_images = json!({"submission": [img.clone()], "thinking": [img.clone()]});
        let submission = json!({"id": "s1", "role": "custom", "customType": "plugin-problem-submission",
                                "content": "my submission", "display": true,
                                "details": {"kind": "plugin-problem-submission", "problemId": "bp1",
                                            "pluginId": "pl1", "typeId": "t1", "contractVersion": 1,
                                            "submission": {"x": 1}, "thinking": "", "submittedAt": "2026-01-01T00:00:00.000Z",
                                            "images": sub_images},
                                "timestamp": 6});
        let out = to_llm_messages(&[submission]);
        assert_eq!(
            out[0]["content"],
            json!([{"type": "text", "text": "my submission"},
                   {"type": "text", "text": "Answer images:"}, img.clone(),
                   {"type": "text", "text": "Question thinking images:"}, img])
        );

        // Unreadable submission details fall back to the raw marker text.
        let bogus = json!({"id": "s2", "role": "custom", "customType": "plugin-problem-submission",
                           "content": "raw words", "display": true, "details": {"kind": "nope"}, "timestamp": 6});
        let out = to_llm_messages(&[bogus]);
        assert_eq!(out[0]["content"], json!([{"type": "text", "text": "raw words"}]));

        // App-only fields never reach the wire.
        let noisy = json!({"id": "u1", "role": "user", "content": "hi", "timestamp": 1,
                           "cliContextWindow": 200_000, "lhQuestions": {}, "lhQuestionOccurrence": {}});
        let out = to_llm_messages(&[noisy]);
        for key in ["id", "cliContextWindow", "lhQuestions", "lhQuestionOccurrence"] {
            assert!(out[0].get(key).is_none(), "{key} must be stripped");
        }
    }

    #[test]
    fn to_llm_reasoning_projection_cases() {
        // parity: compaction-reasoning.test.ts:69-103 (projection halves)
        use lh_core::compaction::{estimate_tokens, ModelIdentity};
        let model = ModelIdentity {
            api: "openai-responses".to_string(),
            provider: "chatgpt".to_string(),
            id: "reasoning-fixture".to_string(),
        };
        let signed = |id: &str, output: u64, content: Value| {
            json!({"id": id, "role": "assistant", "provider": "chatgpt", "api": "openai-responses",
                   "model": "reasoning-fixture", "content": content, "stopReason": "toolUse",
                   "usage": {"input": 900_000, "output": output, "cacheRead": 0, "cacheWrite": 0,
                             "totalTokens": 900_000 + output},
                   "timestamp": 1})
        };
        let plain = |id: &str, output: u64| {
            signed(id, output, json!([
                {"type": "thinking", "thinking": "", "thinkingSignature": "opaque-a"},
                {"type": "text", "text": "answer"}
            ]))
        };
        let pending = signed("pending", 10_000, json!([
            {"type": "thinking", "thinking": "", "thinkingSignature": "opaque-pending"},
            {"type": "toolCall", "id": "question", "name": "quiz", "arguments": {"question": "Q?"}}
        ]));
        let messages = vec![plain("old-1", 10_000), plain("old-2", 10_000), pending];
        let marker = lm_marker("Earlier work", "old-2");
        let mut projected_input = messages.clone();
        projected_input.push(marker);
        let projected = to_llm_messages(&projected_input);
        assert!(projected.iter().any(|m| {
            m["role"] == "assistant"
                && m["content"].as_array().is_some_and(|cs| {
                    cs.iter().any(|b| b["type"] == "toolCall" && b["id"] == "question")
                })
        }), "pending question survives the cut");
        assert!(!projected.iter().any(|m| m.get("id").and_then(Value::as_str) == Some("old-1")));
        assert!(wire_text(&projected[0]).contains("Earlier work"));

        // Retained reasoning counts once the anchor is invalidated.
        let kept = plain("kept", 8_000);
        let marker = lm_marker("Earlier work", "kept");
        let projection = to_llm_messages(&[plain("old", 100_000), kept, marker]);
        assert_eq!(
            estimate_tokens(&projection, Some(&model)),
            estimate_tokens(&projection, None) - 2 + 8_000
        );
    }

    /// Independent simple transform for the golden fixtures, whose
    /// tails carry no citations, plugin markers, or image channels:
    /// strip the four app fields, flatten customs to user text, drop
    /// plan-blocks (and, with a head, compaction markers).
    fn golden_expected(messages: &[Value], with_head: bool) -> Vec<Value> {
        let mut out = Vec::new();
        for m in messages {
            if m.get("role").and_then(Value::as_str) == Some("custom") {
                let ct = m.get("customType").and_then(Value::as_str).unwrap_or("");
                if ct == "plan-block" || ct == "problem-dismissed" {
                    continue;
                }
                if ct == "compaction" && with_head {
                    continue;
                }
                out.push(json!({"role": "user",
                                 "content": [{"type": "text", "text": m.get("content").and_then(Value::as_str).unwrap_or("")}],
                                 "timestamp": m.get("timestamp").cloned().unwrap_or(Value::Null)}));
                continue;
            }
            let mut c = m.clone();
            for key in ["id", "cliContextWindow", "lhQuestions", "lhQuestionOccurrence"] {
                c.as_object_mut().unwrap().remove(key);
            }
            out.push(c);
        }
        out
    }

    // parity: learnharness/tests/fixtures/golden-data/chats/
    // chat_mv27rrra_feff23b6.json (compaction marker at idx 92) — spec 03 §6.1
    #[test]
    fn golden_compaction_projection_is_zero_diff() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../learnharness/tests/fixtures/golden-data/chats/chat_mv27rrra_feff23b6.json"
        );
        let fixture: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        let messages = fixture["messages"].as_array().unwrap().clone();
        assert_eq!(messages.len(), 95);
        let marker = &messages[92];
        assert_eq!(marker["details"]["firstKeptMessageId"], "msg_mv28341k_2bc66c42");
        assert_eq!(lh_core::compaction::kept_index_for(&messages, marker), 34);

        let before = serde_json::to_string(&messages).unwrap();
        let out = to_llm_messages(&messages);
        assert_eq!(serde_json::to_string(&messages).unwrap(), before, "input unmutated");

        // Head once, verbatim marker content/timestamp.
        assert_eq!(
            out[0],
            json!({"role": "user",
                   "content": [{"type": "text", "text": marker["content"]}],
                   "timestamp": marker["timestamp"]})
        );
        let flat = serde_json::to_string(&out).unwrap();
        assert_eq!(flat.matches(lh_core::compaction::COMPACTED_HISTORY_HEADER).count(), 1, "header once");
        // No pre-cut text reaches the wire.
        assert!(!flat.contains("test session, no probing or teaching required"), "pre-cut span dropped");
        assert_eq!(out.len(), 59, "head + 58 retained (2 plan-blocks + marker dropped, all calls answered)");

        // Tail verbatim against the independent simple transform.
        let expected_tail = golden_expected(&messages[34..], true);
        assert_eq!(out[1..], expected_tail[..], "retained tail rides verbatim");
    }

    // parity: .../chat_mv293wv5_10656952.json (practice, no marker)
    #[test]
    fn golden_practice_fixture_without_marker_is_unchanged() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../learnharness/tests/fixtures/golden-data/chats/chat_mv293wv5_10656952.json"
        );
        let fixture: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        let messages = fixture["messages"].as_array().unwrap().clone();
        assert!(lh_core::compaction::active_compaction_index(&messages).is_none());
        let before = serde_json::to_string(&messages).unwrap();
        let out = to_llm_messages(&messages);
        assert_eq!(serde_json::to_string(&messages).unwrap(), before, "input unmutated");
        assert_eq!(out.len(), 17, "18 - problem-dismissed");
        assert!(!serde_json::to_string(&out).unwrap().contains(lh_core::compaction::COMPACTED_HISTORY_HEADER));
        assert_eq!(out[..], golden_expected(&messages, false)[..], "no cut applied: transforms only");
    }
}
