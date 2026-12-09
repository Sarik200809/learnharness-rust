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
fn js_number_string(f: f64) -> String {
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

/// One display option after Convert + Check: `(label, value?)`.
type DisplayOption = (String, Option<String>);

fn display_options(v: &Value, allow_description: bool) -> Option<Vec<DisplayOption>> {
    let items = v.as_array()?;
    if items.len() < 2 {
        return None; // minItems: 2 (quizInputBase / askInputSchema)
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let obj = item.as_object()?;
        let label = required_string(obj, "label")?;
        let value = optional_string(obj, "value")?;
        if allow_description {
            optional_string(obj, "description")?;
        }
        out.push((label, value));
    }
    Some(out)
}

/// TS `optionProblems` verdict + resolved keys (question-core.ts:87-105):
/// trimmed labels non-empty, resolved values (`value?.trim() || label`)
/// distinct. Keys accumulate even for a flagged option.
fn option_keys(opts: &[DisplayOption]) -> (Vec<String>, bool) {
    let mut keys: Vec<String> = Vec::new();
    let mut problems = false;
    for (label, value) in opts {
        let label = label.trim();
        if label.is_empty() {
            problems = true;
        }
        let key = value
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

fn quiz_parses(input: &Value) -> bool {
    // quizDisplayInputSchema: quizInputBase + optional string `type`.
    let healed = healed(input, &["options"], &["multiSelect"]);
    let Some(obj) = healed.as_object() else {
        return false;
    };
    if required_string(obj, "question").is_none()
        || required_string(obj, "explanation").is_none()
        || optional_string(obj, "details").is_none()
        || optional_string(obj, "type").is_none()
    {
        return false;
    }
    let Some(multi_select) = optional_bool(obj, "multiSelect") else {
        return false;
    };
    let Some(options) = obj.get("options").and_then(|v| display_options(v, false)) else {
        return false;
    };
    let Some(ca) = obj.get("correctAnswer").and_then(display_correct_answer) else {
        return false;
    };
    // quizInputProblems: option sanity + gradeable correctAnswer.
    let (keys, problems) = option_keys(&options);
    if problems {
        return false;
    }
    let entries = coerce_correct_answer(&ca, &keys);
    let mut unique: Vec<&String> = Vec::new();
    for e in &entries {
        if !unique.contains(&e) {
            unique.push(e);
        }
    }
    if unique.is_empty() || unique.iter().any(|e| e.is_empty()) {
        return false; // "correctAnswer is required"
    }
    if unique.iter().any(|e| !keys.contains(*e)) {
        return false;
    }
    if unique.len() > 1 && !multi_select {
        return false;
    }
    true
}

fn ask_parses(input: &Value) -> bool {
    // askInputSchema + askOptionProblems on `options ?? []`.
    let healed = healed(input, &["options"], &["multiSelect"]);
    let Some(obj) = healed.as_object() else {
        return false;
    };
    if required_string(obj, "question").is_none() || optional_string(obj, "details").is_none() {
        return false;
    }
    if optional_bool(obj, "multiSelect").is_none() {
        return false;
    }
    let options = match obj.get("options") {
        None => Vec::new(),
        Some(v) => match display_options(v, true) {
            Some(o) => o,
            None => return false,
        },
    };
    !option_keys(&options).1
}

fn explain_parses(input: &Value) -> bool {
    // explainDisplayInputSchema + explainInputProblems (trimmed
    // correctAnswer non-empty). No healable fields in this schema.
    let Some(obj) = input.as_object() else {
        return false;
    };
    if required_string(obj, "question").is_none()
        || optional_string(obj, "details").is_none()
        || optional_string(obj, "type").is_none()
    {
        return false;
    }
    match required_string(obj, "correctAnswer") {
        Some(ca) => !ca.trim().is_empty(),
        None => false,
    }
}

/// The display-validity verdict of TS `parseQuestionInput`
/// (`src/core/tool-parts.ts:126-133`): `true` iff the TS parse returns a
/// value. The cleaned value itself is not retained — the native scans
/// keep the raw recorded arguments (`QuestionCall.input`), exactly as TS
/// does. A missing/non-object input never parses.
pub fn parse_question_input(tool: &str, input: Option<&Value>) -> bool {
    let Some(input) = input else { return false };
    match tool {
        "quiz" | "probe" => quiz_parses(input),
        "explain" | "recall" => explain_parses(input),
        "ask_user_question" => ask_parses(input),
        _ => false,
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
}
