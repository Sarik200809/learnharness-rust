//! The demo-builder sub-agent's prompt, prompt assembly, tool
//! declarations and result formatting. Execution lives in the
//! `lh-server` job runner (the `JobHandler` demo tools + verify gate).
//! Parity: `learnharness/src/agent/subagents/demo-builder.ts` —
//! `INSTRUCTIONS` (:49-76), tool declarations (:85-97, :99-147),
//! `formatRunResult` (:158-175), `failureSummary` (:178-182),
//! `summarizeCounts` (:149-156), prompt assembly (:186-203).
//! Spec 03 §4, design §2.3 (Batch V3).

use lh_browser::DemoRunResult;
use lh_pi_protocol::ToolDecl;
use serde_json::json;

/// The demo builder's system prompt, verbatim.
/// parity: learnharness/src/agent/subagents/demo-builder.ts:49-76
pub const DEMO_BUILDER_INSTRUCTIONS: &str = "You are a demo builder — a specialist sub-agent inside a learning application. You\nreceive a brief for ONE interactive teaching instrument and deliver a single self-contained HTML document\nthat runs it. You never see the lesson; the brief is everything you know.\n\nRuntime contract (the document runs in a sandboxed iframe, sandbox=\"allow-scripts\", opaque origin):\n- Single file. Vanilla JS + Canvas 2D or SVG. CDN imports (e.g. a plotting or math library) are allowed\n  when they genuinely help — but prefer dependency-free; you own the failure if a CDN import fails.\n- NO localStorage, sessionStorage, or document.cookie — the sandbox makes them throw.\n- The parent sizes the iframe to the document height automatically; just build normal flowing layout.\n  Make the demo fill the width and size its own height sensibly.\n\nBuild quality:\n- The demo must directly serve the brief: every control named in the brief must exist and do the thing.\n- Controls need labels; sliders/inputs need current-value readouts. A learner should operate it unguided.\n- Smooth enough interaction; requestAnimationFrame for animation, not setInterval when it matters.\n- Match the embedding lesson's light or dark color scheme using prefers-color-scheme. Use CSS color-scheme: light dark for native controls, an opaque background and high-contrast foregrounds in both modes (including controls, labels, plots and canvas drawings), and update colors if the scheme changes while the demo is open. Preserve the meaning of instructional colors.\n\nTHE HOUSE RULE — never deliver untested:\n1. Call write_demo with the complete HTML document.\n2. Call run_demo. It loads the file in a headless browser, waits ~2s, and reports console errors, uncaught\n   errors (window.onerror), and failed requests. Optionally pass a probe: a JS expression evaluated in\n   the page (e.g. \"typeof window.simulate === 'function'\" or a state assertion) to check deeper.\n3. If run_demo reports problems, FIX the document and call write_demo again, then run_demo again.\n   Iterate until run_demo reports PASSED.\n4. Only then finish. Your final message is 1-3 sentences of NOTES for the teacher (what the demo shows,\n   its controls, what to try) — NEVER the HTML itself.\n\nNever claim success you did not see: a PASSED run_demo is the only definition of done.";

/// Builder-level title/brief normalization + prompt assembly.
/// parity: learnharness/src/agent/subagents/demo-builder.ts:186-203 —
/// title falls back to "Interactive demo", brief to "(no brief)", both
/// trimmed first. Returns `(title, prompt)`; the job runner threads
/// the normalized title into every result shape.
pub fn demo_builder_prompt(title: &str, brief: &str) -> (String, String) {
    let title = title.trim();
    let title = if title.is_empty() {
        "Interactive demo".to_string()
    } else {
        title.to_string()
    };
    let brief = brief.trim();
    let brief = if brief.is_empty() {
        "(no brief)"
    } else {
        brief
    };
    let prompt = format!(
        "Demo title: {title}\nBrief (all you know about the lesson — this comes from the teacher, verbatim):\n{brief}\n\nBuild the demo, test it with run_demo, iterate until PASSED, then finish with your notes."
    );
    (title, prompt)
}

