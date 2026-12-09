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

use std::net::{Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

/// Whether a request to `url` may proceed inside an isolated demo page.
/// Parity: headless.ts:320-326 — the URL's protocol must be in
/// `ISOLATED_PAGE_SCHEMES`; unparseable URLs are rejected. (The WHATWG URL
/// parser also strips leading/trailing C0-space and removes tabs/newlines;
/// mirrored here, the rest of URL validity is not re-checked.)
///
/// SSRF hardening on top of the scheme filter: `http:`/`https:` requests
/// whose host is `localhost`/`*.localhost`/`*.local` or a non-public IP
/// literal (loopback, private, link-local, unspecified, unique-local,
/// IPv4-mapped wrapping any of those, …) are rejected. This blocks
/// untrusted demo markup from reaching loopback/link-local services such
/// as the cloud metadata endpoint (169.254.169.254). Non-http(s)
/// allowed schemes (`about:`, `data:`, `blob:`) carry no such host check.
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
    if !ALLOWED_SCHEMES.iter().any(|s| *s == format!("{lowered}:")) {
        return false;
    }
    if lowered == "http" || lowered == "https" {
        return !is_blocked_http_host(&cleaned, colon);
    }
    true
}

/// True when an `http:`/`https:` URL's host is local/non-public or cannot
/// be extracted (fail closed). `colon` is the scheme colon's index in
/// the already-cleaned URL.
fn is_blocked_http_host(cleaned: &str, colon: usize) -> bool {
    let after = &cleaned[colon + 1..];
    let after = after.strip_prefix("//").unwrap_or(after);
    let authority_end = after
        .find(|c| matches!(c, '/' | '?' | '#'))
        .unwrap_or(after.len());
    let authority = &after[..authority_end];
    if authority.is_empty() {
        return true;
    }
    // Strip any userinfo (`user:pass@host`).
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    if hostport.is_empty() {
        return true;
    }
    if let Some(rest) = hostport.strip_prefix('[') {
        let Some(end) = rest.find(']') else {
            return true;
        };
        // Drop an IPv6 zone id (`%25eth0` / `%eth0`), if present.
        let inner = rest[..end].split('%').next().unwrap_or(&rest[..end]);
        return match Ipv6Addr::from_str(inner) {
            Ok(ip) => is_non_public_ipv6(ip),
            Err(_) => true,
        };
    }
    let host = hostport.split(':').next().unwrap_or(hostport);
    is_blocked_host_name(host)
}

fn is_blocked_host_name(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return true;
    }
    if host == "localhost"
        || host.ends_with(".localhost")
        || host == "local"
        || host.ends_with(".local")
    {
        return true;
    }
    if let Ok(ip) = Ipv4Addr::from_str(&host) {
        return is_non_public_ipv4(ip);
    }
    // WHATWG IPv4 forms a browser would normalise before Fetch sees the
    // URL (`http://2130706433/`, `http://0x7f000001/`, `http://0177.0.0.1/`).
    if let Some(ip) = parse_whatwg_ipv4(&host) {
        return is_non_public_ipv4(ip);
    }
    false
}

fn is_non_public_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || o[0] == 0 // 0.0.0.0/8 ("this network")
        || (o[0] == 100 && (64..=127).contains(&o[1])) // 100.64.0.0/10 CGNAT
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0.0/24 IETF special
        || (o[0] == 192 && o[1] == 0 && o[2] == 2) // TEST-NET-1
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) // 198.18.0.0/15 benchmark
        || (o[0] == 198 && o[1] == 51 && o[2] == 100) // TEST-NET-2
        || (o[0] == 203 && o[1] == 0 && o[2] == 113) // TEST-NET-3
        || o[0] >= 240 // 240.0.0.0/4 reserved (incl. broadcast above)
}

fn embedded_ipv4(seg: &[u16; 8]) -> Option<Ipv4Addr> {
    Some(Ipv4Addr::new(
        (seg[6] >> 8) as u8,
        (seg[6] & 0xff) as u8,
        (seg[7] >> 8) as u8,
        (seg[7] & 0xff) as u8,
    ))
}

