//! Session → markdown, the ONE formatting engine (owner ruling
//! 2026-09-27): `messageMarkdown` and `sessionMarkdown` in both the
//! default (model-facing, side-chat lesson document) rendering and the
//! `learnerRecord` export rendering — recorded thinking, selections,
//! confidence, revealed answers and server-local timestamps, without
//! ids. TS: `src/core/session-markdown.ts` (`MarkdownContext` :41-50,
//! `markdownContext` :52-74, `messageMarkdown` :288-332,
//! `sessionMarkdown` :340-353) with the answer-presentation recovery
//! of `src/core/answer-presentation.ts` (`answeredOptionLetters`,
//! `answerForPresentation`). Spec 03 §3.9 / Appendix A export row.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Datelike, Local, TimeZone, Timelike, Utc};
use serde_json::{Map, Value};

use crate::citations::citations_to_readable_text;
use crate::content_reader::trim_js;
use crate::coverage::{failed_output_call_ids, user_facing_text_of, SEND_TO_USER_TOOL};
use crate::math_delims::repair_math_for_display;
use crate::messages::{problem_input_for_conclude, PRACTICE_CONCLUDE_TOOL, PRACTICE_PROBLEM_TOOL};
use crate::plugin_questions::{
    plugin_problem_by_id, plugin_question_result_matches, read_plugin_problem_snapshot,
    read_plugin_problem_submission, read_plugin_question_answer, read_plugin_question_cancellation,
    read_plugin_question_message_annotation, PluginQuestionAnnotationRead,
    PluginQuestionOccurrence,
};
use crate::question::{
    js_number_string, normalize_options, option_letter_at, parse_question_input_full, ParsedOption,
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
/// `MarkdownContext` (`session-markdown.ts:41-50`). The
/// `learner_record` flag and the `answered_inputs` fold (preceding
/// matching call per clean result, by message index — TS keys the map
/// by the result object itself) are the export-only projection; they
/// stay empty/false for model-facing callers.
#[derive(Debug, Clone)]
pub struct MarkdownContext<'a> {
    pub messages: &'a [Value],
    pub calls: HashMap<String, MarkdownCall>,
    pub failed_output_calls: HashSet<String>,
    pub learner_record: bool,
    /// Message index → the preceding matching call's arguments, for
    /// clean tool results only. TS: `answeredInputs`
    /// (`session-markdown.ts:49,54-74`).
    pub answered_inputs: HashMap<usize, Value>,
}

impl<'a> MarkdownContext<'a> {
    /// Build the default (non-learner-record) context over a message
    /// list. TS: `markdownContext(messages)` (`session-markdown.ts:52-74`).
    pub fn new(messages: &'a [Value]) -> Self {
        Self::new_with_learner_record(messages, false)
    }

    /// Build the context over a message list, folding the learner-record
    /// `answeredInputs` map when `learner_record` is on: walk in order,
    /// and for each clean tool result whose id matches a recorded call
    /// of the same tool name with arguments, bind those arguments —
    /// never a later reuse of the id. TS: `markdownContext`
    /// (`session-markdown.ts:52-74`).
    pub fn new_with_learner_record(messages: &'a [Value], learner_record: bool) -> Self {
        let mut calls: HashMap<String, MarkdownCall> = HashMap::new();
        let mut answered_inputs: HashMap<usize, Value> = HashMap::new();
        for (index, message) in messages.iter().enumerate() {
            if learner_record
                && message.get("role").and_then(Value::as_str) == Some("toolResult")
                && !js_truthy(message.get("isError"))
            {
                if let (Some(tool_call_id), Some(tool_name)) = (
                    message.get("toolCallId").and_then(Value::as_str),
                    message.get("toolName").and_then(Value::as_str),
                ) {
                    if let Some(call) = calls.get(tool_call_id) {
                        if call.name == tool_name {
                            if let Some(args) = call.args.as_ref().filter(|args| !args.is_null()) {
                                answered_inputs.insert(index, args.clone());
                            }
                        }
                    }
                }
            }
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
            learner_record,
            answered_inputs,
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

fn js_index(v: Option<&Value>) -> Option<i64> {
    let n = v.and_then(Value::as_f64)?;
    if n.is_finite() && n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0 {
        Some(n as i64)
    } else {
        None
    }
}

fn js_number(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|n| n.is_finite())
}

/// One rendered body line. TS: `BodyLine = string | { quotedText }`
/// (`session-markdown.ts:82`): plain lines render through the citation
/// expansion; quoted lines are block-quoted line by line, so Markdown
/// inside them (headings, unclosed fences) cannot become a
/// transcript-level block.
#[derive(Debug, Clone, PartialEq)]
enum BodyLine {
    Plain(String),
    Quoted(String),
}

impl BodyLine {
    fn plain(text: String) -> Self {
        BodyLine::Plain(text)
    }
    fn as_str(&self) -> &str {
        match self {
            BodyLine::Plain(s) | BodyLine::Quoted(s) => s,
        }
    }
}

/// Split on `\r\n`, `\r` or `\n` with JS `String.split` semantics
/// (a trailing separator yields a trailing empty line; `""` yields one
/// empty line).
fn split_lines_js(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => {
                lines.push(&text[start..i]);
                i += 1;
                start = i;
            }
            b'\r' => {
                lines.push(&text[start..i]);
                i += 1;
                if i < bytes.len() && bytes[i] == b'\n' {
                    i += 1;
                }
                start = i;
            }
            _ => i += 1,
        }
    }
    lines.push(&text[start..]);
    lines
}

