//! Learner answers to question tools. TS: `src/core/question-core.ts`,
//! plus the display-validity parse `parseQuestionInput`
//! (`src/core/tool-parts.ts:126-133`) the native scans consume.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// What the learner submits for a question. Indices are the 1-based
/// `OptionView::index` values.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionAnswer {
    pub selected: Vec<usize>,
    /// Free text: the recall answer, or "Other" for ask_user_question.
    pub text: Option<String>,
    pub thinking: Option<String>,
    /// Thinking while reading the teaching prose, a separate channel
    /// from `thinking`; check answers only. TS
    /// `AnswerRequest.readingThinking` (`src/core/question-core.ts:496`),
    /// carried by `buildAnswer` (:757). Serializes like the sibling
    /// `Option` fields above (no skip); absent on the wire reads as
    /// `None` via the serde default, so pre-carrier payloads still parse.
    #[serde(default)]
    pub reading_thinking: Option<String>,
    /// 0..=100, graded choice questions only.
    pub confidence: Option<u8>,
    pub dont_know: bool,
    /// Skipped without answering.
    pub dismissed: bool,
}

// ─── display parse validity (TS `parseQuestionInput`) ─────────────────────
//
// TS runs heal → TypeBox Convert → Check → Clean, then the cross-field
// refinements (`quizInputProblems` / `askOptionProblems` /
// `explainInputProblems`, question-core.ts). The native scans only need
// the verdict (`undefined` or not), so this port reduces Convert/Clean to
// the field coercions that can change the verdict and documents them:
// heal decodes a JSON-encoded string for the array (`options`) and
// boolean (`multiSelect`) fields only (argument-heal.ts — string fields
// are never healed); Convert turns a JSON number into its JS string form
// (`correctAnswer: 17` → `"17"`, tool-parts.ts:46-47). Unknown keys pass
// Check and are stripped by Clean without affecting validity; required
// keys must be present and correctly typed after conversion.

/// The other half of TypeBox `Value.Convert` for these schemas: a JSON
/// number becomes its JS `String()` form. Strings pass through.
fn convert_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => {
            let f = n.as_f64()?;
            if !f.is_finite() {
                return None;
            }
            Some(js_number_string(f))
        }
        _ => None,
    }
}

/// JS `String(number)` for the magnitudes stored tool arguments carry
/// (exponent forms above 1e21 diverge from Rust's `{}` output).
pub(crate) fn js_number_string(f: f64) -> String {
    if f == f.trunc() && f.abs() < 1e21 {
        format!("{}", f as i64)
    } else {
        format!("{f}")
    }
}