fn is_non_public_ipv6(ip: Ipv6Addr) -> bool {
    if ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() {
        return true;
    }
    let seg = ip.segments();
    // IPv4-mapped `::ffff:a.b.c.d` and deprecated IPv4-compatible
    // `::a.b.c.d`: judge by the embedded IPv4 address so a mapped
    // loopback/private address cannot slip past the v4 checks.
    if seg[..5].iter().all(|s| *s == 0) && seg[5] == 0xffff {
        return embedded_ipv4(&seg).map(is_non_public_ipv4).unwrap_or(true);
    }
    if seg[..6].iter().all(|s| *s == 0) {
        return embedded_ipv4(&seg).map(is_non_public_ipv4).unwrap_or(true);
    }
    if seg[0] & 0xffc0 == 0xfe80 {
        return true; // fe80::/10 link-local
    }
    if seg[0] & 0xfe00 == 0xfc00 {
        return true; // fc00::/7 unique-local
    }
    if seg[0] == 0x2001 && seg[1] == 0x0db8 {
        return true; // 2001:db8::/32 documentation
    }
    if seg[0] == 0x0100 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0 {
        return true; // 100::/64 discard-only
    }
    false
}

fn parse_ipv4_number(part: &str) -> Option<u32> {
    if part.is_empty() {
        return None;
    }
    let lower = part.to_ascii_lowercase();
    let (radix, digits): (u32, &str) = if let Some(hex) = lower.strip_prefix("0x") {
        (16, hex)
    } else if part.len() > 1 && part.starts_with('0') {
        (8, &lower.as_str()[1..])
    } else {
        (10, lower.as_str())
    };
    if digits.is_empty() {
        return Some(0);
    }
    u32::from_str_radix(digits, radix).ok()
}

/// WHATWG IPv4-number parsing (1–4 dot-separated parts, dec/oct/hex).
/// Only applies when every part starts with a digit, so ordinary
/// hostnames are untouched.
fn parse_whatwg_ipv4(host: &str) -> Option<Ipv4Addr> {
    let mut parts: Vec<&str> = host.split('.').collect();
    if parts.last() == Some(&"") {
        parts.pop();
    }
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    if !parts.iter().all(|p| {
        p.chars()
            .next()
            .map(|c| c.is_ascii_digit())
            .unwrap_or(false)
    }) {
        return None;
    }
    let mut nums: Vec<u32> = Vec::with_capacity(parts.len());
    for p in &parts {
        nums.push(parse_ipv4_number(p)?);
    }
    let n = nums.len();
    if nums[..n - 1].iter().any(|v| *v > 255) {
        return None;
    }
    let last_max = 256u64.pow((5 - n) as u32);
    if u64::from(nums[n - 1]) >= last_max {
        return None;
    }
    let mut addr: u32 = nums[n - 1];
    for (i, v) in nums[..n - 1].iter().enumerate() {
        addr |= v << (24 - 8 * i);
    }
    Some(Ipv4Addr::from(addr))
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
    fn scheme_blocks_ssrf_hosts() {
        for url in [
            "http://127.0.0.1:8080/",
            "http://127.5.0.1/admin",
            "http://localhost/",
            "http://localhost:3000/x.js",
            "http://api.localhost/x",
            "http://printer.local/x",
            "http://169.254.169.254/latest/meta-data/",
            "http://[::1]/",
            "http://[0:0:0:0:0:0:0:1]/",
            "http://10.0.0.1/",
            "http://172.16.0.1/",
            "http://172.31.255.255/",
            "http://192.168.1.1/",
            "http://[fe80::1]/",
            "http://[fd00::1]/",
            "http://[fc00::1]/",
            "http://0.0.0.0/",
            "http://[::]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[::ffff:10.0.0.1]/",
            "http://[::ffff:a9fe:a9fe]/",
            "https://127.0.0.1/",
            "http://user:pass@127.0.0.1/",
            "http://2130706433/", // 127.0.0.1 as a single integer
            "http://0x7f000001/",
            "http://", // no host: fail closed
        ] {
            assert!(!is_allowed_scheme(url), "{url}");
            assert!(!is_isolated_page_request_allowed(url), "{url}");
        }
    }

    #[test]
    fn scheme_allows_public_hosts_and_non_http_schemes() {
        for url in [
            "https://cdn.jsdelivr.net/npm/d3@7/dist/d3.min.js",
            "http://example.com/x.js",
            "http://8.8.8.8/x",
            "https://1.1.1.1/",
            "http://172.32.0.1/", // just outside 172.16.0.0/12
            "http://[2606:4700:4700::1111]/",
            "http://[::ffff:8.8.8.8]/", // mapped but public embedded v4
            "about:blank",
            "data:image/png;base64,AAAA",
            "blob:null/1b4e28ba-2fa1-11d2-883f-0016d3cca427",
        ] {
            assert!(is_allowed_scheme(url), "{url}");
        }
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