/// Keep learner and reveal Markdown readable but contained: expand
/// citations BEFORE quoting, since that expansion adds newlines.
/// TS: `quotedMarkdown` (`session-markdown.ts:87-89`).
fn quoted_markdown(text: &str) -> String {
    let expanded = citations_to_readable_text(text);
    split_lines_js(&expanded)
        .iter()
        .map(|line| format!("> {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Parse a JS `Date` input (epoch ms number or date string) to an
/// instant. TS: `new Date(value)` (`session-markdown.ts:91-101`):
/// numbers are epoch milliseconds; strings go through `Date.parse`
/// (ISO forms here — the stored shapes). Anything else, non-finite,
/// out-of-range or unparseable is `None` ("time unavailable").
fn parse_instant(value: Option<&Value>) -> Option<DateTime<Utc>> {
    match value {
        Some(Value::Number(n)) => {
            let ms = n.as_f64()?;
            if !ms.is_finite() {
                return None;
            }
            // JS Date truncates fractional milliseconds toward zero.
            DateTime::from_timestamp_millis(ms.trunc() as i64)
        }
        Some(Value::String(s)) => parse_date_string(s),
        _ => None,
    }
}

fn parse_date_string(s: &str) -> Option<DateTime<Utc>> {
    let text = s.trim();
    if text.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(text) {
        return Some(dt.with_timezone(&Utc));
    }
    // ISO shapes without an offset read as local time in JS (`Date`
    // parses them in the process zone, and formatting asks the zone
    // for that instant — the wall time round-trips). A wall time in
    // a DST gap has no instant and reads unavailable; a repeated
    // wall time takes the earlier occurrence, as JS does.
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
    ] {
        if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(text, fmt) {
            return match Local.from_local_datetime(&naive) {
                chrono::LocalResult::Single(dt) => Some(dt.with_timezone(&Utc)),
                chrono::LocalResult::Ambiguous(first, _) => Some(first.with_timezone(&Utc)),
                chrono::LocalResult::None => None,
            };
        }
    }
    if let Ok(date) = chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        // JS reads a date-only ISO string as UTC midnight.
        let naive = date.and_hms_opt(0, 0, 0)?;
        return Some(Utc.from_utc_datetime(&naive));
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(text) {
        return Some(dt.with_timezone(&Utc));
    }
    None
}

/// Format an instant with an explicit UTC offset, server-local shape:
/// `YYYY-MM-DDTHH:MM:SS±HH:MM` — asking the zone for this instant, not
/// today's offset (a session can cross a daylight-saving transition).
/// TS: `formattedTime` (`session-markdown.ts:91-101`).
fn format_instant_with_offset(instant: DateTime<Utc>, offset_seconds: i32) -> String {
    let Some(offset) = chrono::FixedOffset::east_opt(offset_seconds) else {
        return "time unavailable".into();
    };
    let local = offset.from_utc_datetime(&instant.naive_utc());
    let offset_minutes = offset_seconds / 60;
    let sign = if offset_minutes < 0 { "-" } else { "+" };
    let absolute = offset_minutes.abs();
    let year = local.year().to_string();
    let padded_year = format!("{:0>4}", year);
    format!(
        "{}-{:02}-{:02}T{:02}:{:02}:{:02}{}{:02}:{:02}",
        padded_year,
        local.month(),
        local.day(),
        local.hour(),
        local.minute(),
        local.second(),
        sign,
        absolute / 60,
        absolute % 60,
    )
}

/// The instant in the server process's local time zone, with a numeric
/// offset per instant. TS: `formattedTime` (`session-markdown.ts:91-101`).
fn formatted_time(value: Option<&Value>) -> String {
    let Some(instant) = parse_instant(value) else {
        return "time unavailable".into();
    };
    let local = instant.with_timezone(&Local);
    format_instant_with_offset(instant, local.offset().local_minus_utc())
}

fn formatted_time_str(value: &str) -> String {
    formatted_time(Some(&Value::String(value.to_string())))
}

/// The learner's thinking lines. Learner record: reading thinking and
/// the current `thinking` (falling back to the legacy `note` only when
/// `thinking` is nullish) as quoted blocks. Default: the legacy `note`
/// inline. TS: `appendThinking` (`session-markdown.ts:112-122`).
fn append_thinking(body: &mut Vec<BodyLine>, answer: Option<&Value>, learner_record: bool) {
    if learner_record {
        if let Some(reading) = answer
            .and_then(|a| a.get("readingThinking"))
            .and_then(Value::as_str)
            .filter(|t| !trim_js(t).is_empty())
        {
            body.push(BodyLine::plain("**Reading thinking:**".into()));
            body.push(BodyLine::Quoted(reading.to_string()));
        }
        // `answer.thinking ?? answer.note` — a non-string thinking does
        // not fall back to the note; the typeof check then drops both.
        let thinking = answer.and_then(|a| {
            a.get("thinking")
                .filter(|v| !v.is_null())
                .or_else(|| a.get("note"))
        });
        if let Some(text) = thinking
            .and_then(Value::as_str)
            .filter(|t| !trim_js(t).is_empty())
        {
            body.push(BodyLine::plain("**Thinking:**".into()));
            body.push(BodyLine::Quoted(text.to_string()));
        }
    } else if let Some(note) = answer.and_then(|a| a.get("note")).and_then(Value::as_str) {
        if !note.is_empty() {
            body.push(BodyLine::plain(format!("*(his thinking: {note})*")));
        }
    }
}

/// Historical answers could contain strings instead of option records.
/// TS: `answerLabel` (`session-markdown.ts:108-110`).
fn answer_label(answer: &Value) -> String {
    match answer {
        Value::String(s) => s.clone(),
        other => other
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    }
}

/// Saved options that carry a numeric index and a string label. TS:
/// `savedOptions` (`session-markdown.ts:124-126`).
fn saved_options(answer: Option<&Value>) -> Vec<Value> {
    match answer
        .and_then(|a| a.get("options"))
        .and_then(Value::as_array)
    {
        Some(options) => options
            .iter()
            .filter(|option| {
                option.get("index").is_some_and(Value::is_number)
                    && option.get("label").is_some_and(Value::is_string)
            })
            .cloned()
            .collect(),
        None => Vec::new(),
    }
}

/// Heal exactly the top-level fields the display parses heal: a
/// JSON-encoded string in `options`, and a JSON-encoded boolean in
/// `multiSelect`, are decoded when they parse to those shapes. TS:
/// `healEncodedArguments` as applied by the display schemas
/// (`tool-parts.ts`, mirrored in `question.rs`).
fn healed_for_display(input: &Value) -> Value {
    let Some(obj) = input.as_object() else {
        return input.clone();
    };
    let mut obj = obj.clone();
    if let Some(Value::String(s)) = obj.get("options") {
        if let Ok(parsed) = serde_json::from_str::<Value>(s) {
            if parsed.is_array() {
                obj.insert("options".to_string(), parsed);
            }
        }
    }
    if let Some(Value::String(s)) = obj.get("multiSelect") {
        if let Ok(parsed) = serde_json::from_str::<Value>(s) {
            if parsed.is_boolean() {
                obj.insert("multiSelect".to_string(), parsed);
            }
        }
    }
    Value::Object(obj)
}

/// Convert-schema string field: a string passes, a finite number
/// becomes its JS string form. TS: the `Convert` step of the display
/// parses (`tool-parts.ts`), mirrored in `question.rs`.
fn convert_string_field(v: Option<&Value>) -> Option<String> {
    match v {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => n.as_f64().filter(|f| f.is_finite()).map(js_number_string),
        _ => None,
    }
}

/// The cleaned display parse fields the presentation recovery reads:
/// question, the healed options (quiz/ask only), the quiz explanation
/// and the explain committed answer. Validity is the existing
/// `parse_question_input_full` verdict; the extra fields are read back
/// off the healed raw arguments exactly as the TS cleaned parse
/// carries them. TS: `parseQuizInput` / `parseExplainInput` /
/// `parseAskInput` (`tool-parts.ts`), read by
/// `answerForPresentation` (`answer-presentation.ts:37-86`).
struct PresentationSource {
    question: String,
    /// `None` when the source kind carries no `options` key (explain).
    options: Option<Vec<ParsedOption>>,
    explanation: Option<String>,
    committed: Option<String>,
}

fn presentation_source(kind: &str, input: Option<&Value>) -> Option<PresentationSource> {
    let input = input?;
    let tool = match kind {
        "quiz" => "quiz",
        "explain" => "explain",
        "ask" => "ask_user_question",
        _ => return None,
    };
    // Same verdict as TS's parse: unparseable input never recovers.
    parse_question_input_full(tool, Some(input))?;
    let healed = healed_for_display(input);
    let obj = healed.as_object()?;
    let question = convert_string_field(obj.get("question"))?;
    let options = if kind == "explain" {
        None
    } else {
        let items = obj.get("options").and_then(Value::as_array)?;
        let mut parsed = Vec::with_capacity(items.len());
        for item in items {
            let label = convert_string_field(item.get("label"))?;
            parsed.push(ParsedOption {
                label,
                value: convert_string_field(item.get("value")),
                description: convert_string_field(item.get("description")),
            });
        }
        Some(parsed)
    };
    Some(PresentationSource {
        question,
        options,
        explanation: if kind == "quiz" {
            convert_string_field(obj.get("explanation"))
        } else {
            None
        },
        committed: if kind == "explain" {
            convert_string_field(obj.get("correctAnswer"))
        } else {
            None
        },
    })
}

/// Read-only lettering for the export: saved option-order letters win;
/// otherwise letters only when the display indices are sequential and
/// the preceding call parses to the same option count in
/// single-select. TS: `answeredOptionLetters`
/// (`answer-presentation.ts:11-27`).
fn answered_option_letters(
    kind: &str,
    options: &[Value],
    option_order: Option<&Value>,
    dismissed: Option<&Value>,
    input: Option<&Value>,
) -> Vec<(f64, String)> {
    let mut letters: Vec<(f64, String)> = Vec::new();
    if js_truthy(dismissed) || options.is_empty() {
        return letters;
    }
    if js_truthy(option_order) {
        if let Some(order) = option_order.and_then(Value::as_object) {
            for option in options {
                let Some(index) = js_index(option.get("index")) else {
                    continue;
                };
                if index < 1 {
                    continue;
                }
                if let Some(letter) = option_letter_at(index as usize) {
                    if order.contains_key(&letter.to_string()) {
                        letters.push((index as f64, letter.to_string()));
                    }
                }
            }
        }
        return letters;
    }
    if option_letter_at(options.len()).is_none()
        || options
            .iter()
            .enumerate()
            .any(|(i, option)| js_number(option.get("index")) != Some(i as f64 + 1.0))
    {
        return letters;
    }
    let tool = match kind {
        "quiz" => "quiz",
        "ask" => "ask_user_question",
        _ => return letters,
    };
    let Some(source) = parse_question_input_full(tool, input) else {
        return letters;
    };
    if source.multi_select || source.options.len() != options.len() {
        return letters;
    }
    for option in options {
        if let Some(index) = js_index(option.get("index")) {
            if index >= 1 {
                if let Some(letter) = option_letter_at(index as usize) {
                    letters.push((index as f64, letter.to_string()));
                }
            }
        }
    }
    letters
}

/// Recover the public question / explanation / committed answer and
/// the card's option labels from the preceding call, binding only by
/// recorded identities (answer values first, then exact or
/// math-repaired labels, then a single remaining pair). TS:
/// `answerForPresentation` (`answer-presentation.ts:37-86`). The
/// argument is the projected answer object (`{...out, kind, options:
/// saved}`); the returned object carries `questionText`, and for quiz
/// `explanation`, for explain `committed`, plus recovered `options`.
fn answer_for_presentation(answer: &Value, input: Option<&Value>) -> Value {
    if js_truthy(answer.get("dismissed")) {
        return answer.clone();
    }
    let kind = answer.get("kind").and_then(Value::as_str).unwrap_or("");
    let Some(source) = presentation_source(kind, input) else {
        return answer.clone();
    };
    let Some(mut projected) = answer.as_object().cloned() else {
        return answer.clone();
    };
    projected.insert(
        "questionText".into(),
        Value::String(source.question.clone()),
    );
    if kind == "quiz" {
        if let Some(explanation) = &source.explanation {
            projected.insert("explanation".into(), Value::String(explanation.clone()));
        }
    }
    if kind == "explain" {
        if let Some(committed) = &source.committed {
            projected.insert("committed".into(), Value::String(committed.clone()));
        }
    }
    let saved: Vec<Value> = answer
        .get("options")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let Some(source_options) = &source.options else {
        return Value::Object(projected);
    };
    if saved.is_empty() || source_options.is_empty() {
        return Value::Object(projected);
    }
    let original = normalize_options(source_options);
    // Saved position -> original position bindings, built unique-first.
    let mut bindings: HashMap<usize, usize> = HashMap::new();
    let mut used: HashSet<usize> = HashSet::new();
    let bind_unique = |candidates: &[Vec<usize>],
                       bindings: &mut HashMap<usize, usize>,
                       used: &mut HashSet<usize>| {
        for si in 0..saved.len() {
            if bindings.contains_key(&si) {
                continue;
            }
            let possible: Vec<usize> = candidates[si]
                .iter()
                .copied()
                .filter(|oi| !used.contains(oi))
                .collect();
            if possible.len() != 1 {
                continue;
            }
            let oi = possible[0];
            // Two saved rows claiming the same source are ambiguous,
            // even if each row independently has just one candidate.
            let ambiguous = candidates
                .iter()
                .enumerate()
                .any(|(sj, other)| sj != si && !bindings.contains_key(&sj) && other.contains(&oi));
            if ambiguous {
                continue;
            }
            bindings.insert(si, oi);
            used.insert(oi);
        }
    };
    let answers: Vec<Value> = answer
        .get("answers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let by_value: Vec<Vec<usize>> = saved
        .iter()
        .map(|option| {
            let option_index = option.get("index").and_then(Value::as_f64);
            let values: Vec<&Value> = answers
                .iter()
                .filter(|a| {
                    a.is_object()
                        && a.get("index").and_then(Value::as_f64) == option_index
                        && option_index.is_some()
                })
                .filter_map(|a| a.get("value"))
                .collect();
            original
                .iter()
                .enumerate()
                .filter(|(_, o)| values.iter().any(|v| **v == Value::String(o.value.clone())))
                .map(|(oi, _)| oi)
                .collect()
        })
        .collect();
    bind_unique(&by_value, &mut bindings, &mut used);
    let recovered_labels: Vec<String> = original
        .iter()
        .map(|o| repair_math_for_display(&o.label))
        .collect();
    let by_label: Vec<Vec<usize>> = saved
        .iter()
        .map(|option| {
            let label = option.get("label").and_then(Value::as_str).unwrap_or("");
            original
                .iter()
                .enumerate()
                .filter(|(oi, o)| o.label == label || recovered_labels[*oi] == label)
                .map(|(oi, _)| oi)
                .collect()
        })
        .collect();
    bind_unique(&by_label, &mut bindings, &mut used);
    // A bijection with one remaining pair has no ordering ambiguity.
    if saved.len() == original.len() && bindings.len() + 1 == saved.len() {
        if let Some(si) = (0..saved.len()).find(|i| !bindings.contains_key(i)) {
            if let Some(oi) = (0..original.len()).find(|i| !used.contains(i)) {
                bindings.insert(si, oi);
            }
        }
    }
    let projected_options: Vec<Value> = saved
        .iter()
        .enumerate()
        .map(|(si, option)| match bindings.get(&si) {
            Some(oi) => {
                let mut option = option.as_object().cloned().unwrap_or_default();
                option.insert("label".into(), Value::String(original[*oi].label.clone()));
                Value::Object(option)
            }
            None => option.clone(),
        })
        .collect();
    projected.insert("options".into(), Value::Array(projected_options));
    Value::Object(projected)
}

/// The options block: display-order options with letter / chosen /
/// correct marks, plus any selections that bind to no saved row as
/// recorded quoted text. TS: `optionBody` (`session-markdown.ts:134-159`).
fn option_body(
    answer: Option<&Value>,
    kind: &str,
    input: Option<&Value>,
    projected: Option<&Value>,
) -> Vec<BodyLine> {
    let options = saved_options(answer);
    let mut selected: Vec<f64> = Vec::new();
    let mut unbound: Vec<String> = Vec::new();
    let answers: Vec<Value> = answer
        .and_then(|a| a.get("answers"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for choice in &answers {
        let label = answer_label(choice);
        let index = if choice.is_object() {
            choice.get("index").and_then(Value::as_f64)
        } else {
            None
        };
        let by_index = index.and_then(|idx| {
            options
                .iter()
                .find(|option| option.get("index").and_then(Value::as_f64) == Some(idx))
        });
        if let Some(option) = by_index {
            if let Some(idx) = option.get("index").and_then(Value::as_f64) {
                if !selected.contains(&idx) {
                    selected.push(idx);
                }
            }
        } else if !label.is_empty() {
            let matches: Vec<&Value> = options
                .iter()
                .filter(|option| {
                    option.get("label").and_then(Value::as_str) == Some(label.as_str())
                })
                .collect();
            if matches.len() == 1 {
                if let Some(idx) = matches[0].get("index").and_then(Value::as_f64) {
                    if !selected.contains(&idx) {
                        selected.push(idx);
                    }
                }
            } else {
                unbound.push(label);
            }
        }
    }
    let letters = answered_option_letters(
        kind,
        &options,
        answer.and_then(|a| a.get("optionOrder")),
        answer.and_then(|a| a.get("dismissed")),
        input,
    );
    let correct: Vec<f64> = if kind == "quiz" && !js_truthy(answer.and_then(|a| a.get("dismissed")))
    {
        projected
            .and_then(|p| p.get("correctIndices"))
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_f64).collect::<Vec<_>>())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let mut body: Vec<BodyLine> = Vec::new();
    if !options.is_empty() {
        let projected_options: Option<&Vec<Value>> = projected
            .and_then(|p| p.get("options"))
            .and_then(Value::as_array);
        let display_options: &Vec<Value> = projected_options.unwrap_or(&options);
        let lines: Vec<String> = display_options
            .iter()
            .map(|option| {
                let index = option.get("index").and_then(Value::as_f64);
                let letter = index.and_then(|idx| {
                    letters
                        .iter()
                        .find(|(i, _)| *i == idx)
                        .map(|(_, l)| l.clone())
                });
                let raw_label = option
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let label = split_lines_js(raw_label).join("\n  ");
                format!(
                    "- {}{}{}{label}",
                    letter.map(|l| format!("{l}. ")).unwrap_or_default(),
                    if index.is_some_and(|idx| selected.contains(&idx)) {
                        "*(chosen)* "
                    } else {
                        ""
                    },
                    if index.is_some_and(|idx| correct.contains(&idx)) {
                        "*(correct)* "
                    } else {
                        ""
                    },
                )
            })
            .collect();
        body.push(BodyLine::plain("**Options:**".into()));
        body.push(BodyLine::plain(lines.join("\n")));
    }
    if !unbound.is_empty() {
        body.push(BodyLine::plain(
            "**Chosen options (recorded text):**".into(),
        ));
        for text in unbound {
            body.push(BodyLine::Quoted(text));
        }
    }
    body
}

/// The preceding matching call's arguments for a clean result, bound
/// during the context fold. TS: `answeredInputs.get(result)`
/// (`session-markdown.ts:49,201,261`) — identity-keyed, so a result
/// that is not an element of the context's message list (a copy)
/// binds nothing, exactly as a fresh object would in TS.
fn answered_input<'c>(result: &Value, ctx: Option<&'c MarkdownContext>) -> Option<&'c Value> {
    let ctx = ctx?;
    let index = ctx
        .messages
        .iter()
        .position(|message| std::ptr::eq(message, result))?;
    ctx.answered_inputs.get(&index)
}

/// One tool result's learner-visible outcome, rendered as heading +
/// body lines. TS: `toolResultBody` (`session-markdown.ts:162-281`).
fn tool_result_body(result: &Value, ctx: Option<&MarkdownContext>) -> (String, Vec<BodyLine>) {
    let learner_record = ctx.is_some_and(|ctx| ctx.learner_record);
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
            return (
                "Question".into(),
                vec![BodyLine::plain("Question unavailable".into())],
            );
        }
        if cancellation.is_some() {
            return (
                "Question".into(),
                vec![BodyLine::plain(
                    "The question was cancelled without a learner answer.".into(),
                )],
            );
        }
        let answer = plugin_answer.expect("checked above");
        let mut body: Vec<BodyLine> = Vec::new();
        let answer_text = match &answer.answer {
            Value::String(s) => s.clone(),
            other => serde_json::to_string(other).unwrap_or_default(),
        };
        let fields: [(&str, Option<String>); 3] = [
            ("Answer", Some(answer_text)),
            ("Thinking", answer.thinking.clone()),
            ("Reading thinking", answer.reading_thinking.clone()),
        ];
        for (label, text) in fields {
            if let Some(text) = text {
                if learner_record {
                    body.push(BodyLine::plain(format!("**{label}:**")));
                    body.push(BodyLine::Quoted(text));
                } else {
                    body.push(BodyLine::plain(format!("**{label}:** {text}")));
                }
            }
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
        let is_choice = matches!(tool_name, "quiz" | "probe");
        let kind = if is_choice { "quiz" } else { "explain" };
        let input = answered_input(result, ctx);
        // The answered card's projection may recover the public Why /
        // reference answer, question and old display labels from the
        // preceding call. Never derive a key from that call or reveal
        // a skipped/unanswered question. TS (:206-210).
        let has_answer = out.is_some_and(|o| {
            o.get("questionText").is_some_and(Value::is_string)
                && (o.get("answers").is_some_and(Value::is_array)
                    || matches!(o.get("correct"), Some(Value::Bool(_)))
                    || o.get("dontKnow") == Some(&Value::Bool(true))
                    || o.get("text").is_some_and(Value::is_string)
                    || o.get("explanation").is_some_and(Value::is_string)
                    || o.get("committed").is_some_and(Value::is_string))
        });
        // `out.kind === undefined || out.kind === kind` (a null kind fails both).
        let kind_ok = match out.and_then(|o| o.get("kind")) {
            None => true,
            Some(Value::String(s)) => s == kind,
            Some(_) => false,
        };
        let presented: Option<Value> = if learner_record
            && has_answer
            && !js_truthy(out.and_then(|o| o.get("dismissed")))
            && kind_ok
        {
            out.map(|o| {
                let mut projected_answer = o.as_object().cloned().unwrap_or_default();
                projected_answer.insert("kind".into(), Value::String(kind.into()));
                projected_answer.insert("options".into(), Value::Array(saved_options(Some(o))));
                answer_for_presentation(&Value::Object(projected_answer), input)
            })
        } else {
            None
        };
        // `presented?.questionText ?? out?.questionText`
        let question_value: Option<&Value> = presented
            .as_ref()
            .and_then(|p| p.get("questionText"))
            .filter(|v| !v.is_null())
            .or_else(|| out.and_then(|o| o.get("questionText")));
        let question = question_value
            .and_then(Value::as_str)
            .filter(|q| !q.is_empty())
            .unwrap_or("(no question text)");
        let mut body = vec![BodyLine::plain(format!("**Q:** {question}"))];
        if learner_record && is_choice {
            body.extend(option_body(out, "quiz", input, presented.as_ref()));
        }
        let field = |key: &str| out.and_then(|o| o.get(key));
        if field("dismissed") == Some(&Value::Bool(true)) {
            body.push(BodyLine::plain("The learner skipped this check.".into()));
        } else if field("dontKnow") == Some(&Value::Bool(true)) {
            body.push(BodyLine::plain("The learner did not know.".into()));
        } else if field("correct") == Some(&Value::Bool(true)) {
            body.push(BodyLine::plain("The learner answered correctly.".into()));
        } else if field("correct") == Some(&Value::Bool(false)) {
            body.push(BodyLine::plain("The learner answered incorrectly.".into()));
        } else if let Some(text) = field("text")
            .and_then(Value::as_str)
            .filter(|t| !trim_js(t).is_empty())
        {
            let text = format!("The learner answered in his own words: {}", trim_js(text));
            body.push(if learner_record {
                BodyLine::Quoted(text)
            } else {
                BodyLine::plain(text)
            });
        }
        if learner_record
            && is_choice
            && !js_truthy(field("dismissed"))
            && !js_truthy(field("dontKnow"))
        {
            if let Some(confidence) = field("confidence")
                .and_then(Value::as_f64)
                .filter(|n| n.is_finite())
            {
                body.push(BodyLine::plain(format!(
                    "**Confidence:** {}%",
                    js_number_string(confidence)
                )));
            }
        }
        append_thinking(&mut body, out, learner_record);
        if is_choice {
            if let Some(explanation) = presented
                .as_ref()
                .and_then(|p| p.get("explanation"))
                .and_then(Value::as_str)
                .filter(|t| !trim_js(t).is_empty())
            {
                body.push(BodyLine::plain("**Explanation:**".into()));
                body.push(BodyLine::Quoted(explanation.to_string()));
            }
        } else if let Some(committed) = presented
            .as_ref()
            .and_then(|p| p.get("committed"))
            .and_then(Value::as_str)
            .filter(|t| !trim_js(t).is_empty())
        {
            body.push(BodyLine::plain("**The answer:**".into()));
            body.push(BodyLine::Quoted(committed.to_string()));
        }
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
                    vec![BodyLine::plain(
                        snapshot
                            .input
                            .get("statement")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                    )],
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
        return ("Problem".into(), vec![BodyLine::plain(statement)]);
    }
    if let Some(ctx) = ctx.filter(|_| tool_name == PRACTICE_CONCLUDE_TOOL) {
        let args = ctx
            .calls
            .get(tool_call_id)
            .and_then(|call| call.args.as_ref());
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
                vec![BodyLine::plain("The learner skipped this problem.".into())],
            );
        }
        let label = if !outcome.is_empty() {
            format!("**{}.**", outcome_label(&outcome))
        } else {
            "**Concluded.**".to_string()
        };
        let mut body = vec![BodyLine::plain(match &verdict {
            Some(v) => format!("{label} {v}"),
            None => label,
        })];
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
            body.push(BodyLine::plain(format!(
                "> **Model solution**\n>\n> {}",
                solution.replace('\n', "\n> ")
            )));
        }
        return ("Concluded".into(), body);
    }
    if tool_name == "ask_user_question" {
        let question = out
            .and_then(|o| o.get("questionText"))
            .and_then(Value::as_str)
            .filter(|q| !q.is_empty())
            .unwrap_or("(no question text)");
        let mut body = vec![BodyLine::plain(format!("**Q:** {question}"))];
        if learner_record {
            body.extend(option_body(out, "ask", answered_input(result, ctx), None));
            if let Some(text) = out
                .and_then(|o| o.get("text"))
                .and_then(Value::as_str)
                .filter(|t| !trim_js(t).is_empty())
            {
                body.push(BodyLine::Quoted(format!(
                    "The learner answered: {}",
                    trim_js(text)
                )));
            }
            if let Some(other) = out
                .and_then(|o| o.get("other"))
                .and_then(Value::as_str)
                .filter(|t| !trim_js(t).is_empty())
            {
                body.push(BodyLine::plain("**Other:**".into()));
                body.push(BodyLine::Quoted(other.to_string()));
            }
            if out.and_then(|o| o.get("dismissed")) == Some(&Value::Bool(true)) {
                body.push(BodyLine::plain("The learner skipped this question.".into()));
            }
        } else {
            let mut chosen: Vec<String> = Vec::new();
            if let Some(answers) = out.and_then(|o| o.get("answers")).and_then(Value::as_array) {
                for choice in answers {
                    let label = answer_label(choice);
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
                Some(r) => body.push(BodyLine::plain(r)),
                None => {
                    if out.and_then(|o| o.get("dismissed")) == Some(&Value::Bool(true)) {
                        body.push(BodyLine::plain("The learner skipped this question.".into()));
                    }
                }
            }
        }
        append_thinking(&mut body, out, learner_record);
        return ("Question".into(), body);
    }
    (
        "Tool".into(),
        vec![BodyLine::plain(format!("*{tool_name} result delivered*"))],
    )
}

