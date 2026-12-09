//! JSON the way JavaScript reads and writes it.
//!
//! The TS stores persist with `JSON.stringify(value, null, "\t")`
//! (`src/store/*.ts`). [`to_ts_json`] reproduces those bytes: JS number
//! formatting, JS string escaping, and JS property order (array-index keys
//! first, then insertion order).
//!
//! # Lone surrogates
//!
//! A JS string may hold half of a surrogate pair (for example after slicing
//! tool output), and `JSON.stringify` writes it as `\udXXX`. A Rust string
//! cannot hold one, so [`parse_ts_json`] stands each one in with two code
//! points, `U+FDD0` (a noncharacter) followed by `U+10E000 + offset`, and
//! [`to_ts_json`] turns that pair back into the original escape.

use std::borrow::Cow;
use std::fmt::Write as _;

use serde_json::{Map, Number, Value};

const SURROGATE_MARK: char = '\u{FDD0}';
const SURROGATE_BASE: u32 = 0x10_E000;
const SURROGATE_FIRST: u32 = 0xD800;
const SURROGATE_COUNT: u32 = 0x800;
/// Largest integer every `f64` below it represents exactly (2^53).
const MAX_EXACT_INTEGER: u64 = 1 << 53;

/// `JSON.parse` for data files: like `serde_json::from_str`, but lone
/// surrogate escapes are accepted and preserved (see the module docs).
pub fn parse_ts_json(text: &str) -> Result<Value, serde_json::Error> {
    serde_json::from_str(&stand_in_lone_surrogates(text))
}

/// The code unit of a `\uXXXX` escape starting at `at`, if there is one.
fn unicode_escape(bytes: &[u8], at: usize) -> Option<u32> {
    let esc = bytes.get(at..at + 6)?;
    if esc[0] != b'\\' || esc[1] != b'u' {
        return None;
    }
    esc[2..]
        .iter()
        .try_fold(0, |acc, &b| Some(acc * 16 + char::from(b).to_digit(16)?))
}

fn stand_in_lone_surrogates(text: &str) -> Cow<'_, str> {
    if !text.contains("\\ud") && !text.contains("\\uD") {
        return Cow::Borrowed(text);
    }
    let bytes = text.as_bytes();
    let mut out = String::new();
    let mut copied = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' {
            i += 1;
            continue;
        }
        match unicode_escape(bytes, i) {
            Some(unit @ 0xD800..=0xDFFF) => {
                if unit < 0xDC00 && matches!(unicode_escape(bytes, i + 6), Some(0xDC00..=0xDFFF)) {
                    i += 12; // a proper pair
                    continue;
                }
                if let Some(stand_in) = char::from_u32(SURROGATE_BASE + unit - SURROGATE_FIRST) {
                    out.push_str(&text[copied..i]);
                    out.push(SURROGATE_MARK);
                    out.push(stand_in);
                    copied = i + 6;
                }
                i += 6;
            }
            Some(_) => i += 6,
            // Any other escape: skip both bytes, so `\\ud800` stays literal.
            None => i += 2,
        }
    }
    if copied == 0 {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[copied..]);
    Cow::Owned(out)
}

/// Byte-identical to `JSON.stringify(value)` — the compact form the
/// JSONL ledgers are written with (`store/graph.ts` `appendLine`).
/// Same JS string escaping, number formatting, and property order as
/// [`to_ts_json`] (array-index keys first, then insertion order —
/// `JSON.stringify` enumerates object keys exactly that way); no
/// spaces anywhere. Ledger records carry non-numeric keys, so for them
/// the order is simply the record's own field order.
pub fn to_ts_json_compact(value: &Value) -> String {
    let mut out = String::new();
    write_compact_value(&mut out, value);
    out
}

fn write_compact_value(out: &mut String, value: &Value) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => write_number(out, n),
        Value::String(s) => write_string(out, s),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_compact_value(out, item);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (i, (key, value)) in ordered_object_entries(map).iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_string(out, key);
                out.push(':');
                write_compact_value(out, value);
            }
            out.push('}');
        }
    }
}

