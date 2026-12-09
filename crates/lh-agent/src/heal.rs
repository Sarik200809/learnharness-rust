//! Tool-argument healing: repairs JSON-string-encoded argument values before
//! Pi validates them (`prepareArguments` seam, BEFORE TypeBox validation).
//!
//! parity: learnharness/src/core/argument-heal.ts:58 — spec 02 §2.5; D10.
//! Wiring mirror: `learnharness/src/agent/tools/heal.ts` (`withArgumentHeal` /
//! `healToolRecord` — applied to EVERY tool).
//!
//! Weak models emit e.g. `"mode": "\"recall\""` — a JSON-string-encoded enum —
//! and strict validation rejects it without naming the expected values, so the
//! model re-emits the identical payload forever. A STRING value where the
//! schema expects a literal union / null / boolean / number / array is
//! JSON-parsed here and kept when the parsed value satisfies the expectation.
//! Well-formed arguments pass through unchanged; unhealable values stay for
//! validation to reject honestly.
//!
//! This port is infallible where the TS original throws. The TS throw paths
//! (reading `.properties` of null/undefined, using `in` on a non-object
//! property schema, `flatMap` on a non-array `anyOf`) are unreachable in-app:
//! schemas are this app's own tool declarations (`tool_decls`), always
//! well-formed objects. A non-object property schema is therefore treated as
//! accepting no literals rather than as an error, so a malformed schema can
//! never break a turn — at worst, validation rejects the value as usual.

use serde_json::{Map, Value};

/// JS truthiness for JSON values.
fn is_falsy(v: &Value) -> bool {
    matches!(v, Value::Null | Value::Bool(false))
        || matches!(v, Value::String(s) if s.is_empty())
        || matches!(v, Value::Number(n) if n.as_f64() == Some(0.0))
}

/// JS `SameValueZero` for the values JSON can hold: primitives by value
/// (numbers across int/float spellings, since JS has one number type),
/// arrays/objects only by identity — a freshly parsed value is never the
/// same reference as a schema literal, so those never match.
fn js_includes(haystack: &[Value], needle: &Value) -> bool {
    haystack.iter().any(|v| js_same_value_zero(v, needle))
}

fn js_same_value_zero(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => num_eq(x, y),
        _ => match (a, b) {
            (Value::Array(_), _)
            | (Value::Object(_), _)
            | (_, Value::Array(_))
            | (_, Value::Object(_)) => false,
            _ => a == b,
        },
    }
}

fn num_eq(x: &serde_json::Number, y: &serde_json::Number) -> bool {
    if x.is_f64() || y.is_f64() {
        match (x.as_f64(), y.as_f64()) {
            (Some(p), Some(q)) => p == q,
            _ => false,
        }
    } else {
        match (x.as_u64(), y.as_u64()) {
            (Some(p), Some(q)) => p == q,
            _ => match (x.as_i64(), y.as_i64()) {
                (Some(p), Some(q)) => p == q,
                _ => false,
            },
        }
    }
}

/// `literalsOf` (`argument-heal.ts:37`): a truthy `anyOf` flattens
/// recursively (a non-array `anyOf` contributes nothing — see module docs);
/// otherwise a bare `const` is a single-element list. A non-object property
/// schema accepts no literals.
fn literals_of(prop: &Value, out: &mut Vec<Value>) {
    let Some(map) = prop.as_object() else {
        return;
    };
    if let Some(any_of) = map.get("anyOf") {
        if !is_falsy(any_of) {
            if let Value::Array(members) = any_of {
                for m in members {
                    literals_of(m, out);
                }
            }
            return;
        }
    }
    if let Some(c) = map.get("const") {
        out.push(c.clone());
    }
}

/// `acceptsNull` (`argument-heal.ts:44`): `type:"null"` on the property or a
/// direct `anyOf` member.
fn accepts_null(prop: &Value) -> bool {
    let Some(map) = prop.as_object() else {
        return false;
    };
    if map.get("type").is_some_and(|t| t.as_str() == Some("null")) {
        return true;
    }
    match map.get("anyOf") {
        Some(Value::Array(members)) => members.iter().any(|m| {
            m.as_object()
                .and_then(|mm| mm.get("type"))
                .is_some_and(|t| t.as_str() == Some("null"))
        }),
        _ => false,
    }
}