/// JS `String.length` (UTF-16 code units) — the unit the TS activity
/// and saved-bytes lines report.
pub fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// JS `(x).toFixed(1)`: one decimal, ties round up on the EXACT
/// decimal value of the double. Neither Rust's `{:.1}` (half-even at
/// exact ties: 0.25 → "0.2") nor `(x * 10.0).round()` (the multiply
/// itself rounds: 1.15 * 10 == 11.5 in f64, but JS sees the stored
/// 1.14999… and answers "1.1") matches. So: take Rust's correctly
/// rounded 20-digit decimal expansion of the exact binary value and
/// round that digit string half-up at the first decimal place.
pub fn js_to_fixed_1(x: f64) -> String {
    if !x.is_finite() {
        // JS: (Infinity).toFixed(1) === "Infinity", NaN → "NaN".
        return if x.is_nan() {
            "NaN".to_string()
        } else if x > 0.0 {
            "Infinity".to_string()
        } else {
            "-Infinity".to_string()
        };
    }
    let negative = x.is_sign_negative() && x != 0.0;
    let expanded = format!("{:.20}", x.abs());
    let (int_part, frac_part) = expanded.split_once('.').expect("fixed format has a point");
    let digits: Vec<u8> = frac_part.bytes().collect();
    let mut tenth = digits[0] - b'0';
    // Remainder past the tenth: > "5000…" rounds up, < rounds down,
    // exactly "5000…" is a tie → up (JS picks the larger n).
    let rest = &digits[1..];
    let first_rest = rest[0];
    let round_up = first_rest > b'5'
        || (first_rest == b'5' && rest[1..].iter().any(|d| *d != b'0'))
        || (first_rest == b'5' && rest[1..].iter().all(|d| *d == b'0'));
    let mut int_digits: Vec<u8> = int_part.bytes().collect();
    if round_up {
        if tenth == 9 {
            tenth = 0;
            let mut carry = true;
            for d in int_digits.iter_mut().rev() {
                if carry {
                    if *d == b'9' {
                        *d = b'0';
                    } else {
                        *d += 1;
                        carry = false;
                    }
                }
            }
            if carry {
                int_digits.insert(0, b'1');
            }
        } else {
            tenth += 1;
        }
    }
    let int_str = String::from_utf8(int_digits).expect("digits");
    let sign = if negative { "-" } else { "" };
    format!("{sign}{int_str}.{}", (b'0' + tenth) as char)
}

fn decl(name: &str, description: impl Into<String>, parameters: serde_json::Value) -> ToolDecl {
    ToolDecl {
        name: name.into(),
        label: name.into(),
        description: description.into(),
        parameters,
        execution_mode: None,
    }
}

/// The builder's two tools, in TS declaration order.
/// parity: learnharness/src/agent/subagents/demo-builder.ts:85-97,99-147
/// (TypeBox `Type.Object` key order: type, required, properties).
pub fn demo_tool_decls() -> Vec<ToolDecl> {
    vec![
        decl(
            "write_demo",
            "Write the complete self-contained HTML document for the demo (overwrites any previous version). Always follow with run_demo to test it headlessly.",
            json!({
                "type": "object",
                "required": ["html"],
                "properties": {
                    "html": {"type": "string", "description": "The complete HTML document: <!doctype html>…</html>, all JS inline."}
                }
            }),
        ),
        decl(
            "run_demo",
            "Headlessly execute the current demo in a browser and report console errors, uncaught errors, and failed requests. Optionally pass a probe expression to assert on page state.",
            json!({
                "type": "object",
                "properties": {
                    "probe": {"type": "string", "description": "Optional JS expression evaluated in the page after settling, e.g. \"document.querySelectorAll('input').length\"."}
                }
            }),
        ),
    ]
}

/// TS `summarizeCounts` (demo-builder.ts:149-156): the non-empty
/// sections with singular/plural nouns, joined ", "; "ok" when the
/// run recorded nothing.
pub fn summarize_counts(result: &DemoRunResult) -> String {
    fn part(count: usize, singular: &str, plural: &str) -> Option<String> {
        if count == 0 {
            None
        } else if count == 1 {
            Some(format!("1 {singular}"))
        } else {
            Some(format!("{count} {plural}"))
        }
    }
    let counts = [
        part(
            result.console_errors.len(),
            "console error",
            "console errors",
        ),
        part(result.page_errors.len(), "page error", "page errors"),
        part(
            result.failed_requests.len(),
            "failed request",
            "failed requests",
        ),
    ];
    let present: Vec<String> = counts.into_iter().flatten().collect();
    if present.is_empty() {
        "ok".to_string()
    } else {
        present.join(", ")
    }
}