/// Object entries in JS enumeration order: canonical array-index keys
/// first (numeric ascending), then the rest in insertion (Map) order.
/// Mirrors the ordering `write_object` applies for the pretty form.
fn ordered_object_entries(map: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut indexed: Vec<(u32, &String, &Value)> = Vec::new();
    let mut rest: Vec<(&String, &Value)> = Vec::new();
    for (key, value) in map {
        match array_index(key) {
            Some(n) => indexed.push((n, key, value)),
            None => rest.push((key, value)),
        }
    }
    indexed.sort_unstable_by_key(|(n, _, _)| *n);
    indexed
        .into_iter()
        .map(|(_, k, v)| (k, v))
        .chain(rest)
        .collect()
}

/// Byte-identical to `JSON.stringify(value, null, "\t")`.
pub fn to_ts_json(value: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, value, 0);
    out
}

fn write_value(out: &mut String, value: &Value, depth: usize) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => write_number(out, n),
        Value::String(s) => write_string(out, s),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                newline(out, depth + 1);
                write_value(out, item, depth + 1);
            }
            newline(out, depth);
            out.push(']');
        }
        Value::Object(map) => write_object(out, map, depth),
    }
}

fn newline(out: &mut String, depth: usize) {
    out.push('\n');
    out.extend(std::iter::repeat_n('\t', depth));
}

/// A canonical array index (`0` to `2^32 - 2`, no leading zeros). JavaScript
/// enumerates these keys first, in numeric order.
fn array_index(key: &str) -> Option<u32> {
    let canonical = !key.is_empty()
        && key.bytes().all(|b| b.is_ascii_digit())
        && (key.len() == 1 || !key.starts_with('0'));
    if !canonical {
        return None;
    }
    key.parse::<u32>().ok().filter(|&n| n != u32::MAX)
}

fn write_object(out: &mut String, map: &Map<String, Value>, depth: usize) {
    if map.is_empty() {
        out.push_str("{}");
        return;
    }
    out.push('{');
    let mut first = true;
    let mut entry = |out: &mut String, key: &str, value: &Value| {
        if !std::mem::take(&mut first) {
            out.push(',');
        }
        newline(out, depth + 1);
        write_string(out, key);
        out.push_str(": ");
        write_value(out, value, depth + 1);
    };
    if map.keys().any(|k| array_index(k).is_some()) {
        let mut indexed: Vec<(u32, &String, &Value)> = map
            .iter()
            .filter_map(|(k, v)| Some((array_index(k)?, k, v)))
            .collect();
        indexed.sort_unstable_by_key(|(n, _, _)| *n);
        for (_, key, value) in indexed {
            entry(out, key, value);
        }
        for (key, value) in map.iter().filter(|(k, _)| array_index(k).is_none()) {
            entry(out, key, value);
        }
    } else {
        for (key, value) in map {
            entry(out, key, value);
        }
    }
    newline(out, depth);
    out.push('}');
}