/// `tryParse` (`argument-heal.ts:50`): JSON.parse that never throws.
///
/// Divergence: `serde_json` rejects lone-surrogate escapes (e.g.
/// `"\ud800"`) that JS `JSON.parse` accepts as a half-surrogate string.
/// Unreachable here: `args` reaching this function are already-decoded
/// `serde_json` values (valid UTF-8 Rust strings), so a raw string value
/// cannot hold a lone surrogate; the encoded text the model sent has
/// already survived one strict JSON decode on the way in.
fn try_parse(raw: &str) -> Option<Value> {
    serde_json::from_str(raw).ok()
}

/// Port of `healEncodedArguments` (`src/core/argument-heal.ts:58`), infallible
/// (see module docs). `schema` is the tool's declared `parameters` object.
pub fn heal_encoded_arguments(args: Value, schema: &Value) -> Value {
    let obj = match &args {
        Value::Object(m) => m.clone(),
        _ => return args,
    };
    let Some(schema_map) = schema.as_object() else {
        return args;
    };
    let Some(properties) = schema_map.get("properties") else {
        return args;
    };
    if is_falsy(properties) {
        return args;
    }
    // `Object.entries(properties)`: objects by key, arrays by index. Other
    // truthy primitives contribute no entries that could heal (a string's
    // one-character "properties" are non-object schemas, which accept no
    // literals and carry no `type`), so they leave `args` unchanged.
    let entries: Vec<(String, Value)> = match properties {
        Value::Object(map) => map.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, v)| (i.to_string(), v.clone()))
            .collect(),
        _ => return args,
    };

    let mut healed: Option<Map<String, Value>> = None;
    for (key, prop) in &entries {
        let Some(raw) = obj.get(key).and_then(Value::as_str) else {
            continue;
        };
        let parsed = try_parse(raw);
        let mut fixed: Option<Value> = None;

        let mut literals: Vec<Value> = Vec::new();
        literals_of(prop, &mut literals);
        if !literals.is_empty() {
            if js_includes(&literals, &Value::String(raw.to_string())) {
                continue; // already a valid member
            }
            if let Some(p) = &parsed {
                if js_includes(&literals, p) {
                    fixed = Some(p.clone());
                }
            }
        }
        // The literal branch does not cover null (Type.Null carries no
        // const) — a union of literals ∪ null must also accept "null".
        if fixed.is_none() && accepts_null(prop) && matches!(parsed, Some(Value::Null)) {
            fixed = Some(Value::Null);
        }
        let prop_type = prop
            .as_object()
            .and_then(|m| m.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if fixed.is_none() && prop_type == "boolean" && matches!(parsed, Some(Value::Bool(_))) {
            fixed = parsed.clone();
        }
        if fixed.is_none()
            && (prop_type == "number" || prop_type == "integer")
            && matches!(parsed, Some(Value::Number(_)))
        {
            fixed = parsed.clone();
        }
        if fixed.is_none() && prop_type == "array" && matches!(parsed, Some(Value::Array(_))) {
            fixed = parsed.clone();
        }
        if let Some(f) = fixed {
            healed
                .get_or_insert_with(|| obj.clone())
                .insert(key.clone(), f);
        }
    }
    match healed {
        Some(map) => Value::Object(map),
        None => args,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // parity: learnharness/src/core/argument-heal.ts:58 — spec 02; D10
    fn schema(props: Value) -> Value {
        json!({"type": "object", "properties": props})
    }

    #[test]
    fn non_object_args_pass_through() {
        let s = schema(json!({"mode": {"anyOf": [{"const": "recall"}]}}));
        for args in [
            json!(["\"recall\""]),
            json!("\"recall\""),
            json!(null),
            json!(42),
            json!(true),
        ] {
            assert_eq!(heal_encoded_arguments(args.clone(), &s), args);
        }
    }

    #[test]
    fn non_object_schema_and_missing_or_falsy_properties_pass_through() {
        let args = json!({"mode": "\"recall\""});
        for s in [
            json!(null),
            json!("object"),
            json!(42),
            json!(true),
            json!(["properties"]),
            json!({}),
            json!({"type": "object"}),
            schema(json!(null)),
            schema(json!(false)),
            schema(json!(0)),
            schema(json!("")),
            schema(json!({})),
        ] {
            assert_eq!(heal_encoded_arguments(args.clone(), &s), args, "schema {s}");
        }
    }

    #[test]
    fn string_encoded_enum_literal_heals() {
        // The GLM incident shape: `"mode": "\"recall\""`.
        let s = schema(
            json!({"mode": {"anyOf": [{"type": "string", "const": "recall"}, {"type": "string", "const": "discrimination"}]}}),
        );
        assert_eq!(
            heal_encoded_arguments(json!({"mode": "\"recall\""}), &s),
            json!({"mode": "recall"})
        );
        // Already a valid member: passed through untouched.
        assert_eq!(
            heal_encoded_arguments(json!({"mode": "recall"}), &s),
            json!({"mode": "recall"})
        );
        // Parsed value that is no literal: left for validation to reject.
        assert_eq!(
            heal_encoded_arguments(json!({"mode": "\"other\""}), &s),
            json!({"mode": "\"other\""})
        );
        // Unparseable string: left alone.
        assert_eq!(
            heal_encoded_arguments(json!({"mode": "recall\""}), &s),
            json!({"mode": "recall\""})
        );
    }

    #[test]
    fn bare_const_and_nested_anyof_flatten() {
        let bare = schema(json!({"kind": {"const": "predict"}}));
        assert_eq!(
            heal_encoded_arguments(json!({"kind": "\"predict\""}), &bare),
            json!({"kind": "predict"})
        );
        let nested = schema(
            json!({"kind": {"anyOf": [{"anyOf": [{"const": "a"}, {"const": 7}]}, {"const": "b"}]}}),
        );
        assert_eq!(
            heal_encoded_arguments(json!({"kind": "\"b\""}), &nested),
            json!({"kind": "b"})
        );
        assert_eq!(
            heal_encoded_arguments(json!({"kind": "7"}), &nested),
            json!({"kind": 7})
        );
        // An empty anyOf is truthy in JS: it yields no literals and the
        // sibling const is NOT consulted.
        let empty_anyof = schema(json!({"kind": {"anyOf": [], "const": "a"}}));
        assert_eq!(
            heal_encoded_arguments(json!({"kind": "\"a\""}), &empty_anyof),
            json!({"kind": "\"a\""})
        );
        // A falsy anyOf falls through to the bare const.
        let falsy_anyof = schema(json!({"kind": {"anyOf": null, "const": "a"}}));
        assert_eq!(
            heal_encoded_arguments(json!({"kind": "\"a\""}), &falsy_anyof),
            json!({"kind": "a"})
        );
    }

    #[test]
    fn malformed_property_schemas_accept_no_literals() {
        // Unreachable with our own decls (see module docs); must not panic
        // and must not heal.
        for prop in [
            json!(5),
            json!("recall"),
            json!(null),
            json!(true),
            json!([{"const": "a"}]),
        ] {
            let s = schema(json!({"mode": prop}));
            assert_eq!(
                heal_encoded_arguments(json!({"mode": "\"recall\""}), &s),
                json!({"mode": "\"recall\""}),
                "prop {prop}"
            );
        }
        // Truthy non-array anyOf: no literals (TS would throw; infallible here).
        let s = schema(json!({"mode": {"anyOf": {"const": "recall"}}}));
        assert_eq!(
            heal_encoded_arguments(json!({"mode": "\"recall\""}), &s),
            json!({"mode": "\"recall\""})
        );
    }

    #[test]
    fn same_value_zero_numbers_across_int_and_float() {
        let s = schema(json!({"n": {"anyOf": [{"const": 2}, {"const": 2.5}]}}));
        let healed = heal_encoded_arguments(json!({"n": "2.0"}), &s);
        assert_eq!(healed["n"].as_f64(), Some(2.0));
        let healed = heal_encoded_arguments(json!({"n": "2.50"}), &s);
        assert_eq!(healed["n"].as_f64(), Some(2.5));
        // -0.0 matches const 0 under SameValueZero.
        let s0 = schema(json!({"n": {"const": 0}}));
        let healed = heal_encoded_arguments(json!({"n": "-0.0"}), &s0);
        assert!(healed["n"].is_number());
        assert_eq!(healed["n"].as_f64(), Some(0.0));
        assert!(healed["n"].as_f64().is_some_and(|f| f.is_sign_negative()));
    }

    #[test]
    fn array_and_object_literals_never_match_by_value() {
        // JS identity: a freshly parsed array/object is never the schema
        // literal's reference, even when deeply equal.
        let s = schema(json!({"v": {"anyOf": [{"const": [1, 2]}, {"const": {"a": 1}}]}}));
        assert_eq!(
            heal_encoded_arguments(json!({"v": "[1,2]"}), &s),
            json!({"v": "[1,2]"})
        );
        assert_eq!(
            heal_encoded_arguments(json!({"v": "{\"a\":1}"}), &s),
            json!({"v": "{\"a\":1}"})
        );
    }

    #[test]
    fn null_union_branch() {
        // literals ∪ null (conclude's rung/missClass shape).
        let union = schema(
            json!({"rung": {"anyOf": [{"type": "string", "const": "R0"}, {"type": "null"}]}}),
        );
        assert_eq!(
            heal_encoded_arguments(json!({"rung": "null"}), &union),
            json!({"rung": null})
        );
        // Standalone Type.Null.
        let standalone = schema(json!({"rung": {"type": "null"}}));
        assert_eq!(
            heal_encoded_arguments(json!({"rung": "null"}), &standalone),
            json!({"rung": null})
        );
        // No null accepted: "null" stays a (failing) string.
        let plain = schema(json!({"rung": {"type": "string"}}));
        assert_eq!(
            heal_encoded_arguments(json!({"rung": "null"}), &plain),
            json!({"rung": "null"})
        );
        // Null union does not heal other strings.
        assert_eq!(
            heal_encoded_arguments(json!({"rung": "\"R1\""}), &union),
            json!({"rung": "\"R1\""})
        );
    }

    #[test]
    fn boolean_number_integer_array_branches() {
        let s = schema(json!({
            "flag": {"type": "boolean"},
            "count": {"type": "integer"},
            "ratio": {"type": "number"},
            "items": {"type": "array"},
        }));
        assert_eq!(
            heal_encoded_arguments(
                json!({"flag": "true", "count": "3", "ratio": "3.5", "items": "[1,2]"}),
                &s
            ),
            json!({"flag": true, "count": 3, "ratio": 3.5, "items": [1, 2]})
        );
        assert_eq!(
            heal_encoded_arguments(json!({"flag": "false"}), &s),
            json!({"flag": false})
        );
        assert_eq!(
            heal_encoded_arguments(json!({"ratio": "1e2"}), &s),
            json!({"ratio": 100.0})
        );
        // Heal checks only `typeof parsed === "number"` — 3.5 for an integer
        // prop heals here and is left for validation to reject (TS parity).
        assert_eq!(
            heal_encoded_arguments(json!({"count": "3.5"}), &s),
            json!({"count": 3.5})
        );
        // Wrong parsed shapes stay encoded strings.
        assert_eq!(
            heal_encoded_arguments(json!({"flag": "\"true\""}), &s),
            json!({"flag": "\"true\""})
        );
        assert_eq!(
            heal_encoded_arguments(json!({"items": "{\"a\":1}"}), &s),
            json!({"items": "{\"a\":1}"})
        );
        assert_eq!(
            heal_encoded_arguments(json!({"count": "\"3\""}), &s),
            json!({"count": "\"3\""})
        );
    }

    #[test]
    fn string_type_and_non_string_raw_values_never_heal() {
        // type:"string" has no heal branch: an encoded string stays encoded.
        let s = schema(json!({"q": {"type": "string"}}));
        assert_eq!(
            heal_encoded_arguments(json!({"q": "\"hi\""}), &s),
            json!({"q": "\"hi\""})
        );
        // Non-string raw values are skipped entirely.
        let s = schema(json!({"mode": {"anyOf": [{"const": "recall"}]}, "n": {"type": "number"}}));
        assert_eq!(
            heal_encoded_arguments(json!({"mode": 3, "n": true}), &s),
            json!({"mode": 3, "n": true})
        );
        // Keys with no schema property are untouched; missing keys are fine.
        assert_eq!(
            heal_encoded_arguments(json!({"other": "\"x\""}), &s),
            json!({"other": "\"x\""})
        );
    }

    #[test]
    fn valid_literal_member_skips_other_branches() {
        // Raw string IS a literal member: `continue` in TS, so the boolean
        // branch below never sees it.
        let s = schema(json!({"v": {"type": "boolean", "anyOf": [{"const": "true"}]}}));
        assert_eq!(
            heal_encoded_arguments(json!({"v": "true"}), &s),
            json!({"v": "true"})
        );
    }

    #[test]
    fn multiple_keys_heal_independently_and_well_formed_passes() {
        let s = schema(json!({
            "mode": {"anyOf": [{"const": "recall"}]},
            "flag": {"type": "boolean"},
            "name": {"type": "string"},
        }));
        assert_eq!(
            heal_encoded_arguments(
                json!({"mode": "\"recall\"", "flag": true, "name": "plain"}),
                &s
            ),
            json!({"mode": "recall", "flag": true, "name": "plain"})
        );
        // Array-valued properties entries heal by index (Object.entries).
        let s_arr = json!({"properties": [{"const": "a"}]});
        assert_eq!(
            heal_encoded_arguments(json!({"0": "\"a\""}), &s_arr),
            json!({"0": "a"})
        );
    }
}