/// JS `String(value)` as `coerceCorrectAnswer` applies it to parsed
/// array entries (`String(v)` in tool-parts' refinement chain).
fn js_string_loose(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.as_f64().map(js_number_string).unwrap_or_default(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Array(items) => items
            .iter()
            .map(js_string_loose)
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// Heal exactly the top-level fields TS heals for the display schemas:
/// string-encoded arrays (`options`) and booleans (`multiSelect`) are
/// JSON-parsed and kept when the parsed value has the expected shape.
fn healed(input: &Value, array_fields: &[&str], bool_fields: &[&str]) -> Value {
    let Some(obj) = input.as_object() else {
        return input.clone();
    };
    let mut obj = obj.clone();
    for key in array_fields {
        if let Some(Value::String(s)) = obj.get(*key) {
            if let Ok(parsed) = serde_json::from_str::<Value>(s) {
                if parsed.is_array() {
                    obj.insert((*key).to_string(), parsed);
                }
            }
        }
    }
    for key in bool_fields {
        if let Some(Value::String(s)) = obj.get(*key) {
            if let Ok(parsed) = serde_json::from_str::<Value>(s) {
                if parsed.is_boolean() {
                    obj.insert((*key).to_string(), parsed);
                }
            }
        }
    }
    Value::Object(obj)
}

fn required_string(obj: &Map<String, Value>, key: &str) -> Option<String> {
    convert_string(obj.get(key)?)
}

/// An optional string field: `Some(None)` absent, `Some(Some(_))`
/// present-and-converted, `None` present but unconvertible (Check fails).
fn optional_string(obj: &Map<String, Value>, key: &str) -> Option<Option<String>> {
    match obj.get(key) {
        None => Some(None),
        Some(v) => convert_string(v).map(Some),
    }
}

fn optional_bool(obj: &Map<String, Value>, key: &str) -> Option<bool> {
    match obj.get(key) {
        None => Some(false),
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => None,
    }
}

/// One option after Convert + Check, before display normalization:
/// `value`/`description` stay absent (`None`) when the call omitted them,
/// exactly as the TS cleaned parse carries them. TS: `QuizOption` fields
/// in `src/core/question-core.ts:27-31`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedOption {
    pub label: String,
    pub value: Option<String>,
    pub description: Option<String>,
}

fn display_options(v: &Value, allow_description: bool) -> Option<Vec<ParsedOption>> {
    let items = v.as_array()?;
    if items.len() < 2 {
        return None; // minItems: 2 (quizInputBase / askInputSchema)
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let obj = item.as_object()?;
        let label = required_string(obj, "label")?;
        let value = optional_string(obj, "value")?;
        // Quiz options carry no `description` (Value.Clean strips it);
        // ask options keep it.
        let description = if allow_description {
            optional_string(obj, "description")?
        } else {
            None
        };
        out.push(ParsedOption {
            label,
            value,
            description,
        });
    }
    Some(out)
}

/// TS `optionProblems` verdict + resolved keys (question-core.ts:87-105):
/// trimmed labels non-empty, resolved values (`value?.trim() || label`)
/// distinct. Keys accumulate even for a flagged option.
fn option_keys(opts: &[ParsedOption]) -> (Vec<String>, bool) {
    let mut keys: Vec<String> = Vec::new();
    let mut problems = false;
    for opt in opts {
        let label = opt.label.trim();
        if label.is_empty() {
            problems = true;
        }
        let key = opt
            .value
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or(label)
            .to_string();
        if keys.contains(&key) {
            problems = true;
        }
        keys.push(key);
    }
    (keys, problems)
}

/// TS `stripModelValueDebris` (value-debris.ts:24-26): strip surrounding
/// runs of whitespace, colons, quotes, backticks (and periods).
fn strip_model_value_debris(value: &str) -> String {
    value
        .trim_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '.' | '"' | '\'' | '`'))
        .to_string()
}

/// TS `coerceCorrectAnswer` (question-core.ts:669-690) over converted
/// entries: exact trimmed key wins, else debris-stripped copy; a
/// bracketed string tries JSON first.
fn coerce_correct_answer(ca: &CorrectAnswer, keys: &[String]) -> Vec<String> {
    let clean = |v: &str| -> String {
        let trimmed = v.trim();
        if keys.iter().any(|k| k == trimmed) {
            trimmed.to_string()
        } else {
            strip_model_value_debris(v)
        }
    };
    match ca {
        CorrectAnswer::List(items) => items.iter().map(|v| clean(v)).collect(),
        CorrectAnswer::Text(s) => {
            let trimmed = s.trim();
            if keys.iter().any(|k| k == trimmed) {
                return vec![trimmed.to_string()];
            }
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(trimmed) {
                    return items.iter().map(|v| clean(&js_string_loose(v))).collect();
                }
            }
            vec![clean(s)]
        }
    }
}

enum CorrectAnswer {
    Text(String),
    List(Vec<String>),
}

fn display_correct_answer(v: &Value) -> Option<CorrectAnswer> {
    match v {
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(convert_string(item)?);
            }
            Some(CorrectAnswer::List(out))
        }
        _ => convert_string(v).map(CorrectAnswer::Text),
    }
}

