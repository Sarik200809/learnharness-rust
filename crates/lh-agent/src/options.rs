//! Question options in display order, and the saved answer record.
//! TS: `src/core/question-core.ts` (`normalizeOptions`, `seededRandom`,
//! `shuffleOptions`, `questionDisplayOptions`, `buildAnswer`,
//! `compactAnswerForModel`, `dismissedAnswer`) and `src/core/pending.ts`
//! (`toolQuestionKind`).

use lh_core::question::QuestionAnswer;
use serde_json::{json, Map, Value};

/// One option as displayed. TS `QuizOption`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayOption {
    pub label: String,
    pub value: String,
    pub description: Option<String>,
}

/// `"quiz" | "ask" | "explain"`. TS `toolQuestionKind`.
pub fn question_kind(tool: &str) -> &'static str {
    match tool {
        "quiz" | "probe" => "quiz",
        "explain" | "recall" => "explain",
        _ => "ask",
    }
}

const OPTION_LETTERS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";

/// Options as authored, with string-encoded arrays parsed and empty labels
/// dropped. TS `normalizeWithPositions` (position is 1-based authored index).
fn authored(args: &Value) -> Vec<(DisplayOption, usize)> {
    let raw = &args["options"];
    let parsed;
    let list = match raw {
        Value::String(s) => {
            // TS `parseOptionsIfString`
            parsed = serde_json::from_str::<Value>(s).ok().filter(Value::is_array).unwrap_or(Value::Null);
            parsed.as_array()
        }
        other => other.as_array(),
    };
    list.into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(i, o)| {
            let label = o["label"].as_str().unwrap_or("").trim().to_string();
            if label.is_empty() {
                return None;
            }
            let value = o["value"].as_str().map(str::trim).filter(|v| !v.is_empty()).unwrap_or(&label).to_string();
            let description = o["description"].as_str().map(str::trim).filter(|d| !d.is_empty()).map(String::from);
            Some((DisplayOption { label, value, description }, i + 1))
        })
        .collect()
}

/// mulberry32 seeded by an FNV-1a hash of the UTF-16 units. TS `seededRandom`.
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

/// Fisher–Yates over a copy. TS `shuffleOptions`.
pub fn shuffle<T: Clone>(items: &[T], mut rand: impl FnMut() -> f64) -> Vec<T> {
    let mut out = items.to_vec();
    for i in (1..out.len()).rev() {
        let j = (rand() * (i + 1) as f64).floor() as usize;
        out.swap(i, j);
    }
    out
}

/// The options in display order (quiz/probe shuffled by the call id) and
/// the letter → authored position map. TS `questionDisplayOptions`.
pub fn display_options(tool: &str, call_id: &str, args: &Value) -> (Vec<DisplayOption>, Option<Vec<(char, usize)>>) {
    let kind = question_kind(tool);
    let multi = args["multiSelect"] == Value::Bool(true);
    let authored = authored(args);
    let displayed: Vec<(DisplayOption, usize)> =
        if kind == "quiz" { shuffle(&authored, seeded_random(call_id)) } else { authored };
    let options = displayed.iter().map(|(o, _)| o.clone()).collect();
    if kind == "explain" || multi || displayed.is_empty() || displayed.len() > OPTION_LETTERS.len() {
        return (options, None);
    }
    let order = OPTION_LETTERS.chars().zip(displayed.iter().map(|(_, pos)| *pos)).collect();
    (options, Some(order))
}

/// TS `stripModelValueDebris`.
fn strip_debris(v: &str) -> &str {
    let debris = |c: char| c.is_whitespace() || matches!(c, ':' | '.' | '"' | '\'' | '`');
    v.trim_start_matches(debris).trim_end_matches(debris)
}

/// TS `coerceCorrectAnswer`.
fn coerce_correct(correct: &Value, values: &[&str]) -> Vec<String> {
    let clean = |v: &str| {
        let t = v.trim();
        if values.contains(&t) { t.to_string() } else { strip_debris(v).to_string() }
    };
    match correct {
        Value::Array(a) => a.iter().map(|v| clean(v.as_str().map(String::from).unwrap_or_else(|| v.to_string()).as_str())).collect(),
        Value::String(s) => {
            let t = s.trim();
            if values.contains(&t) {
                return vec![t.to_string()];
            }
            if t.starts_with('[') && t.ends_with(']') {
                if let Ok(Value::Array(a)) = serde_json::from_str::<Value>(t) {
                    return a.iter().map(|v| clean(v.as_str().map(String::from).unwrap_or_else(|| v.to_string()).as_str())).collect();
                }
            }
            vec![clean(s)]
        }
        _ => vec![],
    }
}