fn write_string(out: &mut String, s: &str) {
    out.push('"');
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c < '\u{20}' => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            SURROGATE_MARK => {
                let offset = chars
                    .peek()
                    .and_then(|&next| u32::from(next).checked_sub(SURROGATE_BASE))
                    .filter(|&offset| offset < SURROGATE_COUNT);
                match offset {
                    Some(offset) => {
                        chars.next();
                        let _ = write!(out, "\\u{:04x}", SURROGATE_FIRST + offset);
                    }
                    None => out.push(c),
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_number(out: &mut String, n: &Number) {
    // Every JS number is an f64: integers beyond 2^53 print as JS rounds them.
    if let Some(i) = n.as_i64().filter(|i| i.unsigned_abs() <= MAX_EXACT_INTEGER) {
        let _ = write!(out, "{i}");
        return;
    }
    match n.as_f64() {
        Some(f) => write_f64(out, f),
        None => out.push_str("null"),
    }
}

/// ECMAScript `Number::toString` (radix 10). `ryu-js` and not `{}`: Rust
/// breaks ties between equally short digit strings differently from JS.
fn write_f64(out: &mut String, f: f64) {
    if f.is_finite() {
        out.push_str(ryu_js::Buffer::new().format_finite(f));
    } else {
        out.push_str("null");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn round(text: &str) -> String {
        to_ts_json(&parse_ts_json(text).unwrap())
    }

    // Expected values are what Node's JSON.stringify(JSON.parse(x)) prints;
    // tests/node_parity.rs checks the same against a real Node.
    #[test]
    fn numbers_format_like_javascript() {
        for (input, expected) in [
            ("0", "0"),
            ("-0", "0"),
            ("-0.0", "0"),
            ("1.0", "1"),
            ("-17", "-17"),
            ("0.1", "0.1"),
            ("0.0031761", "0.0031761"),
            ("1791625848004", "1791625848004"),
            ("100000000000000000000", "100000000000000000000"),
            ("1e21", "1e+21"),
            ("1.5e300", "1.5e+300"),
            ("-1.25e-10", "-1.25e-10"),
            ("0.000001", "0.000001"),
            ("0.0000001", "1e-7"),
            ("123.456", "123.456"),
            ("9007199254740993", "9007199254740992"),
            ("12345678901234567890", "12345678901234567000"),
            ("5e-324", "5e-324"),
            ("1.7976931348623157e308", "1.7976931348623157e+308"),
            ("0.30000000000000004", "0.30000000000000004"),
            // A tie between two shortest forms: JS takes the even digit.
            ("-93991045808714.125", "-93991045808714.12"),
        ] {
            assert_eq!(round(input), expected, "input {input}");
        }
    }

    #[test]
    fn strings_escape_like_javascript() {
        let s = "\"\\/\u{8}\u{c}\n\r\t\u{1}\u{1f}\u{7f}é€😀\u{2028}";
        assert_eq!(
            to_ts_json(&json!(s)),
            "\"\\\"\\\\/\\b\\f\\n\\r\\t\\u0001\\u001f\u{7f}é€😀\u{2028}\""
        );
    }

    #[test]
    fn lone_surrogates_round_trip() {
        for text in [
            r#""a\ud800b""#,
            r#""\udfff""#,
            r#""\ud83d""#,
            r#""\udc00\ud800""#,
            r#""\\ud800""#,
        ] {
            assert_eq!(round(text), text);
        }
        // A proper pair is a normal character.
        assert_eq!(round(r#""\ud83d\ude00""#), "\"😀\"");
        assert_eq!(round(r#""\ud800\ud83d\ude00""#), "\"\\ud800😀\"");
        assert_eq!(round(r#""\uD800""#), r#""\ud800""#);
    }

    #[test]
    fn layout_and_empty_containers() {
        let v = json!({"a": [], "b": {}, "c": [1, {"d": null}], "e": true});
        assert_eq!(
            to_ts_json(&v),
            "{\n\t\"a\": [],\n\t\"b\": {},\n\t\"c\": [\n\t\t1,\n\t\t{\n\t\t\t\"d\": null\n\t\t}\n\t],\n\t\"e\": true\n}"
        );
        assert_eq!(to_ts_json(&json!([])), "[]");
        assert_eq!(to_ts_json(&json!({})), "{}");
    }

    // parity: JSON.stringify(value) compact — ledger line bytes.
    #[test]
    fn compact_form_matches_json_stringify() {
        let v = json!({"id": "n_1", "aliases": ["a", "b"], "provenance": [{"chatId": "c", "messageId": ""}], "n": 1.0, "e": 1e21, "s": "q\"\\\u{1}é", "empty": [], "obj": {}});
        assert_eq!(
            to_ts_json_compact(&v),
            r#"{"id":"n_1","aliases":["a","b"],"provenance":[{"chatId":"c","messageId":""}],"n":1,"e":1e+21,"s":"q\"\\\u0001é","empty":[],"obj":{}}"#
        );
        // JS key order: array-index keys first numerically, then insertion.
        let v = parse_ts_json(r#"{"b":1,"10":2,"01":3,"2":4,"a":5}"#).unwrap();
        assert_eq!(
            to_ts_json_compact(&v),
            r#"{"2":4,"10":2,"b":1,"01":3,"a":5}"#
        );
        // Compact and pretty parse to the same value, always.
        for text in [r#"{"a":[1,2.5,null,true]}"#, r#"[1e21,"x"]"#, r#""s""#] {
            let v = parse_ts_json(text).unwrap();
            assert_eq!(parse_ts_json(&to_ts_json_compact(&v)).unwrap(), v);
        }
    }

    #[test]
    fn array_index_keys_come_first() {
        let v = parse_ts_json(r#"{"b":1,"10":2,"01":3,"2":4,"4294967295":5,"a":6,"0":7}"#).unwrap();
        let text = to_ts_json(&v);
        let keys: Vec<&str> = text
            .lines()
            .filter_map(|l| l.trim().strip_prefix('"')?.split('"').next())
            .collect();
        assert_eq!(keys, ["0", "2", "10", "b", "01", "4294967295", "a"]);
    }
}