/// The cleaned display parse of a question call. TS: the `QuizToolInput`
/// / `AskToolInput` / `ExplainToolInput` values `parseQuestionInput`
/// returns (`src/core/tool-parts.ts:80-133`) — only the fields the
/// side-chat lesson document reads are retained: the converted question
/// text, the cleaned options, and the healed `multiSelect` verdict
/// (an encoded `"true"` reads as `true`, exactly as the dock sees it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedQuestion {
    pub question: String,
    pub options: Vec<ParsedOption>,
    pub multi_select: bool,
}

fn quiz_parsed(input: &Value) -> Option<ParsedQuestion> {
    // quizDisplayInputSchema: quizInputBase + optional string `type`.
    let healed = healed(input, &["options"], &["multiSelect"]);
    let obj = healed.as_object()?;
    let question = required_string(obj, "question")?;
    if required_string(obj, "explanation").is_none()
        || optional_string(obj, "details").is_none()
        || optional_string(obj, "type").is_none()
    {
        return None;
    }
    let multi_select = optional_bool(obj, "multiSelect")?;
    let options = display_options(obj.get("options")?, false)?;
    let ca = display_correct_answer(obj.get("correctAnswer")?)?;
    // quizInputProblems: option sanity + gradeable correctAnswer.
    let (keys, problems) = option_keys(&options);
    if problems {
        return None;
    }
    let entries = coerce_correct_answer(&ca, &keys);
    let mut unique: Vec<&String> = Vec::new();
    for e in &entries {
        if !unique.contains(&e) {
            unique.push(e);
        }
    }
    if unique.is_empty() || unique.iter().any(|e| e.is_empty()) {
        return None; // "correctAnswer is required"
    }
    if unique.iter().any(|e| !keys.contains(*e)) {
        return None;
    }
    if unique.len() > 1 && !multi_select {
        return None;
    }
    Some(ParsedQuestion {
        question,
        options,
        multi_select,
    })
}

fn ask_parsed(input: &Value) -> Option<ParsedQuestion> {
    // askInputSchema + askOptionProblems on `options ?? []`.
    let healed = healed(input, &["options"], &["multiSelect"]);
    let obj = healed.as_object()?;
    let question = required_string(obj, "question")?;
    let _ = optional_string(obj, "details")?;
    let multi_select = optional_bool(obj, "multiSelect")?;
    let options = match obj.get("options") {
        None => Vec::new(),
        Some(v) => display_options(v, true)?,
    };
    if option_keys(&options).1 {
        return None;
    }
    Some(ParsedQuestion {
        question,
        options,
        multi_select,
    })
}

fn explain_parsed(input: &Value) -> Option<ParsedQuestion> {
    // explainDisplayInputSchema + explainInputProblems (trimmed
    // correctAnswer non-empty). No healable fields in this schema.
    let obj = input.as_object()?;
    let question = required_string(obj, "question")?;
    if optional_string(obj, "details").is_none() || optional_string(obj, "type").is_none() {
        return None;
    }
    let ca = required_string(obj, "correctAnswer")?;
    if ca.trim().is_empty() {
        return None;
    }
    Some(ParsedQuestion {
        question,
        options: Vec::new(),
        multi_select: false,
    })
}

/// The full display parse of TS `parseQuestionInput`
/// (`src/core/tool-parts.ts:126-133`): `Some` iff the TS parse returns a
/// value, carrying the cleaned fields the lesson document and the
/// answered-letter fold read. The native scans keep the raw recorded
/// arguments (`QuestionCall.input`), exactly as TS does. A
/// missing/non-object input never parses.
pub fn parse_question_input_full(tool: &str, input: Option<&Value>) -> Option<ParsedQuestion> {
    let input = input?;
    match tool {
        "quiz" | "probe" => quiz_parsed(input),
        "explain" | "recall" => explain_parsed(input),
        "ask_user_question" => ask_parsed(input),
        _ => None,
    }
}

/// The display-validity verdict of TS `parseQuestionInput`
/// (`src/core/tool-parts.ts:126-133`): `true` iff the TS parse returns a
/// value. The cleaned value itself is not retained — the native scans
/// keep the raw recorded arguments (`QuestionCall.input`), exactly as TS
/// does. A missing/non-object input never parses.
pub fn parse_question_input(tool: &str, input: Option<&Value>) -> bool {
    parse_question_input_full(tool, input).is_some()
}