/// 1-based display indices of the correct options; empty when unresolved.
/// TS `resolveCorrect`.
pub fn correct_indices(args: &Value, options: &[DisplayOption]) -> Vec<usize> {
    let values: Vec<&str> = options.iter().map(|o| o.value.as_str()).collect();
    let mut out = Vec::new();
    for v in coerce_correct(&args["correctAnswer"], &values) {
        match values.iter().position(|x| *x == v.trim()) {
            Some(i) => out.push(i + 1),
            None => return vec![],
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// TS `normalizeQuizType`.
fn quiz_type(raw: &Value) -> Option<&'static str> {
    match strip_debris(raw.as_str()?) {
        "predict" => Some("predict"),
        "check" => Some("check"),
        _ => None,
    }
}

fn trimmed(s: Option<&str>) -> Option<String> {
    s.map(str::trim).filter(|s| !s.is_empty()).map(String::from)
}

/// The saved toolResult for a learner's answer: `details` is TS
/// `buildAnswer` (or `dismissedAnswer`), `content` is
/// `JSON.stringify(compactAnswerForModel(details))`. `answer.selected` holds
/// 1-based **display** indices.
pub fn answer_tool_result(call: &Value, answer: &QuestionAnswer, now_iso: &str, timestamp_ms: i64) -> Value {
    let tool = call["name"].as_str().unwrap_or("");
    let call_id = call["id"].as_str().unwrap_or("");
    let args = &call["arguments"];
    let kind = question_kind(tool);
    let question_text = args["question"].clone();

    let mut d = Map::new();
    if answer.dismissed {
        d.insert("kind".into(), json!(kind));
        d.insert("questionText".into(), question_text);
        d.insert("dontKnow".into(), json!(false));
        d.insert("answers".into(), json!([]));
        d.insert("dismissed".into(), json!(true));
        d.insert("answeredAt".into(), json!(now_iso));
    } else {
        let (options, order) = display_options(tool, call_id, args);
        d.insert("kind".into(), json!(kind));
        d.insert("tool".into(), json!(tool));
        if kind == "quiz" {
            if let Some(t) = quiz_type(&args["type"]) {
                d.insert("questionType".into(), json!(t));
            }
        }
        d.insert("questionText".into(), question_text);
        d.insert(
            "options".into(),
            Value::Array(options.iter().enumerate().map(|(i, o)| json!({"index": i + 1, "label": o.label})).collect()),
        );
        if let Some(order) = &order {
            d.insert("optionOrder".into(), order_json(order));
        }
        d.insert("dontKnow".into(), json!(answer.dont_know));
        let mut picked: Vec<usize> = answer.selected.iter().copied().filter(|i| *i >= 1 && *i <= options.len()).collect();
        picked.sort_unstable();
        picked.dedup();
        let answers: Vec<Value> = picked
            .iter()
            .map(|&i| json!({"label": options[i - 1].label, "value": options[i - 1].value, "index": i}))
            .collect();
        d.insert("answers".into(), Value::Array(answers));
        if let Some(t) = trimmed(answer.thinking.as_deref()) {
            d.insert("thinking".into(), json!(t));
        }
        if let Some(t) = trimmed(answer.reading_thinking.as_deref()) {
            d.insert("readingThinking".into(), json!(t));
        }
        d.insert("answeredAt".into(), json!(now_iso));
        if let Some(t) = trimmed(answer.text.as_deref()) {
            // The dock sends free text as `other` when the ask has options.
            let key = if kind == "ask" && !options.is_empty() { "other" } else { "text" };
            d.insert(key.into(), json!(t));
        }
        if kind == "quiz" {
            let correct = correct_indices(args, &options);
            let is_correct = !answer.dont_know && picked == correct;
            d.insert("correctIndices".into(), json!(correct));
            if !args["explanation"].is_null() {
                d.insert("explanation".into(), args["explanation"].clone());
            }
            d.insert("correct".into(), json!(is_correct));
            if !answer.dont_know {
                if let Some(c) = answer.confidence {
                    d.insert("confidence".into(), json!(c.min(100)));
                }
            }
        }
        if kind == "explain" && !args["correctAnswer"].is_null() {
            d.insert("committed".into(), args["correctAnswer"].clone());
        }
    }
    let details = Value::Object(d);
    json!({
        "role": "toolResult",
        "toolCallId": call["id"],
        "toolName": tool,
        "content": [{"type": "text", "text": compact_for_model(&details).to_string()}],
        "details": details,
        "isError": false,
        "timestamp": timestamp_ms,
    })
}

fn order_json(order: &[(char, usize)]) -> Value {
    Value::Object(order.iter().map(|(l, p)| (l.to_string(), json!(p))).collect())
}

/// What the model reads. TS `compactAnswerForModel` (citation expansion is
/// not ported: learner text has no citations in the Rust app yet).
pub fn compact_for_model(ad: &Value) -> Value {
    let mut out = Map::new();
    out.insert("kind".into(), ad["kind"].clone());
    if ad["dismissed"] == Value::Bool(true) {
        out.insert("dismissed".into(), json!(true));
        return Value::Object(out);
    }
    let dont_know = ad["dontKnow"] == Value::Bool(true);
    if dont_know {
        out.insert("dontKnow".into(), json!(true));
    }
    let order = ad.get("optionOrder").and_then(Value::as_object);
    if let Some(o) = order {
        out.insert("optionOrder".into(), Value::Object(o.clone()));
    }
    if let Some(answers) = ad["answers"].as_array().filter(|a| !a.is_empty()) {
        let list = answers
            .iter()
            .map(|a| {
                let mut m = Map::new();
                m.insert("index".into(), a["index"].clone());
                m.insert("label".into(), a["label"].clone());
                // TS `displayedOptionLetter`
                if let (Some(o), Some(i)) = (order, a["index"].as_u64()) {
                    if let Some(letter) = OPTION_LETTERS.chars().nth(i as usize - 1).filter(|_| i >= 1) {
                        if o.contains_key(&letter.to_string()) {
                            m.insert("letter".into(), json!(letter.to_string()));
                        }
                    }
                }
                Value::Object(m)
            })
            .collect();
        out.insert("answers".into(), Value::Array(list));
    }
    for k in ["text", "other"] {
        if let Some(s) = ad[k].as_str().filter(|s| !s.is_empty()) {
            out.insert(k.into(), json!(s));
        }
    }
    if let Some(c) = ad["correct"].as_bool() {
        if !dont_know {
            out.insert("correct".into(), json!(c));
        }
    }
    if !ad["confidence"].is_null() {
        out.insert("confidence".into(), ad["confidence"].clone());
    }
    if let Some(t) = ad["thinking"].as_str().or_else(|| ad["note"].as_str()).filter(|s| !s.is_empty()) {
        out.insert("thinking".into(), json!(t));
    }
    if let Some(t) = ad["readingThinking"].as_str().filter(|s| !s.is_empty()) {
        out.insert("thinkingWhileReading".into(), json!(t));
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn golden_call(id: &str) -> Value {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../learnharness/tests/fixtures/golden-data/chats/chat_mv27rrra_feff23b6.json");
        let Ok(text) = std::fs::read_to_string(path) else { return Value::Null };
        let chat: Value = serde_json::from_str(&text).unwrap();
        chat["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|m| m["content"].as_array().cloned().unwrap_or_default())
            .find(|c| c["type"] == "toolCall" && c["id"].as_str().is_some_and(|x| x.starts_with(id)))
            .unwrap()
    }

    #[test]
    fn probe_order_matches_the_ts_saved_record() {
        // parity: golden chat, toolResult of call_b55e…: TS displayed the
        // authored option 1 ("Mastery is absorbing…") at index 3.
        let call = golden_call("call_b55e75640e3a414f801b2dcb0e0a8bfd");
        if call.is_null() {
            return; // oracle checkout missing
        }
        let (opts, order) = display_options("probe", call["id"].as_str().unwrap(), &call["arguments"]);
        let starts: Vec<String> = opts.iter().map(|o| o.label.chars().take(20).collect()).collect();
        assert_eq!(starts, ["Forgetting is modele", "Forgetting is absorb", "Mastery is absorbing", "Mastery can regress "]);
        assert_eq!(correct_indices(&call["arguments"], &opts), [3]);
        assert_eq!(order.unwrap(), [('A', 3), ('B', 4), ('C', 1), ('D', 2)]);
    }

    #[test]
    fn quiz_order_matches_the_ts_dock() {
        // parity: .scratch/ts-screens/pending-quiz.png (TS dock, call_76af…)
        let call = golden_call("call_76af6ec57353471");
        if call.is_null() {
            return;
        }
        let (opts, _) = display_options("quiz", call["id"].as_str().unwrap(), &call["arguments"]);
        let starts: Vec<String> = opts.iter().map(|o| o.label.chars().take(12).collect()).collect();
        assert_eq!(starts, ["No — it has ", "No — somethi", "No — slip an", "Yes — that p"]);
    }

    #[test]
    fn ask_keeps_authored_order_and_saves_other() {
        let call = json!({"id":"c1","name":"ask_user_question","arguments":{"question":"Which?","options":[{"label":"A one"},{"label":"B two"}]}});
        let r = answer_tool_result(&call, &QuestionAnswer { text: Some(" any ".into()), thinking: Some("Testing.".into()), ..Default::default() }, "2026-10-10T09:51:24.204Z", 1);
        let d = &r["details"];
        let keys: Vec<&String> = d.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["kind", "tool", "questionText", "options", "optionOrder", "dontKnow", "answers", "thinking", "answeredAt", "other"]);
        assert_eq!(r["content"][0]["text"], r#"{"kind":"ask","optionOrder":{"A":1,"B":2},"other":"any","thinking":"Testing."}"#);
    }

    #[test]
    fn quiz_answer_shape() {
        let call = json!({"id":"call_x","name":"probe","arguments":{"question":"Q","options":[{"label":"one","value":"1"},{"label":"two","value":"2"},{"label":"three","value":"3"}],"correctAnswer":"2","explanation":"because"}});
        let (opts, _) = display_options("probe", "call_x", &call["arguments"]);
        let right = opts.iter().position(|o| o.value == "2").unwrap() + 1;
        let r = answer_tool_result(&call, &QuestionAnswer { selected: vec![right], confidence: Some(100), ..Default::default() }, "t", 1);
        let d = &r["details"];
        let keys: Vec<&String> = d.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["kind", "tool", "questionText", "options", "optionOrder", "dontKnow", "answers", "answeredAt", "correctIndices", "explanation", "correct", "confidence"]);
        assert_eq!(d["correct"], true);
        let model: Value = serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(model["answers"][0]["letter"], ["A", "B", "C"][right - 1]);
        assert_eq!(model["confidence"], 100);
        let dk = answer_tool_result(&call, &QuestionAnswer { dont_know: true, confidence: Some(50), ..Default::default() }, "t", 1);
        assert_eq!(dk["content"][0]["text"].as_str().unwrap().contains("confidence"), false);
        let skip = answer_tool_result(&call, &QuestionAnswer { dismissed: true, ..Default::default() }, "t", 1);
        assert_eq!(skip["content"][0]["text"], r#"{"kind":"quiz","dismissed":true}"#);
    }

    // parity: learnharness/src/core/question-core.ts:757 — spec 06 §2.10
    #[test]
    fn reading_thinking_rides_between_thinking_and_answered_at() {
        let call = json!({"id":"c1","name":"ask_user_question","arguments":{"question":"Which?","options":[{"label":"A one"},{"label":"B two"}]}});
        let r = answer_tool_result(
            &call,
            &QuestionAnswer {
                thinking: Some("Testing.".into()),
                reading_thinking: Some("  while reading  ".into()),
                ..Default::default()
            },
            "2026-10-10T09:51:24.204Z",
            1,
        );
        let d = &r["details"];
        let keys: Vec<&String> = d.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            ["kind", "tool", "questionText", "options", "optionOrder", "dontKnow", "answers", "thinking", "readingThinking", "answeredAt"]
        );
        assert_eq!(d["readingThinking"], "while reading");
        let model: Value = serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(model["thinking"], "Testing.");
        assert_eq!(model["thinkingWhileReading"], "while reading");

        // Whitespace-only reading thinking is omitted, like `thinking`.
        let empty = answer_tool_result(
            &call,
            &QuestionAnswer { reading_thinking: Some("   ".into()), ..Default::default() },
            "t",
            1,
        );
        assert!(!empty["details"].as_object().unwrap().contains_key("readingThinking"));

        // The dismissed record carries neither channel
        // (TS `dismissedAnswer`, question-core.ts:807-816).
        let skip = answer_tool_result(
            &call,
            &QuestionAnswer {
                dismissed: true,
                thinking: Some("Testing.".into()),
                reading_thinking: Some("while reading".into()),
                ..Default::default()
            },
            "t",
            1,
        );
        let skip_keys: Vec<&String> = skip["details"].as_object().unwrap().keys().collect();
        assert_eq!(skip_keys, ["kind", "questionText", "dontKnow", "answers", "dismissed", "answeredAt"]);
    }
}
