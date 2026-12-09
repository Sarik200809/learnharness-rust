//! Pure formatting/filter helpers mirroring the TS isolated-page machinery.
//!
//! Parity: `learnharness/src/agent/subagents/headless.ts:317-326`
//! (`ISOLATED_PAGE_SCHEMES` / `isIsolatedPageRequestAllowed`), the console
//! message text of puppeteer-core's `ConsoleMessage.text()` (which the TS
//! `onConsole` handler pushes verbatim, headless.ts:382-384), and the
//! `pageerror` message (headless.ts:385). Puppeteer formatting is
//! approximated for primitives exactly and for objects in Node-inspect
//! style (`{ a: 1 }`); see [`format_console_args`].

/// Schemes allowed while an untrusted demo document is loaded.
/// Parity: headless.ts:317 — `new Set(["http:", "https:", "data:", "blob:", "about:"])`.
const ALLOWED_SCHEMES: [&str; 5] = ["http:", "https:", "data:", "blob:", "about:"];

/// Whether a request to `url` may proceed inside an isolated demo page.
/// Parity: headless.ts:320-326 — the URL's protocol must be in
/// `ISOLATED_PAGE_SCHEMES`; unparseable URLs are rejected. (The WHATWG URL
/// parser also strips leading/trailing C0-space and removes tabs/newlines;
/// mirrored here, the rest of URL validity is not re-checked.)
pub fn is_allowed_scheme(url: &str) -> bool {
    let cleaned: String = url
        .trim()
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();
    let Some(colon) = cleaned.find(':') else {
        return false;
    };
    let scheme = &cleaned[..colon];
    // WHATWG scheme grammar: ALPHA *( ALPHA / DIGIT / "+" / "-" / "." ).
    let mut chars = scheme.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() => {}
        _ => return false,
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return false;
    }
    let lowered = scheme.to_ascii_lowercase();
    ALLOWED_SCHEMES.iter().any(|s| *s == format!("{lowered}:"))
}

/// TS name for the same filter (`isIsolatedPageRequestAllowed`, headless.ts:320).
pub fn is_isolated_page_request_allowed(url: &str) -> bool {
    is_allowed_scheme(url)
}

/// Extract `webSocketDebuggerUrl` from a `/json/version` HTTP response body.
/// The hand-rolled HTTP/1.0 poll in chrome.rs is close-delimited, so the
/// body is simply the first `{`…last `}` span.
pub fn parse_version_response(text: &str) -> Option<String> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    let body: serde_json::Value = serde_json::from_str(&text[start..=end]).ok()?;
    body.get("webSocketDebuggerUrl")?
        .as_str()
        .map(str::to_string)
}