// ─── display options: deterministic shuffle + letters ─────────────────────
//
// TS: `normalizeOptions` / `seededRandom` / `shuffleOptions` /
// `questionDisplayOptions` / `optionLetterAt` / `displayedOptionLetter`
// in `src/core/question-core.ts:565-658`, and `toolQuestionKind` in
// `src/core/pending.ts:64-66`. The shuffle is bit-exact: mulberry32 over
// an FNV-1a hash of the toolCallId's UTF-16 units (the golden-record
// order pinned in `lh-agent`'s options tests reproduces here).

/// TS: `toolQuestionKind` (`src/core/pending.ts:64-66`): the probe-phase
/// names fold onto their teach kinds; anything else reads as `"ask"`.
pub fn tool_question_kind(tool: &str) -> &'static str {
    match tool {
        "quiz" | "probe" => "quiz",
        "explain" | "recall" => "explain",
        _ => "ask",
    }
}

/// One option in display order, value resolved. TS: `QuizOption` as
/// `normalizeWithPositions` returns it (`question-core.ts:578-592`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayOption {
    pub label: String,
    pub value: String,
    pub description: Option<String>,
}

/// Display options plus, when lettered, the letter → authored-position
/// map. TS: the `questionDisplayOptions` return (`question-core.ts:638-648`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionDisplay {
    pub options: Vec<DisplayOption>,
    /// `(letter, authored 1-based position)` pairs, in display order.
    pub option_order: Option<Vec<(char, usize)>>,
}

const OPTION_LETTERS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";

/// mulberry32 seeded by a string — deterministic shuffle for
/// hydration-safe rendering. TS: `seededRandom` (`question-core.ts:600-614`):
/// FNV-1a over the seed's UTF-16 code units, then mulberry32 steps in
/// wrapping u32 arithmetic (`Math.imul` semantics).
pub fn seeded_random(seed: &str) -> impl FnMut() -> f64 {
    let mut h: u32 = 2_166_136_261;
    for unit in seed.encode_utf16() {
        h ^= unit as u32;
        h = h.wrapping_mul(16_777_619);
    }
    let mut a = h;
    move || {
        a = a.wrapping_add(0x6d2b_79f5);
        let mut t = (a ^ (a >> 15)).wrapping_mul(1 | a);
        t = t.wrapping_add((t ^ (t >> 7)).wrapping_mul(61 | t)) ^ t;
        (t ^ (t >> 14)) as f64 / 4_294_967_296.0
    }
}

/// Fisher–Yates over a copy. TS: `shuffleOptions` (`question-core.ts:622-632`).
pub fn shuffle_options<T: Clone>(items: &[T], mut rand: impl FnMut() -> f64) -> Vec<T> {
    let mut out = items.to_vec();
    for i in (1..out.len()).rev() {
        let j = (rand() * (i + 1) as f64).floor() as usize;
        out.swap(i, j);
    }
    out
}

/// Authored options normalized for display, positions retained: labels
/// trimmed (empty dropped), values resolved (`value?.trim() || label`),
/// descriptions trimmed-or-absent. TS: `normalizeWithPositions`
/// (`question-core.ts:569-593`) — except the duplicate-value `throw`
/// becomes a drop of later duplicates (the display parse has already
/// rejected duplicates before any lesson/dock consumer reaches here).
fn normalize_with_positions(raw: &[ParsedOption]) -> Vec<(DisplayOption, usize)> {
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for (i, opt) in raw.iter().enumerate() {
        let label = crate::content_reader::trim_js(&opt.label).to_string();
        if label.is_empty() {
            continue;
        }
        let value = opt
            .value
            .as_deref()
            .map(crate::content_reader::trim_js)
            .filter(|v| !v.is_empty())
            .unwrap_or(&label)
            .to_string();
        if seen.contains(&value) {
            continue;
        }
        seen.push(value.clone());
        let description = opt
            .description
            .as_deref()
            .map(crate::content_reader::trim_js)
            .filter(|d| !d.is_empty())
            .map(str::to_string);
        out.push((
            DisplayOption {
                label,
                value,
                description,
            },
            i + 1,
        ));
    }
    out
}