/// ONE message as a markdown block — `None` when the message renders
/// nothing (a failed tool call, a bare marker, an empty text part set).
/// `mid` is the provenance anchor shown when `anchors` is on. TS:
/// `messageMarkdown` (`session-markdown.ts:288-332`). In learner-record
/// mode (via the context) the timestamp anchor follows the id anchor,
/// and learner text/thinking renders block-quoted.
pub fn message_markdown(
    message: &Value,
    mid: &str,
    anchors: bool,
    ctx: Option<&MarkdownContext>,
) -> Option<String> {
    let learner_record = ctx.is_some_and(|ctx| ctx.learner_record);
    let mut anchor = if anchors {
        format!(" · {mid}")
    } else {
        String::new()
    };
    if learner_record {
        anchor.push_str(&format!(" · {}", formatted_time(message.get("timestamp"))));
    }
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
            parts.push(format!("### Learner{anchor}\n\n```json\n{pretty}\n```"));
        }
    } else if learner_record
        && role == "custom"
        && message.get("customType").and_then(Value::as_str) == Some("practice-thinking")
    {
        if let Some(text) = message
            .get("details")
            .and_then(|details| details.get("text"))
            .and_then(Value::as_str)
            .filter(|t| !trim_js(t).is_empty())
        {
            parts.push(format!(
                "### Learner (notes on the problem){anchor}\n\n{}",
                quoted_markdown(text)
            ));
        }
    } else if role == "user" {
        for text in user_facing_text_of(message.get("content"), None) {
            let rendered = if learner_record {
                quoted_markdown(&text)
            } else {
                trim_js(&citations_to_readable_text(&text)).to_string()
            };
            parts.push(format!("### Learner{anchor}\n\n{rendered}"));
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
        let rendered = if learner_record {
            body.iter()
                .map(|line| match line {
                    BodyLine::Plain(text) => citations_to_readable_text(text),
                    BodyLine::Quoted(text) => quoted_markdown(text),
                })
                .collect::<Vec<_>>()
                .join("\n\n")
        } else {
            let joined = body
                .iter()
                .map(BodyLine::as_str)
                .collect::<Vec<_>>()
                .join("\n\n");
            citations_to_readable_text(&joined)
        };
        parts.push(format!("### {heading}{anchor}\n\n{rendered}"));
    }
    // All other custom markers are invisible.
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

/// Options for [`session_markdown`]. TS: the `opts` parameter of
/// `sessionMarkdown` (`session-markdown.ts:340-353`) — `title` mints
/// the `# <title>` header, `anchors` defaults on, `learner_record`
/// opts into the recorded export projection, and `created_at` (with
/// learner record) prints the `**Created:**` line.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionMarkdownOptions {
    pub title: Option<String>,
    pub anchors: Option<bool>,
    pub learner_record: bool,
    pub created_at: Option<String>,
}