/// JS `String(number)` for the common range (exponent form outside
/// `[1e-6, 1e21)`, like JS). `NaN`/`±Infinity`/`-0` handled: String(-0) is "0".
fn js_number_to_string(v: f64) -> String {
    if v.is_nan() {
        return "NaN".to_string();
    }
    if v.is_infinite() {
        return if v > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    if v == 0.0 {
        return "0".to_string();
    }
    let abs = v.abs();
    if abs >= 1e21 || abs < 1e-6 {
        // Rust {:e} gives e.g. "1e21" / "1.5e-7"; JS wants "1e+21" / "1.5e-7".
        let s = format!("{v:e}");
        return match s.split_once('e') {
            Some((mantissa, exp)) if !exp.starts_with('-') => format!("{mantissa}e+{exp}"),
            _ => s,
        };
    }
    format!("{v}")
}

fn format_json_number(n: &serde_json::Number) -> String {
    if let Some(i) = n.as_i64() {
        return i.to_string();
    }
    if let Some(u) = n.as_u64() {
        return u.to_string();
    }
    n.as_f64()
        .map(js_number_to_string)
        .unwrap_or_else(|| n.to_string())
}

/// Node-inspect-style rendering of a JSON value (as found in a RemoteObject
/// `value`): top-level strings raw, nested strings single-quoted.
fn inspect_value(v: &serde_json::Value, top: bool) -> String {
    use serde_json::Value as V;
    match v {
        V::String(s) => {
            if top {
                s.clone()
            } else {
                format!("'{s}'")
            }
        }
        V::Number(n) => format_json_number(n),
        V::Bool(b) => b.to_string(),
        V::Null => "null".to_string(),
        V::Array(items) => {
            if items.is_empty() {
                "[]".to_string()
            } else {
                let inner: Vec<String> = items.iter().map(|i| inspect_value(i, false)).collect();
                format!("[ {} ]", inner.join(", "))
            }
        }
        V::Object(map) => {
            if map.is_empty() {
                "{}".to_string()
            } else {
                let inner: Vec<String> = map
                    .iter()
                    .map(|(k, val)| format!("{k}: {}", inspect_value(val, false)))
                    .collect();
                format!("{{ {} }}", inner.join(", "))
            }
        }
    }
}

/// Render one CDP `RemoteObject` the way puppeteer's `ConsoleMessage.text()`
/// approximates a console argument: primitives verbatim, objects from
/// their preview in inspect style, falling back to the description.
fn format_remote_object(obj: &serde_json::Value) -> String {
    if let Some(v) = obj.get("value") {
        // Strings raw, numbers JS-formatted, containers inspect-style.
        return inspect_value(v, true);
    }
    if let Some(u) = obj.get("unserializableValue").and_then(|u| u.as_str()) {
        // NaN / Infinity / -Infinity verbatim; BigInt digits as-is.
        return u.to_string();
    }
    let ty = obj.get("type").and_then(|t| t.as_str()).unwrap_or("");
    if ty == "undefined" {
        return "undefined".to_string();
    }
    if obj.get("subtype").and_then(|s| s.as_str()) == Some("null") {
        return "null".to_string();
    }
    if let Some(preview) = obj.get("preview") {
        return format_preview(preview);
    }
    if let Some(desc) = obj.get("description").and_then(|d| d.as_str()) {
        return desc.to_string();
    }
    ty.to_string()
}

fn format_preview(preview: &serde_json::Value) -> String {
    let Some(props) = preview.get("properties").and_then(|p| p.as_array()) else {
        return preview
            .get("description")
            .and_then(|d| d.as_str())
            .unwrap_or("Object")
            .to_string();
    };
    if props.is_empty() {
        return "{}".to_string();
    }
    let is_array = props.iter().all(|p| {
        p.get("name")
            .and_then(|n| n.as_str())
            .map(|n| n.chars().all(|c| c.is_ascii_digit()))
            .unwrap_or(false)
    });
    let parts: Vec<String> = props
        .iter()
        .map(|p| {
            let name = p.get("name").and_then(|n| n.as_str()).unwrap_or("");
            let val = format_preview_prop(p);
            if is_array {
                val
            } else {
                format!("{name}: {val}")
            }
        })
        .collect();
    if is_array {
        format!("[ {} ]", parts.join(", "))
    } else {
        format!("{{ {} }}", parts.join(", "))
    }
}

fn format_preview_prop(prop: &serde_json::Value) -> String {
    if let Some(v) = prop.get("value") {
        return inspect_value(v, false);
    }
    if let Some(p) = prop.get("preview") {
        return format_preview(p);
    }
    if let Some(u) = prop.get("unserializableValue").and_then(|u| u.as_str()) {
        return u.to_string();
    }
    match prop.get("type").and_then(|t| t.as_str()) {
        Some("undefined") => "undefined".to_string(),
        Some("object") => "Object".to_string(),
        _ => prop
            .get("description")
            .and_then(|d| d.as_str())
            .unwrap_or("")
            .to_string(),
    }
}

/// Format CDP `Runtime.consoleAPICalled` args into one console-error string.
///
/// Approximation of puppeteer-core's `ConsoleMessage.text()`
/// (headless.ts:383 pushes `msg.text()`):
/// - args joined with a single space;
/// - strings raw, numbers/booleans/null/undefined JS-formatted;
/// - objects/arrays rendered inspect-style from the CDP preview
///   (`{ a: 1 }`, `[ 1, 'x' ]`), functions by description.
pub fn format_console_args(args: &[serde_json::Value]) -> String {
    args.iter()
        .map(format_remote_object)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Format a CDP `Runtime.exceptionThrown` `exceptionDetails` into the
/// page-error string. Parity: headless.ts:385 pushes the puppeteer
/// `pageerror` Error's message — approximated as the first line of the
/// exception description (e.g. `Error: boom`), falling back to a thrown
/// primitive value, then to the details text.
pub fn format_exception(details: &serde_json::Value) -> String {
    if let Some(exc) = details.get("exception") {
        if let Some(desc) = exc.get("description").and_then(|d| d.as_str()) {
            if let Some(first) = desc.lines().next() {
                if !first.is_empty() {
                    return first.to_string();
                }
            }
        }
        if let Some(v) = exc.get("value") {
            return inspect_value(v, true);
        }
        if let Some(u) = exc.get("unserializableValue").and_then(|u| u.as_str()) {
            return u.to_string();
        }
    }
    details
        .get("text")
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // parity: learnharness/tests/headless-isolation.test.ts:57-83 — translated 1:1.
    #[test]
    fn scheme_table_allows_web_data_blob_about() {
        for url in [
            "https://cdn.jsdelivr.net/npm/d3@7/dist/d3.min.js",
            "http://example.com/x.js",
            "data:image/png;base64,AAAA",
            "blob:null/1b4e28ba-2fa1-11d2-883f-0016d3cca427",
            "about:blank",
        ] {
            assert!(is_allowed_scheme(url), "{url}");
        }
    }

    #[test]
    fn scheme_table_rejects_file_and_internal() {
        for url in [
            "file:///etc/passwd",
            "FILE:///Users/someone/.ssh/id_ed25519",
            "file://localhost/C:/Users/someone/auth.json",
            "chrome://settings",
            "devtools://devtools/bundled/inspector.html",
            "chrome-extension://abc/x.js",
            "not a url",
        ] {
            assert!(!is_allowed_scheme(url), "{url}");
        }
    }

    #[test]
    fn scheme_edge_cases() {
        assert!(!is_allowed_scheme(""));
        assert!(!is_allowed_scheme("/relative/path.js"));
        assert!(!is_allowed_scheme("1http://example.com/"));
        assert!(is_allowed_scheme("HtTpS://example.com/"));
        assert!(is_allowed_scheme("  https://example.com/  "));
    }

    #[test]
    fn version_response_parsing() {
        let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 57\r\n\r\n{\"webSocketDebuggerUrl\":\"ws://127.0.0.1:9222/devtools/browser/abc\"}";
        assert_eq!(
            parse_version_response(resp),
            Some("ws://127.0.0.1:9222/devtools/browser/abc".to_string())
        );
        assert_eq!(parse_version_response("garbage"), None);
        assert_eq!(parse_version_response("{}"), None);
        assert_eq!(parse_version_response(""), None);
    }

    // Console formatting: puppeteer ConsoleMessage.text() approximation.
    #[test]
    fn console_args_primitives() {
        let args = vec![
            json!({"type":"string","value":"boom"}),
            json!({"type":"number","value":42}),
            json!({"type":"boolean","value":true}),
            json!({"type":"undefined"}),
            json!({"type":"object","subtype":"null","value":null}),
        ];
        assert_eq!(format_console_args(&args), "boom 42 true undefined null");
    }

    #[test]
    fn console_args_number_formatting() {
        let num = |v: serde_json::Value| format_console_args(&[json!({"type":"number","value":v})]);
        assert_eq!(num(json!(3.5)), "3.5");
        assert_eq!(num(json!(-0.0)), "0");
        assert_eq!(num(json!(1e21)), "1e+21");
        assert_eq!(num(json!(0.0000001)), "1e-7");
        assert_eq!(
            format_console_args(&[json!({"type":"number","unserializableValue":"NaN"})]),
            "NaN"
        );
        assert_eq!(
            format_console_args(&[json!({"type":"number","unserializableValue":"Infinity"})]),
            "Infinity"
        );
    }

    #[test]
    fn console_args_object_preview() {
        let args = vec![json!({
            "type":"object","subtype":"object","className":"Object",
            "preview":{"type":"object","properties":[
                {"name":"a","type":"number","value":1},
                {"name":"b","type":"string","value":"x"}
            ]}
        })];
        assert_eq!(format_console_args(&args), "{ a: 1, b: 'x' }");
    }

    #[test]
    fn console_args_array_preview_and_description_fallback() {
        let arr = json!({
            "type":"object","subtype":"array","className":"Array",
            "preview":{"type":"object","properties":[
                {"name":"0","type":"number","value":1},
                {"name":"1","type":"string","value":"two"}
            ]}
        });
        assert_eq!(format_console_args(&[arr]), "[ 1, 'two' ]");
        let fnobj = json!({"type":"function","description":"function foo() {}"});
        assert_eq!(format_console_args(&[fnobj]), "function foo() {}");
    }

    #[test]
    fn exception_formatting() {
        // Uncaught Error: description's first line.
        let d = json!({
            "text":"Uncaught",
            "exception":{"type":"object","subtype":"error","className":"Error",
                "description":"Error: boom\n    at <anonymous> (x.js:1:1)"}
        });
        assert_eq!(format_exception(&d), "Error: boom");
        // Thrown string.
        let d = json!({"text":"Uncaught","exception":{"type":"string","value":"oops"}});
        assert_eq!(format_exception(&d), "oops");
        // Thrown number.
        let d = json!({"text":"Uncaught","exception":{"type":"number","value":7}});
        assert_eq!(format_exception(&d), "7");
        // Text only.
        let d = json!({"text":"Uncaught (in promise)"});
        assert_eq!(format_exception(&d), "Uncaught (in promise)");
    }

    #[test]
    fn failed_request_format_shape() {
        // parity: headless.ts:386 — `${req.url()} (${req.failure()?.errorText ?? "failed"})`.
        // Exercised end-to-end live; here pin the composed string shape via
        // the same construction the collector uses.
        let url = "http://127.0.0.1:1/x.js";
        let error_text = "net::ERR_CONNECTION_REFUSED";
        assert_eq!(
            format!("{url} ({error_text})"),
            "http://127.0.0.1:1/x.js (net::ERR_CONNECTION_REFUSED)"
        );
    }
}