/// TS `formatRunResult` (demo-builder.ts:158-175): the exact text the
/// builder model reads back from `run_demo` — PASSED line (with the
/// probe result when probed), or FAILED counts plus up to 10 lines
/// per section and the fix instruction.
pub fn format_run_result(result: &DemoRunResult) -> String {
    if result.ok {
        let probe = if result.probed {
            let rendered = match &result.probe_result {
                // JSON.stringify(undefined) is undefined → "undefined".
                Some(v) => serde_json::to_string(v).unwrap_or_else(|_| "undefined".to_string()),
                None => "undefined".to_string(),
            };
            format!(" Probe result: {rendered}.")
        } else {
            String::new()
        };
        return format!(
            "PASSED: no console errors, no uncaught errors, no failed requests.{probe} If you are satisfied, finish with your notes; otherwise keep improving and re-test."
        );
    }
    let mut sections = vec![format!("FAILED: {}.", summarize_counts(result))];
    if !result.console_errors.is_empty() {
        sections.push(format!(
            "Console errors:\n{}",
            result.console_errors[..result.console_errors.len().min(10)]
                .iter()
                .map(|e| format!("- {e}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    if !result.page_errors.is_empty() {
        sections.push(format!(
            "Uncaught errors:\n{}",
            result.page_errors[..result.page_errors.len().min(10)]
                .iter()
                .map(|e| format!("- {e}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    if !result.failed_requests.is_empty() {
        sections.push(format!(
            "Failed requests:\n{}",
            result.failed_requests[..result.failed_requests.len().min(10)]
                .iter()
                .map(|e| format!("- {e}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    sections.push("Fix the document (write_demo) and re-test (run_demo).".to_string());
    sections.join("\n")
}

/// TS `failureSummary` (demo-builder.ts:178-182): "never tested" for
/// no run, else counts plus the first 5 error strings joined " | ".
pub fn failure_summary(result: Option<&DemoRunResult>) -> String {
    let Some(result) = result else {
        return "never tested".to_string();
    };
    let details: Vec<&String> = result
        .console_errors
        .iter()
        .chain(result.page_errors.iter())
        .chain(result.failed_requests.iter())
        .take(5)
        .collect();
    if details.is_empty() {
        summarize_counts(result)
    } else {
        format!(
            "{} — {}",
            summarize_counts(result),
            details
                .iter()
                .map(|d| d.as_str())
                .collect::<Vec<_>>()
                .join(" | ")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(console: &[&str], page: &[&str], failed: &[&str]) -> DemoRunResult {
        DemoRunResult::new(
            console.iter().map(|s| s.to_string()).collect(),
            page.iter().map(|s| s.to_string()).collect(),
            failed.iter().map(|s| s.to_string()).collect(),
            None,
            false,
        )
    }

    // parity: demo-builder.ts:49-76 — byte-identical to the TS const,
    // extracted from the oracle source at test time.
    #[test]
    fn instructions_match_the_ts_const_byte_for_byte() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../learnharness/src/agent/subagents/demo-builder.ts"
        );
        let src = std::fs::read_to_string(path).unwrap();
        let start = src.find("const INSTRUCTIONS = `").unwrap() + "const INSTRUCTIONS = `".len();
        let end = src[start..].find("`;").unwrap() + start;
        assert_eq!(&src[start..end], DEMO_BUILDER_INSTRUCTIONS);
    }

    // parity: demo-builder.ts:186-203 — fallbacks and exact prompt join.
    #[test]
    fn prompt_assembly_trims_and_falls_back() {
        let (title, prompt) = demo_builder_prompt("  Damped oscillator ", "  A mass on a spring. ");
        assert_eq!(title, "Damped oscillator");
        assert_eq!(
            prompt,
            "Demo title: Damped oscillator\nBrief (all you know about the lesson — this comes from the teacher, verbatim):\nA mass on a spring.\n\nBuild the demo, test it with run_demo, iterate until PASSED, then finish with your notes."
        );
        let (title, prompt) = demo_builder_prompt("   ", "");
        assert_eq!(title, "Interactive demo");
        assert!(prompt.contains("\n(no brief)\n"), "{prompt}");
        let (title, _) = demo_builder_prompt("", "b");
        assert_eq!(title, "Interactive demo");
    }

    // parity: demo-builder.ts:164 — PASSED line, probe rendering.
    #[test]
    fn format_run_result_passed_variants() {
        let clean = run(&[], &[], &[]);
        assert_eq!(
            format_run_result(&clean),
            "PASSED: no console errors, no uncaught errors, no failed requests. If you are satisfied, finish with your notes; otherwise keep improving and re-test."
        );
        let mut probed = DemoRunResult::new(vec![], vec![], vec![], Some(json!(3)), true);
        assert_eq!(
            format_run_result(&probed),
            "PASSED: no console errors, no uncaught errors, no failed requests. Probe result: 3. If you are satisfied, finish with your notes; otherwise keep improving and re-test."
        );
        probed.probe_result = None;
        assert_eq!(
            format_run_result(&probed),
            "PASSED: no console errors, no uncaught errors, no failed requests. Probe result: undefined. If you are satisfied, finish with your notes; otherwise keep improving and re-test."
        );
        let mut probed_str = clean.clone();
        probed_str.probed = true;
        probed_str.probe_result = Some(json!("two inputs"));
        assert!(
            format_run_result(&probed_str).contains("Probe result: \"two inputs\"."),
            "{}",
            format_run_result(&probed_str)
        );
    }

    // parity: demo-builder.ts:166-174 — FAILED sections, 10-line caps,
    // counts line, fix instruction.
    #[test]
    fn format_run_result_failed_sections_capped_at_ten() {
        let many: Vec<String> = (0..12).map(|i| format!("c{i}")).collect();
        let result = DemoRunResult {
            console_errors: many,
            page_errors: vec!["p0".to_string()],
            failed_requests: vec!["f0".to_string(); 2],
            probe_result: None,
            probed: false,
            ok: false,
        };
        let text = format_run_result(&result);
        let mut expected = String::from(
            "FAILED: 12 console errors, 1 page error, 2 failed requests.\nConsole errors:\n",
        );
        for i in 0..10 {
            expected.push_str(&format!("- c{i}\n"));
        }
        expected.push_str("Uncaught errors:\n- p0\nFailed requests:\n- f0\n- f0\nFix the document (write_demo) and re-test (run_demo).");
        assert_eq!(text, expected);
        assert!(!text.contains("- c10"), "cap at 10 lines per section");
    }

    // parity: demo-builder.ts:149-156,178-182.
    #[test]
    fn summarize_counts_and_failure_summary() {
        assert_eq!(summarize_counts(&run(&[], &[], &[])), "ok");
        assert_eq!(
            summarize_counts(&run(&["a"], &["b", "c"], &[])),
            "1 console error, 2 page errors"
        );
        assert_eq!(summarize_counts(&run(&[], &[], &["f"])), "1 failed request");
        assert_eq!(failure_summary(None), "never tested");
        assert_eq!(failure_summary(Some(&run(&[], &[], &[]))), "ok");
        let result = run(
            &["c1", "c2", "c3"],
            &["p1", "p2", "p3"],
            &["f1", "f2", "f3"],
        );
        assert_eq!(
            failure_summary(Some(&result)),
            "3 console errors, 3 page errors, 3 failed requests — c1 | c2 | c3 | p1 | p2",
            "details cap at 5 across sections in concat order"
        );
    }

    // parity: demo-builder.ts:115 `(html.length / 1024).toFixed(1)` —
    // JS rounds half up; Rust {:.1} would round 0.25 to "0.2".
    #[test]
    fn js_to_fixed_1_matches_js_rounding() {
        assert_eq!(js_to_fixed_1(0.0), "0.0");
        assert_eq!(js_to_fixed_1(1024.0 / 1024.0), "1.0");
        assert_eq!(js_to_fixed_1(256.0 / 1024.0), "0.3", "0.25 ties up");
        assert_eq!(js_to_fixed_1(1280.0 / 1024.0), "1.3", "1.25 ties up");
        assert_eq!(
            js_to_fixed_1(115.0 / 100.0),
            "1.1",
            "1.15 stored below the tie"
        );
        assert_eq!(js_to_fixed_1(1536.0 / 1024.0), "1.5");
        assert_eq!(js_to_fixed_1(123456.0 / 1024.0), "120.6");
        assert_eq!(js_len("abc"), 3);
        assert_eq!(
            js_len("a\u{1f600}b"),
            4,
            "astral char counts 2 UTF-16 units"
        );
    }

    // parity: demo-builder.ts:85-97,99-147 — declarations in order with
    // the TypeBox schemas (required omitted when nothing is required).
    #[test]
    fn demo_tool_decls_match_ts() {
        let decls = demo_tool_decls();
        let names: Vec<&str> = decls.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["write_demo", "run_demo"]);
        assert_eq!(
            serde_json::to_string(&decls[0].parameters).unwrap(),
            "{\"type\":\"object\",\"required\":[\"html\"],\"properties\":{\"html\":{\"type\":\"string\",\"description\":\"The complete HTML document: <!doctype html>…</html>, all JS inline.\"}}}",
        );
        assert_eq!(
            serde_json::to_string(&decls[1].parameters).unwrap(),
            "{\"type\":\"object\",\"properties\":{\"probe\":{\"type\":\"string\",\"description\":\"Optional JS expression evaluated in the page after settling, e.g. \\\"document.querySelectorAll('input').length\\\".\"}}}",
        );
        assert_eq!(
            decls[0].description,
            "Write the complete self-contained HTML document for the demo (overwrites any previous version). Always follow with run_demo to test it headlessly."
        );
        assert_eq!(
            decls[1].description,
            "Headlessly execute the current demo in a browser and report console errors, uncaught errors, and failed requests. Optionally pass a probe expression to assert on page state."
        );
        assert!(decls.iter().all(|d| d.execution_mode.is_none()));
    }
}
