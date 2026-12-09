//! Session → markdown, the subset the side-chat lesson document calls:
//! `messageMarkdown` for concluded practice problems (and the tool-result
//! bodies it can reach in the default, non-learner-record rendering).
//! TS: `src/core/session-markdown.ts` (`messageMarkdown` :288-332,
//! `toolResultBody` :162-281, `markdownContext` :52-74). The
//! `learnerRecord` export rendering (quoted thinking, timestamps,
//! answer presentation recovery) is not ported — no consumer here uses
//! it. Spec 03 §5.1 (side-chat delegated default Q7).

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use crate::citations::citations_to_readable_text;
use crate::content_reader::trim_js;
use crate::coverage::{failed_output_call_ids, user_facing_text_of, SEND_TO_USER_TOOL};
use crate::messages::{problem_input_for_conclude, PRACTICE_CONCLUDE_TOOL, PRACTICE_PROBLEM_TOOL};
use crate::plugin_questions::{
    plugin_problem_by_id, plugin_question_result_matches, read_plugin_problem_snapshot,
    read_plugin_problem_submission, read_plugin_question_answer,
    read_plugin_question_cancellation, read_plugin_question_message_annotation,
    PluginQuestionAnnotationRead, PluginQuestionOccurrence,
};

/// One recorded tool call for the practice joins. TS: the `calls` map
/// values in `MarkdownContext` (`session-markdown.ts:41-50`).
#[derive(Debug, Clone, PartialEq)]
pub struct MarkdownCall {
    pub name: String,
    pub args: Option<Value>,
}

/// The practice join context: every recorded call by id (last reuse
/// wins), the failed-output set, and the messages themselves. TS:
/// `MarkdownContext` (`session-markdown.ts:41-50`) in its default
/// (non-learner-record) form.
#[derive(Debug, Clone)]
pub struct MarkdownContext<'a> {
    pub messages: &'a [Value],
    pub calls: HashMap<String, MarkdownCall>,
    pub failed_output_calls: HashSet<String>,
}

impl<'a> MarkdownContext<'a> {
    /// Build the context over a message list. TS: `markdownContext`
    /// (`session-markdown.ts:52-74`); the learner-record `answeredInputs`
    /// fold is omitted (no default-rendering consumer reads it).
    pub fn new(messages: &'a [Value]) -> Self {
        let mut calls: HashMap<String, MarkdownCall> = HashMap::new();
        for message in messages {
            if message.get("role").and_then(Value::as_str) != Some("assistant") {
                continue;
            }
            let Some(content) = message.get("content").and_then(Value::as_array) else {
                continue;
            };
            for block in content {
                if block.get("type").and_then(Value::as_str) != Some("toolCall") {
                    continue;
                }
                if let Some(id) = block.get("id").and_then(Value::as_str) {
                    calls.insert(
                        id.to_string(),
                        MarkdownCall {
                            name: block
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            args: block.get("arguments").cloned(),
                        },
                    );
                }
            }
        }
        Self {
            messages,
            calls,
            failed_output_calls: failed_output_call_ids(messages),
        }
    }
}

/// solvedWithHints → "Solved with hints". TS: `outcomeLabel`
/// (`session-markdown.ts:77-80`).
fn outcome_label(outcome: &str) -> String {
    let mut spaced = String::with_capacity(outcome.len() + 4);
    let mut prev: Option<char> = None;
    for c in outcome.chars() {
        if let Some(p) = prev {
            if p.is_ascii_lowercase() && c.is_ascii_uppercase() {
                spaced.push(' ');
                spaced.push(c.to_ascii_lowercase());
                prev = Some(c.to_ascii_lowercase());
                continue;
            }
        }
        spaced.push(c);
        prev = Some(c);
    }
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => spaced,
    }
}

fn js_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(_) => true,
    }
}

/// The learner's legacy `note` in the default rendering (the
/// renamed `thinking` channel renders only in the learner record).
/// TS: `appendThinking`'s non-learnerRecord arm (`session-markdown.ts:112-122`).
fn append_thinking(body: &mut Vec<String>, answer: Option<&Value>) {
    if let Some(note) = answer.and_then(|a| a.get("note")).and_then(Value::as_str) {
        if !note.is_empty() {
            body.push(format!("*(his thinking: {note})*"));
        }
    }
}