/// The authored options in display order. TS: `normalizeOptions`
/// (`question-core.ts:565-567`).
pub fn normalize_options(raw: &[ParsedOption]) -> Vec<DisplayOption> {
    normalize_with_positions(raw)
        .into_iter()
        .map(|(option, _)| option)
        .collect()
}

/// Shared by the pending dock and the open side-chat snapshot. Only
/// quizzes shuffle; the shuffle seed and grading keys are unchanged.
/// TS: `questionDisplayOptions` (`question-core.ts:638-648`).
pub fn question_display_options(
    raw: &[ParsedOption],
    kind: &str,
    multi: bool,
    tool_call_id: &str,
) -> QuestionDisplay {
    let authored = normalize_with_positions(raw);
    let displayed = if kind == "quiz" {
        shuffle_options(&authored, seeded_random(tool_call_id))
    } else {
        authored
    };
    let options = displayed.iter().map(|(o, _)| o.clone()).collect();
    if kind == "explain" || multi || displayed.is_empty() || displayed.len() > OPTION_LETTERS.len() {
        return QuestionDisplay {
            options,
            option_order: None,
        };
    }
    let option_order = OPTION_LETTERS
        .chars()
        .zip(displayed.iter().map(|(_, position)| *position))
        .collect();
    QuestionDisplay {
        options,
        option_order: Some(option_order),
    }
}

/// TS: `optionLetterAt` (`question-core.ts:650-652`): the letter for a
/// 1-based display index, `None` outside `1..=26`.
pub fn option_letter_at(display_index: usize) -> Option<char> {
    if display_index == 0 {
        return None;
    }
    OPTION_LETTERS.chars().nth(display_index - 1)
}