/// A whole session (or one extraction batch — same engine, subset of
/// messages) as one markdown document. Blocks render in message
/// order; messages that render nothing are skipped silently. TS:
/// `sessionMarkdown` (`session-markdown.ts:340-353`).
pub fn session_markdown(messages: &[Value], opts: &SessionMarkdownOptions) -> String {
    let mut blocks: Vec<String> = Vec::new();
    if let Some(title) = &opts.title {
        if !title.is_empty() {
            blocks.push(format!("# {title}"));
        }
    }
    if opts.learner_record {
        if let Some(created_at) = &opts.created_at {
            blocks.push(format!("**Created:** {}", formatted_time_str(created_at)));
        }
    }
    let ctx = MarkdownContext::new_with_learner_record(messages, opts.learner_record);
    for message in messages {
        let mid = message.get("id").and_then(Value::as_str).unwrap_or("");
        if let Some(block) =
            message_markdown(message, mid, opts.anchors.unwrap_or(true), Some(&ctx))
        {
            blocks.push(block);
        }
    }
    blocks.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // parity: learnharness/tests/session-markdown.test.ts (fixtures
    // hand-built to the shapes its helpers produce; expectations
    // hand-derived from src/core/session-markdown.ts).

    fn user(id: &str, text: &str) -> Value {
        json!({"id": id, "role": "user", "content": text})
    }

    fn teacher(id: &str, text: &str) -> Value {
        json!({
            "id": id, "role": "assistant",
            "content": [{"type": "text", "text": text}],
            "api": "openai-completions", "provider": "openrouter", "model": "test",
            "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
            "stopReason": "stop"
        })
    }

    fn result(id: &str, call_id: &str, tool: &str, details: Value) -> Value {
        result_inner(id, call_id, tool, details, false)
    }

    fn result_inner(id: &str, call_id: &str, tool: &str, details: Value, is_error: bool) -> Value {
        json!({
            "id": id, "role": "toolResult", "toolCallId": call_id, "toolName": tool,
            "content": [{"type": "text", "text": "ok"}],
            "details": details, "isError": is_error
        })
    }

    fn call_msg(id: &str, call_id: &str, name: &str, args: Value) -> Value {
        json!({
            "id": id, "role": "assistant",
            "content": [{"type": "toolCall", "id": call_id, "name": name, "arguments": args}],
            "api": "openai-completions", "provider": "openrouter", "model": "test",
            "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
            "stopReason": "toolUse"
        })
    }

    fn export(messages: &[Value]) -> String {
        session_markdown(
            messages,
            &SessionMarkdownOptions {
                anchors: Some(false),
                learner_record: true,
                ..Default::default()
            },
        )
    }

    fn plain(messages: &[Value]) -> String {
        session_markdown(
            messages,
            &SessionMarkdownOptions {
                anchors: Some(false),
                ..Default::default()
            },
        )
    }

    #[test]
    fn speaker_blocks_with_and_without_anchors() {
        assert_eq!(
            message_markdown(&user("u1", "teach me the chain rule"), "u1", true, None).as_deref(),
            Some("### Learner · u1\n\nteach me the chain rule")
        );
        assert_eq!(
            message_markdown(&user("u1", "hello"), "u1", false, None).as_deref(),
            Some("### Learner\n\nhello")
        );
        assert_eq!(
            message_markdown(
                &teacher("a1", "The derivative measures change."),
                "a1",
                true,
                None
            )
            .as_deref(),
            Some("### Teacher · a1\n\nThe derivative measures change.")
        );
    }

    #[test]
    fn default_quiz_explain_probe_recall_ask_and_tool_lines() {
        let md = message_markdown(
            &result(
                "r1",
                "q1",
                "quiz",
                json!({"questionText": "What is a derivative?", "correct": false, "dontKnow": false, "note": "mixed up signs"}),
            ),
            "r1",
            true,
            None,
        )
        .unwrap();
        assert_eq!(
            md,
            "### Quiz · r1\n\n**Q:** What is a derivative?\n\nThe learner answered incorrectly.\n\n*(his thinking: mixed up signs)*"
        );

        let md = message_markdown(
            &result(
                "r1",
                "e1",
                "explain",
                json!({"questionText": "Why does Mercury stay near the Sun?", "text": "it never strays far"}),
            ),
            "r1",
            true,
            None,
        )
        .unwrap();
        assert!(md.starts_with("### Recall check · r1"), "{md}");
        assert!(
            md.contains("The learner answered in his own words: it never strays far"),
            "{md}"
        );

        let probe = message_markdown(
            &result("r1", "p1", "probe", json!({"questionText": "What is a derivative?", "correct": true, "dontKnow": false})),
            "r1",
            true,
            None,
        )
        .unwrap();
        assert!(probe.starts_with("### Probe · r1"), "{probe}");
        let recall = message_markdown(
            &result(
                "r2",
                "rr1",
                "recall",
                json!({"questionText": "Why does Mercury stay near the Sun?", "text": "it never strays far"}),
            ),
            "r2",
            true,
            None,
        )
        .unwrap();
        assert!(recall.starts_with("### Recall · r2"), "{recall}");

        let chosen = message_markdown(
            &result(
                "r1",
                "a1",
                "ask_user_question",
                json!({"questionText": "Which way?", "answers": ["second"], "other": "also the third"}),
            ),
            "r1",
            true,
            None,
        )
        .unwrap();
        assert!(chosen.starts_with("### Question · r1"), "{chosen}");
        assert!(
            chosen.contains("The learner chose: second, also the third"),
            "{chosen}"
        );

        let recorded = message_markdown(
            &result(
                "r3",
                "a3",
                "ask_user_question",
                json!({
                    "questionText": "Which way?",
                    "answers": [{"label": "second", "value": "b", "index": 2}, {"label": "third", "value": "c", "index": 3}],
                    "other": "also the fourth"
                }),
            ),
            "r3",
            true,
            None,
        )
        .unwrap();
        assert!(
            recorded.contains("The learner chose: second, third, also the fourth"),
            "{recorded}"
        );
        assert!(!recorded.contains("object Object"), "{recorded}");

        let free = message_markdown(
            &result(
                "r2",
                "a2",
                "ask_user_question",
                json!({"questionText": "Why?", "text": "because"}),
            ),
            "r2",
            true,
            None,
        )
        .unwrap();
        assert!(free.contains("The learner answered: because"), "{free}");

        // Malformed option labels are not stringified.
        let md = message_markdown(
            &result(
                "r1",
                "a1",
                "ask_user_question",
                json!({
                    "questionText": "Which way?",
                    "answers": [null, {}, {"label": {}}, {"label": 42}, {"label": "first", "value": "a", "index": 1}]
                }),
            ),
            "r1",
            true,
            None,
        )
        .unwrap();
        assert!(md.contains("The learner chose: first"), "{md}");
        assert!(!md.contains("object Object"), "{md}");

        assert_eq!(
            message_markdown(
                &result("r1", "j1", "research", json!({"brief": "long"})),
                "r1",
                true,
                None
            )
            .as_deref(),
            Some("### Tool · r1\n\n*research result delivered*")
        );
        assert_eq!(
            message_markdown(
                &result_inner("r2", "j2", "research", json!({}), true),
                "r2",
                true,
                None
            ),
            None,
            "a failed call is retry context"
        );
        assert_eq!(message_markdown(&user("u3", "   "), "u3", true, None), None);
    }

    #[test]
    fn session_title_order_and_skipping() {
        let messages = vec![user("u1", "go"), teacher("a1", "First."), user("u2", "  ")];
        let md = session_markdown(
            &messages,
            &SessionMarkdownOptions {
                title: Some("My session".into()),
                ..Default::default()
            },
        );
        assert_eq!(
            md,
            "# My session\n\n### Learner · u1\n\ngo\n\n### Teacher · a1\n\nFirst."
        );
        assert_eq!(
            session_markdown(&messages[..1], &SessionMarkdownOptions::default()),
            "### Learner · u1\n\ngo"
        );
    }

    #[test]
    fn practice_join_default() {
        let messages = vec![
            call_msg(
                "a1",
                "call-p1",
                "problem",
                json!({
                    "statement": "Push the prior through the learning transition.",
                    "mode": "recall", "target": [],
                    "modelSolution": "Two phases, in forced order."
                }),
            ),
            result("r1", "call-p1", "problem", Value::Null),
        ];
        let md = session_markdown(&messages, &SessionMarkdownOptions::default());
        assert!(md.contains("### Problem"), "{md}");
        assert!(
            md.contains("Push the prior through the learning transition."),
            "{md}"
        );
        assert!(!md.contains("Two phases"), "{md}");

        let messages = vec![
            call_msg(
                "a1",
                "call-p1",
                "problem",
                json!({"statement": "Compute P(knows | correct).", "modelSolution": "Bayes, twice over."}),
            ),
            result("r1", "call-p1", "problem", Value::Null),
            call_msg(
                "a2",
                "call-c1",
                "conclude",
                json!({"outcome": "solvedWithHints", "verdict": "Right answer, one nudge."}),
            ),
            result("r2", "call-c1", "conclude", Value::Null),
        ];
        let md = plain(&messages);
        assert_eq!(
            md,
            "### Problem\n\nCompute P(knows | correct).\n\n### Concluded\n\n**Solved with hints.** Right answer, one nudge.\n\n> **Model solution**\n>\n> Bayes, twice over."
        );

        let messages = vec![
            call_msg(
                "a1",
                "call-p1",
                "problem",
                json!({"statement": "Derive the posterior.", "modelSolution": "The answer."}),
            ),
            result("r1", "call-p1", "problem", Value::Null),
            call_msg("a2", "call-c1", "conclude", json!({"outcome": "dismissed"})),
            result("r2", "call-c1", "conclude", Value::Null),
        ];
        let md = plain(&messages);
        assert!(md.contains("The learner skipped this problem."), "{md}");
        assert!(!md.contains("The answer."), "{md}");
        assert!(md.contains("### Problem"), "{md}");

        let messages = vec![
            call_msg(
                "a1",
                "call-p1",
                "problem",
                json!({"statement": "Never acked."}),
            ),
            result_inner("r1", "call-p1", "problem", Value::Null, true),
        ];
        let md = plain(&messages);
        assert!(!md.contains("### Problem"), "{md}");
        assert!(!md.contains("Never acked."), "{md}");
    }

    #[test]
    fn learner_thinking_fallback_all_question_tools() {
        for tool in ["quiz", "probe", "explain", "recall", "ask_user_question"] {
            let messages = vec![
                result(
                    "r1",
                    "q1",
                    tool,
                    json!({"questionText": "Q?", "thinking": "current thought", "note": "obsolete thought"}),
                ),
                result(
                    "r2",
                    "q2",
                    tool,
                    json!({"questionText": "Q2?", "note": "legacy thought"}),
                ),
            ];
            let md = export(&messages);
            assert!(
                md.contains("**Thinking:**\n\n> current thought"),
                "{tool}: {md}"
            );
            assert!(
                md.contains("**Thinking:**\n\n> legacy thought"),
                "{tool}: {md}"
            );
            assert!(!md.contains("obsolete thought"), "{tool}: {md}");
        }
    }

    #[test]
    fn learner_reading_thinking_distinct_including_skipped_and_dont_know() {
        let messages = vec![
            result(
                "r1",
                "q1",
                "quiz",
                json!({"questionText": "Q?", "dontKnow": true, "correct": false, "readingThinking": "while reading", "thinking": "not sure"}),
            ),
            result(
                "r2",
                "q2",
                "explain",
                json!({"questionText": "Why?", "dismissed": true, "readingThinking": "before skipping", "thinking": "drafted thought"}),
            ),
        ];
        let md = export(&messages);
        assert!(md.contains("The learner did not know."), "{md}");
        assert!(!md.contains("answered incorrectly"), "{md}");
        assert!(!md.contains("Confidence"), "{md}");
        assert!(
            md.contains("**Reading thinking:**\n\n> while reading"),
            "{md}"
        );
        assert!(md.contains("**Thinking:**\n\n> not sure"), "{md}");
        assert!(md.contains("The learner skipped this check."), "{md}");
        assert!(
            md.contains("**Reading thinking:**\n\n> before skipping"),
            "{md}"
        );
        assert!(md.contains("**Thinking:**\n\n> drafted thought"), "{md}");
    }

    #[test]
    fn learner_confidence_including_zero() {
        let mut messages: Vec<Value> = Vec::new();
        for (i, confidence) in [Some(0), Some(50), Some(100), None].into_iter().enumerate() {
            let mut details = json!({"questionText": "Q?", "correct": false});
            if let Some(c) = confidence {
                details["confidence"] = json!(c);
            }
            messages.push(result(&format!("r{i}"), "q", "quiz", details));
        }
        messages.push(result(
            "p",
            "q",
            "probe",
            json!({"questionText": "Probe?", "correct": true, "confidence": 90}),
        ));
        let md = export(&messages);
        for expected in [
            "**Confidence:** 0%",
            "**Confidence:** 50%",
            "**Confidence:** 100%",
            "**Confidence:** 90%",
        ] {
            assert!(md.contains(expected), "{md}");
        }
        assert_eq!(md.matches("**Confidence:**").count(), 4, "{md}");
    }

    #[test]
    fn learner_options_display_order_letters_and_unbound() {
        // Shuffled display order with saved letters; the chosen row is
        // bound by saved index, never by its private recorded value.
        let md = export(&[result(
            "r1",
            "q1",
            "quiz",
            json!({
                "questionText": "What falls faster?",
                "options": [{"index": 1, "label": "Neither"}, {"index": 2, "label": "Heavy object"}, {"index": 3, "label": "Light object"}],
                "optionOrder": {"A": 3, "B": 1, "C": 2},
                "answers": [{"index": 2, "label": "Heavy object", "value": "private-value"}],
                "correct": false
            }),
        )]);
        assert!(
            md.contains("- A. Neither\n- B. *(chosen)* Heavy object\n- C. Light object"),
            "{md}"
        );
        assert!(!md.contains("private-value"), "{md}");

        // Unlettered multi-select probe + legacy selections.
        let md = export(&[
            result(
                "r1",
                "p1",
                "probe",
                json!({
                    "questionText": "Which?",
                    "options": [{"index": 1, "label": "First"}, {"index": 2, "label": "Second"}, {"index": 3, "label": "Third"}],
                    "answers": [{"index": 1, "label": "First"}, {"index": 3, "label": "Third"}],
                    "correct": true
                }),
            ),
            result(
                "r2",
                "p2",
                "quiz",
                json!({
                    "questionText": "Old?",
                    "options": [{"index": 1, "label": "Old first"}, {"index": 2, "label": "Old second"}],
                    "answers": ["Old second"]
                }),
            ),
            result(
                "r3",
                "p3",
                "quiz",
                json!({"questionText": "Older?", "answers": ["No snapshot", {"label": "Another choice"}]}),
            ),
        ]);
        assert!(
            md.contains("- *(chosen)* First\n- Second\n- *(chosen)* Third"),
            "{md}"
        );
        assert!(md.contains("- Old first\n- *(chosen)* Old second"), "{md}");
        assert!(
            md.contains("**Chosen options (recorded text):**\n\n> No snapshot\n\n> Another choice"),
            "{md}"
        );
        assert!(!md.contains("- A. "), "{md}");

        // Ambiguous legacy labels bind nothing; don't-know shows letters but no choice.
        let md = export(&[
            result(
                "r1",
                "q1",
                "quiz",
                json!({
                    "questionText": "Which?",
                    "options": [{"index": 1, "label": "Same"}, {"index": 2, "label": "Same"}],
                    "answers": ["Same"]
                }),
            ),
            result(
                "r2",
                "q2",
                "quiz",
                json!({
                    "questionText": "Unknown?",
                    "options": [{"index": 1, "label": "One"}, {"index": 2, "label": "Two"}],
                    "optionOrder": {"A": 2, "B": 1},
                    "answers": [], "dontKnow": true, "correct": false
                }),
            ),
        ]);
        assert!(md.contains("- Same\n- Same"), "{md}");
        assert!(
            md.contains("**Chosen options (recorded text):**\n\n> Same"),
            "{md}"
        );
        assert!(md.contains("- A. One\n- B. Two"), "{md}");
        assert!(md.contains("The learner did not know."), "{md}");
        assert!(!md.contains("*(chosen)*"), "{md}");
        assert!(!md.contains("Confidence"), "{md}");
    }

    #[test]
    fn learner_ask_choices_other_and_free_text() {
        let md = export(&[
            result(
                "r1",
                "q1",
                "ask_user_question",
                json!({"questionText": "Which?", "answers": [{"label": "First", "value": "a", "index": 1}, "Second"], "other": "Something else"}),
            ),
            result(
                "r2",
                "q2",
                "recall",
                json!({"questionText": "Why?", "text": "In my own words"}),
            ),
            result(
                "r3",
                "q3",
                "ask_user_question",
                json!({"questionText": "Explain?", "text": "My answer"}),
            ),
        ]);
        assert!(
            md.contains("**Chosen options (recorded text):**\n\n> First\n\n> Second"),
            "{md}"
        );
        assert!(md.contains("**Other:**\n\n> Something else"), "{md}");
        assert!(
            md.contains("> The learner answered in his own words: In my own words"),
            "{md}"
        );
        assert!(md.contains("> The learner answered: My answer"), "{md}");
    }

    fn ask_call(multi: bool) -> Value {
        let mut args = json!({
            "question": "Which?",
            "options": [{"label": "Same", "value": "first"}, {"label": "Same", "value": "second"}, {"label": "A, B", "value": "third"}]
        });
        if multi {
            args["multiSelect"] = json!(true);
        }
        call_msg("a1", "ask1", "ask_user_question", args)
    }

    #[test]
    fn learner_ask_preceding_call_distinguishes_duplicates() {
        let options = json!([{"index": 1, "label": "Same"}, {"index": 2, "label": "Same"}, {"index": 3, "label": "A, B"}]);

        let duplicate = vec![
            ask_call(false),
            result(
                "r1",
                "ask1",
                "ask_user_question",
                json!({"kind": "ask", "questionText": "Which?", "options": options, "answers": [{"index": 2, "label": "Same", "value": "second"}]}),
            ),
        ];
        assert!(
            export(&duplicate).contains("- A. Same\n- B. *(chosen)* Same\n- C. A, B"),
            "{}",
            export(&duplicate)
        );
        assert_eq!(
            plain(&duplicate),
            "### Question\n\n**Q:** Which?\n\nThe learner chose: Same"
        );

        let other = vec![
            ask_call(false),
            result(
                "r1",
                "ask1",
                "ask_user_question",
                json!({"kind": "ask", "questionText": "Which?", "options": options, "answers": [], "other": "A, B"}),
            ),
        ];
        let md = export(&other);
        assert!(
            md.contains("- A. Same\n- B. Same\n- C. A, B\n\n**Other:**\n\n> A, B"),
            "{md}"
        );
        assert!(!md.contains("*(chosen)*"), "{md}");

        let multi = vec![
            ask_call(true),
            result(
                "r1",
                "ask1",
                "ask_user_question",
                json!({
                    "kind": "ask", "questionText": "Which?", "options": options,
                    "answers": [{"index": 1, "label": "Same", "value": "first"}, {"index": 3, "label": "A, B", "value": "third"}],
                    "other": "A"
                }),
            ),
        ];
        assert!(
            export(&multi)
                .contains("- *(chosen)* Same\n- Same\n- *(chosen)* A, B\n\n**Other:**\n\n> A"),
            "{}",
            export(&multi)
        );
        assert_eq!(
            plain(&multi),
            "### Question\n\n**Q:** Which?\n\nThe learner chose: Same, A, B, A"
        );
    }

    #[test]
    fn learner_letters_infer_from_preceding_matching_call_never_later_reuse() {
        let args = json!({
            "question": "Which planet?",
            "options": [{"label": "Mercury", "value": "m"}, {"label": "Venus", "value": "v"}, {"label": "Earth", "value": "e"}],
            "correctAnswer": "v", "explanation": "Why."
        });
        let answer = result(
            "r1",
            "q2",
            "quiz",
            json!({
                "kind": "quiz", "questionText": "Which planet?",
                "options": [{"index": 1, "label": "Mercury"}, {"index": 2, "label": "Venus"}, {"index": 3, "label": "Earth"}],
                "answers": [{"index": 2, "label": "Venus", "value": "v"}],
                "correct": true, "dontKnow": false
            }),
        );
        let single = call_msg("a1", "q2", "quiz", args.clone());
        let mut multi_args = args.clone();
        multi_args["multiSelect"] = json!("true");
        let multi = call_msg("a2", "q2", "quiz", multi_args);
        let lines = "- A. Mercury\n- B. *(chosen)* Venus\n- C. Earth";
        assert!(export(&[single.clone(), answer.clone(), multi.clone()]).contains(lines));
        assert!(!export(&[multi.clone(), answer.clone(), single.clone()]).contains("- A. "));
        assert!(!export(&[answer.clone(), single.clone()]).contains("- A. "));
        let wrong = call_msg("wrong", "q2", "other_tool", args);
        assert!(!export(&[wrong, answer, single]).contains("- A. "));
    }

    #[test]
    fn learner_correct_indices_and_explanation_reveal() {
        for (tool, heading) in [("quiz", "Quiz"), ("probe", "Probe")] {
            let call = call_msg(
                "a1",
                "q2",
                tool,
                json!({
                    "question": "Which planets?",
                    "options": [{"label": "Mercury", "value": "m"}, {"label": "Venus", "value": "v"}, {"label": "Earth", "value": "e"}],
                    "correctAnswer": ["v", "e"], "multiSelect": true,
                    "explanation": "The displayed explanation."
                }),
            );
            let answer = result(
                "r1",
                "q2",
                tool,
                json!({
                    "kind": "quiz", "questionText": "Which planets?",
                    "options": [{"index": 1, "label": "Mercury"}, {"index": 2, "label": "Venus"}, {"index": 3, "label": "Earth"}],
                    "answers": [{"index": 1, "label": "Mercury", "value": "m"}, {"index": 2, "label": "Venus", "value": "v"}],
                    "correct": false, "correctIndices": [2, 3],
                    "explanation": "Old snapshot explanation."
                }),
            );
            let pair = vec![call.clone(), answer.clone()];
            let md = export(&pair);
            assert!(
                md.contains(
                    "- *(chosen)* Mercury\n- *(chosen)* *(correct)* Venus\n- *(correct)* Earth"
                ),
                "{tool}: {md}"
            );
            assert!(
                md.contains("**Explanation:**\n\n> The displayed explanation."),
                "{tool}: {md}"
            );
            assert!(!md.contains("Old snapshot explanation"), "{tool}: {md}");
            assert_eq!(
                plain(&pair),
                format!(
                    "### {heading}\n\n**Q:** Which planets?\n\nThe learner answered incorrectly."
                )
            );
            // No preceding call: the saved explanation stands.
            assert!(export(std::slice::from_ref(&answer)).contains("Old snapshot explanation."));

            // Don't-know: correct marks remain, no chosen/confidence.
            let unknown = result(
                "r1",
                "q2",
                tool,
                json!({
                    "kind": "quiz", "questionText": "Which planets?",
                    "options": [{"index": 1, "label": "Mercury"}, {"index": 2, "label": "Venus"}, {"index": 3, "label": "Earth"}],
                    "answers": [], "dontKnow": true, "correct": false, "correctIndices": [2, 3]
                }),
            );
            let md = export(&[call.clone(), unknown]);
            assert!(md.contains("The learner did not know"), "{md}");
            assert!(md.contains("*(correct)* Venus"), "{md}");
            assert!(md.contains("The displayed explanation."), "{md}");
            assert!(!md.contains("*(chosen)*"), "{md}");
            assert!(!md.contains("Confidence"), "{md}");

            // Missing historical correctIndices: the card cannot mark a
            // key even with a valid call, but the Why still recovers.
            let old = result(
                "r1",
                "q2",
                tool,
                json!({
                    "kind": "quiz", "questionText": "Which planets?",
                    "options": [{"index": 1, "label": "Mercury"}, {"index": 2, "label": "Venus"}, {"index": 3, "label": "Earth"}],
                    "answers": [{"index": 2, "label": "Venus", "value": "v"}],
                    "correct": false
                }),
            );
            let md = export(&[call.clone(), old]);
            assert!(!md.contains("*(correct)*"), "{md}");
            assert!(md.contains("The displayed explanation."), "{md}");
        }
    }

    #[test]
    fn learner_committed_answer_reveal_for_explain_and_recall() {
        for tool in ["explain", "recall"] {
            let call = call_msg(
                "a1",
                "ref",
                tool,
                json!({"question": "Why?", "correctAnswer": "The reference answer, with reasoning."}),
            );
            let answer = result(
                "r1",
                "ref",
                tool,
                json!({"kind": "explain", "questionText": "Why?", "text": "My answer", "committed": "Historical reference."}),
            );
            let md = export(&[call.clone(), answer.clone()]);
            assert!(
                md.contains("**The answer:**\n\n> The reference answer, with reasoning."),
                "{tool}: {md}"
            );
            assert!(!md.contains("Historical reference"), "{tool}: {md}");
            assert!(
                export(std::slice::from_ref(&answer))
                    .contains("**The answer:**\n\n> Historical reference."),
                "{tool}"
            );
            let default = plain(&[call.clone(), answer.clone()]);
            assert!(!default.contains("reference answer"), "{tool}: {default}");
            assert!(
                !default.contains("Historical reference"),
                "{tool}: {default}"
            );
            assert!(
                !export(std::slice::from_ref(&call)).contains("reference answer"),
                "{tool}"
            );
            let dismissed = result(
                "r2",
                "ref",
                tool,
                json!({"kind": "explain", "questionText": "Why?", "dismissed": true, "committed": "Historical reference."}),
            );
            assert!(
                !export(&[call, dismissed]).contains("reference answer"),
                "{tool}"
            );
        }
    }

    #[test]
    fn learner_never_reveals_for_skipped_open_or_ask() {
        let call = call_msg(
            "a1",
            "q1",
            "quiz",
            json!({
                "question": "Which?",
                "options": [{"label": "First", "value": "a"}, {"label": "Second", "value": "b"}],
                "correctAnswer": "a", "explanation": "Hidden explanation"
            }),
        );
        assert!(!export(std::slice::from_ref(&call)).contains("Hidden explanation"));
        assert!(!export(std::slice::from_ref(&call)).contains("*(correct)*"));
        for details in [Value::Null, json!({}), json!({"questionText": "Which?"})] {
            let md = export(&[call.clone(), result("ack", "q1", "quiz", details)]);
            assert!(!md.contains("Hidden explanation"), "{md}");
            assert!(!md.contains("*(correct)*"), "{md}");
        }
        let skipped = result(
            "r1",
            "q1",
            "quiz",
            json!({
                "kind": "quiz", "questionText": "Which?", "dismissed": true,
                "options": [{"index": 1, "label": "First"}],
                "correctIndices": [1], "explanation": "Hidden snapshot", "answers": []
            }),
        );
        let md = export(&[call.clone(), skipped]);
        assert!(md.contains("The learner skipped this check"), "{md}");
        assert!(!md.contains("Hidden"), "{md}");
        assert!(!md.contains("*(correct)*"), "{md}");

        let errored = result_inner(
            "r1",
            "q1",
            "quiz",
            json!({"questionText": "Which?", "correctIndices": [1], "explanation": "Hidden snapshot"}),
            true,
        );
        assert!(!export(&[call, errored]).contains("Hidden"));

        let ask = result(
            "r1",
            "a1",
            "ask_user_question",
            json!({"questionText": "Which?", "options": [{"index": 1, "label": "First"}], "correctIndices": [1], "explanation": "Hidden explanation"}),
        );
        let md = export(&[ask]);
        assert!(!md.contains("Hidden explanation"), "{md}");
        assert!(!md.contains("*(correct)*"), "{md}");
    }

    #[test]
    fn learner_multiline_option_label_marks_inside_the_row() {
        let label = "**Formula**\n\n```\nx = 1";
        let md = export(&[result(
            "r1",
            "q1",
            "quiz",
            json!({
                "questionText": "Which?",
                "options": [{"index": 1, "label": label}, {"index": 2, "label": "Next option"}],
                "optionOrder": {"A": 1, "B": 2},
                "answers": [{"index": 1, "label": label}],
                "correct": true
            }),
        )]);
        assert!(
            md.contains("- A. *(chosen)* **Formula**\n  \n  ```\n  x = 1\n- B. Next option"),
            "{md}"
        );
        assert_eq!(
            md.lines().filter(|line| line.starts_with("### ")).count(),
            1,
            "{md}"
        );
    }

    #[test]
    fn learner_practice_thinking_and_containment() {
        let model = json!({
            "id": "a1", "role": "assistant",
            "content": [
                {"type": "thinking", "thinking": "private reasoning"},
                {"type": "text", "text": "Visible teaching"}
            ]
        });
        let note = |id: &str, text: &str| {
            json!({
                "id": id, "role": "custom", "customType": "practice-thinking",
                "content": "private model-facing marker",
                "details": {"text": text}
            })
        };
        let messages = vec![
            model,
            note("n1", "my working"),
            note("n2", "my revision"),
            result_inner(
                "r",
                "failed",
                "quiz",
                json!({"thinking": "failed call output"}),
                true,
            ),
        ];
        let md = export(&messages);
        let visible = md.find("Visible teaching").unwrap();
        let notes = md.find("### Learner (notes on the problem)").unwrap();
        let working = md.find("my working").unwrap();
        let revision = md.find("my revision").unwrap();
        assert!(
            visible < notes && notes < working && working < revision,
            "{md}"
        );
        for leaked in [
            "private model-facing marker",
            "private reasoning",
            "failed call output",
        ] {
            assert!(!md.contains(leaked), "{md}");
        }
        // Default rendering hides practice thinking entirely.
        assert!(!plain(&messages).contains("my working"));

        // Learner Markdown (headings, unclosed fences) stays quoted.
        let messages = vec![
            user("u1", "### Not a speaker heading\n\n```js\nconst x = 1;"),
            result(
                "r1",
                "q1",
                "recall",
                json!({"questionText": "Why?", "text": "### My answer", "thinking": "```\nunfinished code", "readingThinking": "# My reading notes"}),
            ),
            note("n9", "~~~\nmy working"),
            teacher("a1", "Next explanation."),
        ];
        let md = export(&messages);
        assert_eq!(
            md.lines().filter(|line| line.starts_with("### ")).count(),
            4,
            "{md}"
        );
        assert!(md.contains("> ### Not a speaker heading"), "{md}");
        assert!(md.contains("const x = 1;"), "{md}");
        assert!(md.contains("unfinished code"), "{md}");
        assert!(md.contains("my working"), "{md}");
        assert!(md.contains("Next explanation"), "{md}");
    }

    #[test]
    fn timestamps_server_local_with_per_instant_offset() {
        // Pure formatting: the same local clock across a DST fall-back,
        // two different offsets (Europe/Helsinki 2026-10-25).
        let before = parse_instant(Some(&json!("2026-10-25T00:30:00.912Z"))).unwrap();
        let after = parse_instant(Some(&json!("2026-10-25T01:30:00.912Z"))).unwrap();
        assert_eq!(
            format_instant_with_offset(before, 3 * 3600),
            "2026-10-25T03:30:00+03:00"
        );
        assert_eq!(
            format_instant_with_offset(after, 2 * 3600),
            "2026-10-25T03:30:00+02:00"
        );

        assert_eq!(formatted_time(None), "time unavailable");
        assert_eq!(
            formatted_time(Some(&json!("not a date"))),
            "time unavailable"
        );
        assert_eq!(formatted_time(Some(&json!(""))), "time unavailable");

        // The process-local seam: pin the zone like the oracle tests do.
        std::env::set_var("TZ", "Europe/Helsinki");
        assert_eq!(
            formatted_time(Some(&json!("2026-10-25T00:30:00.912Z"))),
            "2026-10-25T03:30:00+03:00"
        );
        assert_eq!(
            formatted_time(Some(&json!("2026-10-25T01:30:00.912Z"))),
            "2026-10-25T03:30:00+02:00"
        );
        assert_eq!(
            formatted_time(Some(&json!("2026-12-08T08:30:01.234+01:00"))),
            "2026-12-08T09:30:01+02:00"
        );

        let me = json!({"id": "u1", "role": "user", "content": "hello", "timestamp": "2026-12-08T08:30:01.234+01:00"});
        let md = session_markdown(
            &[me],
            &SessionMarkdownOptions {
                title: Some("Learning".into()),
                anchors: Some(false),
                learner_record: true,
                created_at: Some("2026-12-08T08:00:00+01:00".into()),
            },
        );
        assert!(
            md.starts_with("# Learning\n\n**Created:** 2026-12-08T09:00:00+02:00\n\n"),
            "{md}"
        );
        assert!(
            md.contains("### Learner · 2026-12-08T09:30:01+02:00"),
            "{md}"
        );

        let old = user("u1", "hello");
        assert!(export(&[old]).contains("### Learner · time unavailable"));
    }

    #[test]
    fn non_export_output_preserved_byte_for_byte() {
        let messages = vec![
            call_msg(
                "a1",
                "p1",
                "problem",
                json!({"statement": "Find x.", "modelSolution": "x = 2."}),
            ),
            result("r1", "p1", "problem", Value::Null),
            json!({
                "id": "n1", "role": "custom", "customType": "practice-thinking",
                "content": "Your thinking", "details": {"text": "my working"}
            }),
            call_msg(
                "a2",
                "c1",
                "conclude",
                json!({"outcome": "solved", "verdict": "Right."}),
            ),
            result("r2", "c1", "conclude", Value::Null),
        ];
        assert_eq!(
            plain(&messages),
            "### Problem\n\nFind x.\n\n### Concluded\n\n**Solved.** Right.\n\n> **Model solution**\n>\n> x = 2."
        );
        let quiz = result(
            "r",
            "q",
            "quiz",
            json!({"questionText": "Q?", "correct": true, "thinking": "new", "note": "old", "confidence": 70, "readingThinking": "before"}),
        );
        assert_eq!(
            session_markdown(&[quiz], &SessionMarkdownOptions::default()),
            "### Quiz · r\n\n**Q:** Q?\n\nThe learner answered correctly.\n\n*(his thinking: old)*"
        );
    }

    #[test]
    fn citations_expand_before_quoting() {
        let link = "[Tutor quote](lh-citation://v1/c/m?text=x%20y&start=0&end=3&prefix=&suffix=&comment=why)";
        let text = format!("see {link}");
        assert_eq!(
            message_markdown(&user("u1", &text), "u1", true, None).as_deref(),
            Some("### Learner · u1\n\nsee \n\n> Tutor quote:\n> x y\n\nComment: why")
        );
        let messages = vec![
            user("u1", &text),
            result(
                "r1",
                "q1",
                "quiz",
                json!({"questionText": "Q?", "thinking": link}),
            ),
        ];
        let md = export(&messages);
        assert!(md.contains("> > Tutor quote:\n> > x y"), "{md}");
        assert!(md.contains("> Comment: why"), "{md}");
        assert!(!md.contains("lh-citation:"), "{md}");
    }

    fn plugin_pose() -> Value {
        json!({
            "id": "pose", "role": "assistant", "stopReason": "toolUse",
            "content": [{"type": "toolCall", "id": "call", "name": "custom_code", "arguments": {"question": "RAW-NOT-CANONICAL"}}],
            "lhQuestions": {"0": {
                "protocolVersion": 2, "requiresGrading": true, "pluginId": "fixture",
                "typeId": "code", "label": "Code", "variant": "teach", "questionId": "question",
                "contractVersion": 1,
                "occurrence": {"messageId": "pose", "contentIndex": 0, "toolCallId": "call", "toolName": "custom_code"},
                "input": {"type": "check", "nodeId": "node", "question": "Write a value.", "payload": {"private": "PRIVATE-PAYLOAD"}},
                "questionSchema": {"type": "object", "properties": {"private": {"type": "string"}}},
                "answerSchema": {"anyOf": [{"type": "string"}, {"type": "number"}, {"type": "boolean"}, {"type": "null"}, {"type": "array", "items": {"type": "string"}}]},
                "showThinking": true, "requiresAnswerRefinement": false
            }}
        })
    }

    fn plugin_answer(occurrence_message: &str, answer: &str) -> Value {
        json!({
            "id": "answer", "role": "toolResult", "toolName": "custom_code", "toolCallId": "call",
            "content": [{"type": "text", "text": "ok"}], "isError": false,
            "lhQuestionOccurrence": {"messageId": occurrence_message, "contentIndex": 0, "toolCallId": "call", "toolName": "custom_code"},
            "details": {
                "kind": "plugin-question", "questionId": "question", "pluginId": "fixture",
                "typeId": "code", "contractVersion": 1, "answer": answer,
                "grading": {"result": "accepted"},
                "thinking": "  my thinking\n", "readingThinking": "  before reveal\n",
                "answeredAt": "2026-11-08T00:00:00.000Z"
            }
        })
    }

    #[test]
    fn plugin_question_export_bound_only() {
        // parity: learnharness/tests/plugin-question-projection.test.ts:215-243
        let code = "```ts\n  const x = false;\n\treturn x;\n```\n";
        let pair = vec![plugin_pose(), plugin_answer("pose", code)];
        let default_md = plain(&pair);
        assert!(
            default_md.contains("### Question\n\nWrite a value."),
            "{default_md}"
        );
        assert!(default_md.contains(code), "{default_md}");
        assert!(
            default_md.contains("**Thinking:**   my thinking\n"),
            "{default_md}"
        );
        assert!(
            default_md.contains("**Reading thinking:**   before reveal\n"),
            "{default_md}"
        );
        assert!(!default_md.contains("PRIVATE-PAYLOAD"), "{default_md}");
        assert!(!default_md.contains("RAW-NOT-CANONICAL"), "{default_md}");

        let md = export(&pair);
        assert!(
            md.contains("**Answer:**\n\n> ```ts\n>   const x = false;\n> \treturn x;\n> ```"),
            "{md}"
        );
        assert!(md.contains("**Thinking:**\n\n>   my thinking\n"), "{md}");
        assert!(
            md.contains("**Reading thinking:**\n\n>   before reveal\n"),
            "{md}"
        );
        assert!(!md.contains("PRIVATE-PAYLOAD"), "{md}");

        // A stale occurrence binds nothing in either rendering.
        let stale = vec![plugin_pose(), plugin_answer("missing", "STALE-ANSWER")];
        assert!(!export(&stale).contains("STALE-ANSWER"));
        assert!(!plain(&stale).contains("STALE-ANSWER"));
    }

    /// Golden learner-record snapshot, hand-derived from
    /// `session-markdown.ts` for this synthetic record (no timestamps
    /// on the fixture messages, so each anchor reads
    /// `time unavailable` in any zone).
    #[test]
    fn golden_learner_record_export_snapshot() {
        let messages = vec![
            user("u1", "teach me joins"),
            teacher("a1", "A join combines rows."),
            call_msg(
                "a2",
                "q1",
                "quiz",
                json!({
                    "question": "Which planet?",
                    "options": [{"label": "Mercury", "value": "m"}, {"label": "Venus", "value": "v"}, {"label": "Earth", "value": "e"}],
                    "correctAnswer": "v", "explanation": "Venus is hottest."
                }),
            ),
            result(
                "r1",
                "q1",
                "quiz",
                json!({
                    "kind": "quiz", "questionText": "Which planet?",
                    "options": [{"index": 1, "label": "Mercury"}, {"index": 2, "label": "Venus"}, {"index": 3, "label": "Earth"}],
                    "answers": [{"index": 2, "label": "Venus", "value": "v"}],
                    "correct": false, "correctIndices": [2],
                    "confidence": 50,
                    "readingThinking": "while reading",
                    "thinking": "current thought", "note": "obsolete thought"
                }),
            ),
            json!({
                "id": "n1", "role": "custom", "customType": "practice-thinking",
                "content": "Your thinking", "details": {"text": "my working"}
            }),
        ];
        let md = session_markdown(
            &messages,
            &SessionMarkdownOptions {
                title: Some("Learning record".into()),
                anchors: Some(false),
                learner_record: true,
                ..Default::default()
            },
        );
        let expected = "\
# Learning record

### Learner · time unavailable

> teach me joins

### Teacher · time unavailable

A join combines rows.

### Quiz · time unavailable

**Q:** Which planet?

**Options:**

- A. Mercury
- B. *(chosen)* *(correct)* Venus
- C. Earth

The learner answered incorrectly.

**Confidence:** 50%

**Reading thinking:**

> while reading

**Thinking:**

> current thought

**Explanation:**

> Venus is hottest.

### Learner (notes on the problem) · time unavailable

> my working";
        assert_eq!(md, expected);

        // The same record in the default rendering keeps the legacy
        // shapes only (note, own-words line, no options/confidence/
        // reveal, practice thinking invisible).
        assert_eq!(
            plain(&messages),
            "### Learner\n\nteach me joins\n\n### Teacher\n\nA join combines rows.\n\n### Quiz\n\n**Q:** Which planet?\n\nThe learner answered incorrectly.\n\n*(his thinking: obsolete thought)*"
        );
    }
}