/// One tool result's learner-visible outcome, rendered as heading +
/// body lines, default (non-learner-record) rendering only. TS:
/// `toolResultBody` (`session-markdown.ts:162-281`).
fn tool_result_body(result: &Value, ctx: Option<&MarkdownContext>) -> (String, Vec<String>) {
    let details = result.get("details").cloned().unwrap_or(Value::Null);
    let tool_name = result.get("toolName").and_then(Value::as_str).unwrap_or("");
    let plugin_answer = read_plugin_question_answer(&details, None);
    let cancellation = read_plugin_question_cancellation(&details, None);
    if plugin_answer.is_some() || cancellation.is_some() {
        let bound = ctx.is_some_and(|ctx| {
            ctx.messages.iter().any(|message| {
                if message.get("role").and_then(Value::as_str) != Some("assistant") {
                    return false;
                }
                let Some(content) = message.get("content").and_then(Value::as_array) else {
                    return false;
                };
                content.iter().enumerate().any(|(content_index, block)| {
                    if block.get("type").and_then(Value::as_str) != Some("toolCall") {
                        return false;
                    }
                    let annotation =
                        read_plugin_question_message_annotation(message, content_index);
                    if matches!(annotation, PluginQuestionAnnotationRead::Absent) {
                        return false;
                    }
                    let occurrence = PluginQuestionOccurrence {
                        message_id: message
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        content_index,
                        tool_call_id: block
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        tool_name: block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                    };
                    plugin_question_result_matches(result, &occurrence, &annotation)
                })
            })
        });
        if !bound {
            return ("Question".into(), vec!["Question unavailable".into()]);
        }
        if cancellation.is_some() {
            return (
                "Question".into(),
                vec!["The question was cancelled without a learner answer.".into()],
            );
        }
        let answer = plugin_answer.expect("checked above");
        let mut body = Vec::new();
        let answer_text = match &answer.answer {
            Value::String(s) => s.clone(),
            other => serde_json::to_string(other).unwrap_or_default(),
        };
        body.push(format!("**Answer:** {answer_text}"));
        if let Some(text) = &answer.thinking {
            body.push(format!("**Thinking:** {text}"));
        }
        if let Some(text) = &answer.reading_thinking {
            body.push(format!("**Reading thinking:** {text}"));
        }
        return ("Learner answer".into(), body);
    }
    let out = if details.is_object() {
        Some(&details)
    } else {
        None
    };
    if matches!(tool_name, "quiz" | "probe" | "explain" | "recall") {
        let heading = match tool_name {
            "quiz" => "Quiz",
            "probe" => "Probe",
            "recall" => "Recall",
            _ => "Recall check",
        };
        let question = out
            .and_then(|o| o.get("questionText"))
            .and_then(Value::as_str)
            .filter(|q| !q.is_empty())
            .unwrap_or("(no question text)");
        let mut body = vec![format!("**Q:** {question}")];
        let field = |key: &str| out.and_then(|o| o.get(key)).cloned();
        if field("dismissed") == Some(Value::Bool(true)) {
            body.push("The learner skipped this check.".into());
        } else if field("dontKnow") == Some(Value::Bool(true)) {
            body.push("The learner did not know.".into());
        } else if field("correct") == Some(Value::Bool(true)) {
            body.push("The learner answered correctly.".into());
        } else if field("correct") == Some(Value::Bool(false)) {
            body.push("The learner answered incorrectly.".into());
        } else if let Some(text) = field("text")
            .and_then(|t| t.as_str().map(str::to_string))
            .filter(|t| !trim_js(t).is_empty())
        {
            body.push(format!(
                "The learner answered in his own words: {}",
                trim_js(&text)
            ));
        }
        append_thinking(&mut body, out);
        return (heading.into(), body);
    }

    if let Some(snapshot) = details
        .get("pluginProblem")
        .and_then(read_plugin_problem_snapshot)
    {
        if let Some(ctx) = ctx {
            if plugin_problem_by_id(ctx.messages, &snapshot.problem_id).is_some() {
                return (
                    "Problem".into(),
                    vec![snapshot
                        .input
                        .get("statement")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string()],
                );
            }
        }
    }
    let tool_call_id = result
        .get("toolCallId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if let Some(ctx) = ctx.filter(|_| tool_name == PRACTICE_PROBLEM_TOOL) {
        let statement = ctx
            .calls
            .get(tool_call_id)
            .and_then(|call| call.args.as_ref())
            .and_then(|args| args.get("statement"))
            .and_then(Value::as_str)
            .filter(|s| !trim_js(s).is_empty())
            .map(|s| trim_js(s).to_string())
            .unwrap_or_else(|| "(no statement)".to_string());
        return ("Problem".into(), vec![statement]);
    }
    if let Some(ctx) = ctx.filter(|_| tool_name == PRACTICE_CONCLUDE_TOOL) {
        let args = ctx.calls.get(tool_call_id).and_then(|call| call.args.as_ref());
        let outcome = args
            .and_then(|a| a.get("outcome"))
            .and_then(Value::as_str)
            .filter(|s| !trim_js(s).is_empty())
            .map(|s| trim_js(s).to_string())
            .unwrap_or_default();
        let verdict = args
            .and_then(|a| a.get("verdict"))
            .and_then(Value::as_str)
            .filter(|s| !trim_js(s).is_empty())
            .map(|s| trim_js(s).to_string());
        if outcome == "dismissed" {
            return (
                "Concluded".into(),
                vec!["The learner skipped this problem.".into()],
            );
        }
        let label = if !outcome.is_empty() {
            format!("**{}.**", outcome_label(&outcome))
        } else {
            "**Concluded.**".to_string()
        };
        let mut body = vec![match &verdict {
            Some(v) => format!("{label} {v}"),
            None => label,
        }];
        // The reveal: the solution committed at pose time — the newest
        // cleanly-posed problem before this conclude.
        let solution = problem_input_for_conclude(ctx.messages, tool_call_id)
            .and_then(|input| {
                input
                    .get("modelSolution")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .filter(|s| !trim_js(s).is_empty())
            .map(|s| trim_js(&s).to_string());
        if let Some(solution) = solution {
            body.push(format!(
                "> **Model solution**\n>\n> {}",
                solution.replace('\n', "\n> ")
            ));
        }
        return ("Concluded".into(), body);
    }
    if tool_name == "ask_user_question" {
        let question = out
            .and_then(|o| o.get("questionText"))
            .and_then(Value::as_str)
            .filter(|q| !q.is_empty())
            .unwrap_or("(no question text)");
        let mut body = vec![format!("**Q:** {question}")];
        let mut chosen: Vec<String> = Vec::new();
        if let Some(answers) = out.and_then(|o| o.get("answers")).and_then(Value::as_array) {
            for choice in answers {
                let label = match choice {
                    Value::String(s) => s.clone(),
                    other => other
                        .get("label")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                };
                if !label.is_empty() {
                    chosen.push(label);
                }
            }
        }
        if let Some(other) = out
            .and_then(|o| o.get("other"))
            .and_then(Value::as_str)
            .filter(|t| !trim_js(t).is_empty())
        {
            chosen.push(trim_js(other).to_string());
        }
        let response = if let Some(text) = out
            .and_then(|o| o.get("text"))
            .and_then(Value::as_str)
            .filter(|t| !trim_js(t).is_empty())
        {
            Some(format!("The learner answered: {}", trim_js(text)))
        } else if !chosen.is_empty() {
            Some(format!("The learner chose: {}", chosen.join(", ")))
        } else {
            None
        };
        match response {
            Some(r) => body.push(r),
            None => {
                if out.and_then(|o| o.get("dismissed")) == Some(&Value::Bool(true)) {
                    body.push("The learner skipped this question.".into());
                }
            }
        }
        append_thinking(&mut body, out);
        return ("Question".into(), body);
    }
    (
        "Tool".into(),
        vec![format!("*{tool_name} result delivered*")],
    )
}

/// ONE message as a markdown block — `None` when the message renders
/// nothing (a failed tool call, a bare marker, an empty text part set).
/// `mid` is the provenance anchor shown when `anchors` is on. TS:
/// `messageMarkdown` (`session-markdown.ts:288-332`), default rendering.
pub fn message_markdown(
    message: &Value,
    mid: &str,
    anchors: bool,
    ctx: Option<&MarkdownContext>,
) -> Option<String> {
    let anchor = if anchors {
        format!(" · {mid}")
    } else {
        String::new()
    };
    let role = message.get("role").and_then(Value::as_str).unwrap_or("");
    let mut parts: Vec<String> = Vec::new();
    if role == "custom"
        && message.get("customType").and_then(Value::as_str) == Some("plugin-problem-submission")
    {
        let details = message.get("details").cloned().unwrap_or(Value::Null);
        if let Some(submitted) = read_plugin_problem_submission(&details) {
            let mut obj = Map::new();
            obj.insert("submission".into(), submitted.submission.clone());
            obj.insert("thinking".into(), Value::String(submitted.thinking.clone()));
            if let Some(processing) = details.get("processing") {
                obj.insert("processing".into(), processing.clone());
            }
            let pretty = serde_json::to_string_pretty(&Value::Object(obj)).unwrap_or_default();
            parts.push(format!(
                "### Learner{anchor}\n\n```json\n{pretty}\n```"
            ));
        }
    } else if role == "user" {
        for text in user_facing_text_of(message.get("content"), None) {
            parts.push(format!(
                "### Learner{anchor}\n\n{}",
                trim_js(&citations_to_readable_text(&text))
            ));
        }
    } else if role == "assistant" {
        let owned;
        let failed = match ctx {
            Some(ctx) => &ctx.failed_output_calls,
            None => {
                owned = failed_output_call_ids(std::slice::from_ref(message));
                &owned
            }
        };
        for text in user_facing_text_of(message.get("content"), Some(failed)) {
            parts.push(format!("### Teacher{anchor}\n\n{}", trim_js(&text)));
        }
        if let Some(content) = message.get("content").and_then(Value::as_array) {
            for (content_index, block) in content.iter().enumerate() {
                if block.get("type").and_then(Value::as_str) != Some("toolCall") {
                    continue;
                }
                if let PluginQuestionAnnotationRead::Posed { snapshot } =
                    read_plugin_question_message_annotation(message, content_index)
                {
                    parts.push(format!(
                        "### Question{anchor}\n\n{}",
                        snapshot
                            .input
                            .get("question")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                    ));
                }
            }
        }
    } else if role == "toolResult" {
        if js_truthy(message.get("isError"))
            || message.get("toolName").and_then(Value::as_str) == Some(SEND_TO_USER_TOOL)
        {
            return None; // retry context or output ack, not learning evidence
        }
        let (heading, body) = tool_result_body(message, ctx);
        let rendered = citations_to_readable_text(&body.join("\n\n"));
        parts.push(format!("### {heading}{anchor}\n\n{rendered}"));
    }
    // All other custom markers are invisible.
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}