/// Resolve a letter from a mapping. TS: `displayedOptionLetter`
/// (`question-core.ts:655-658`): the letter exists only when the saved
/// map carries it.
pub fn displayed_option_letter(
    order: Option<&[(char, usize)]>,
    display_index: usize,
) -> Option<char> {
    let letter = option_letter_at(display_index)?;
    let order = order?;
    if order.iter().any(|(l, _)| *l == letter) {
        Some(letter)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn quiz_args() -> Value {
        json!({
            "question": "Which is even?",
            "options": [{"label": "2", "value": "a"}, {"label": "3", "value": "b"}],
            "explanation": "2 is divisible by 2.",
            "correctAnswer": "a"
        })
    }

    // parity: learnharness/tests/malformed-question-recovery.test.ts:31,102-119
    #[test]
    fn display_parse_accepts_boundary_coercions() {
        // String-encoded options heal (argument-heal array branch).
        let mut args = quiz_args();
        args["options"] = json!(r#"[{"label":"2","value":"a"},{"label":"3","value":"b"}]"#);
        assert!(parse_question_input("quiz", Some(&args)));
        assert!(parse_question_input("probe", Some(&args)));
        // Numeric correctAnswer converts to its string form (17 -> "17").
        let mut args = quiz_args();
        args["options"] =
            json!([{"label": "seventeen", "value": "17"}, {"label": "x", "value": "b"}]);
        args["correctAnswer"] = json!(17);
        assert!(parse_question_input("quiz", Some(&args)));
        // Debris-glued correctAnswer cleans back to the option key.
        let mut args = quiz_args();
        args["correctAnswer"] = json!(":a");
        assert!(parse_question_input("quiz", Some(&args)));
        // Explain `type` is an unconstrained display string (quoted wobble
        // parses; the commitment is what matters).
        let explain = json!({"type": "\"check\"", "question": "Explain parity", "correctAnswer": "Even numbers are divisible by two."});
        assert!(parse_question_input("explain", Some(&explain)));
        assert!(parse_question_input("recall", Some(&explain)));
        // Ask without options is the free-text shape.
        assert!(parse_question_input(
            "ask_user_question",
            Some(&json!({"question": "Goal?"}))
        ));
        let mut ask = json!({"question": "Goal?"});
        ask["options"] = json!(r#"[{"label":"a"},{"label":"b"}]"#);
        assert!(parse_question_input("ask_user_question", Some(&ask)));
    }

    #[test]
    fn display_parse_rejects_ungradeable_inputs() {
        // The truncated fixture from malformed-question-recovery.test.ts:32.
        let partial =
            json!({"type": "check", "nodeId": "fixture", "question": "What follows from $\\frac"});
        assert!(!parse_question_input("quiz", Some(&partial)));
        // correctAnswer naming no option.
        let mut args = quiz_args();
        args["correctAnswer"] = json!("z");
        assert!(!parse_question_input("quiz", Some(&args)));
        // Multi value without multiSelect.
        let mut args = quiz_args();
        args["correctAnswer"] = json!(["a", "b"]);
        assert!(!parse_question_input("quiz", Some(&args)));
        args["multiSelect"] = json!(true);
        assert!(parse_question_input("quiz", Some(&args)));
        // Options: fewer than two, empty label, duplicate resolved keys.
        let mut args = quiz_args();
        args["options"] = json!([{"label": "2", "value": "a"}]);
        assert!(!parse_question_input("quiz", Some(&args)));
        let mut args = quiz_args();
        args["options"] = json!([{"label": " ", "value": "a"}, {"label": "3", "value": "b"}]);
        assert!(!parse_question_input("quiz", Some(&args)));
        let mut args = quiz_args();
        args["options"] = json!([{"label": "2", "value": "a"}, {"label": "3", "value": "a"}]);
        assert!(!parse_question_input("quiz", Some(&args)));
        // Explain commitment must be non-empty after trim.
        assert!(!parse_question_input(
            "explain",
            Some(&json!({"question": "q", "correctAnswer": "  "}))
        ));
        // Ask duplicate option keys break the dock's keying.
        let ask = json!({"question": "q", "options": [{"label": "a"}, {"label": "a"}]});
        assert!(!parse_question_input("ask_user_question", Some(&ask)));
        // Unknown tools and missing/non-object inputs never parse.
        assert!(!parse_question_input("probe_done", Some(&quiz_args())));
        assert!(!parse_question_input("quiz", None));
        assert!(!parse_question_input("quiz", Some(&json!("nope"))));
    }

    // parity: learnharness/src/core/question-core.ts:757 — spec 06 §2.10
    #[test]
    fn reading_thinking_serde_absent_present_and_sibling_shaped() {
        // Pre-carrier payload (old clients/fixtures): field absent -> None.
        let old = r#"{"selected":[1],"text":null,"thinking":"why","confidence":50,"dontKnow":false,"dismissed":false}"#;
        let parsed: QuestionAnswer = serde_json::from_str(old).unwrap();
        assert_eq!(parsed.reading_thinking, None);
        assert_eq!(parsed.thinking.as_deref(), Some("why"));

        // Present on the wire under camelCase `readingThinking`.
        let with = r#"{"selected":[1],"text":null,"thinking":"why","readingThinking":"while reading","confidence":50,"dontKnow":false,"dismissed":false}"#;
        let parsed: QuestionAnswer = serde_json::from_str(with).unwrap();
        assert_eq!(parsed.reading_thinking.as_deref(), Some("while reading"));

        // Serializes exactly like the sibling Option fields (text/thinking):
        // `null`, never skipped, in struct order
        // thinking < readingThinking < confidence.
        let out = serde_json::to_string(&QuestionAnswer::default()).unwrap();
        assert_eq!(
            out,
            r#"{"selected":[],"text":null,"thinking":null,"readingThinking":null,"confidence":null,"dontKnow":false,"dismissed":false}"#
        );
        // Round-trip preserves the value and key order.
        let back: QuestionAnswer = serde_json::from_str(with).unwrap();
        assert_eq!(serde_json::to_string(&back).unwrap(), with);
    }
}
