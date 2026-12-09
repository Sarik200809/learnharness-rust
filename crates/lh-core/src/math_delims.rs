//! Legacy math-delimiter conversion and display-only TeX recovery.
//!
//! parity: learnharness/src/core/math-delims.ts — spec 06 §2.10
//! (lines 1128–1129). All functions are pure `str -> String` and mirror
//! the TS control flow line by line. `transform_math_delimiters` has no
//! streaming/static mode parameter in TS (the render layer owns modes):
//! incomplete spans are simply not recognized by the span reader and
//! pass through raw in both modes (spec 06 line 1128: "incomplete spans
//! wait").

use crate::content_reader::{
    can_parse_tex, escaped_at, js_is_space, known_tex_command, line_start, map_math_content,
    numeric_percent_escape_chars, outside_tex_comments_chars, read_content_spans, run_len,
    slice_str, tex_ranges_chars, to_chars, trim_js, ContentSpan, TexRangeKind,
};

/// Line prefix before `i` is all spaces/tabs and non-empty (TS
/// `indented`, `math-delims.ts:16`).
fn indented(ch: &[char], i: usize) -> bool {
    let prefix = &ch[line_start(ch, i)..i];
    !prefix.is_empty() && prefix.iter().all(|&c| c == ' ' || c == '\t')
}

/// Line prefix before `i` is all spaces/tabs, possibly empty (TS
/// `blockPosition`, `math-delims.ts:20`).
fn block_position(ch: &[char], i: usize) -> bool {
    ch[line_start(ch, i)..i]
        .iter()
        .all(|&c| c == ' ' || c == '\t')
}

/// Replace intended literal dollars inside a native single-dollar span
/// with dollar-free TeX before tokenization (TS
/// `replaceEscapedDollars`, `math-delims.ts:27`).
fn replace_escaped_dollars(content: &[char]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < content.len() {
        if content[i] == '\\' && content.get(i + 1) == Some(&'$') && !escaped_at(content, i) {
            out.push_str("\\text{\\textdollar}");
            i += 2;
        } else {
            out.push(content[i]);
            i += 1;
        }
    }
    out
}

/// Collapse each whitespace run containing a newline to one space
/// (TS `body.replace(/\s*\n\s*/g, " ")`, `math-delims.ts:49`; a maximal
/// JS-whitespace run containing `\n` is exactly one regex match).
fn collapse_newline_runs(body: &str) -> String {
    let ch = to_chars(body);
    let mut out = String::new();
    let mut i = 0;
    while i < ch.len() {
        if js_is_space(ch[i]) {
            let start = i;
            let mut has_nl = false;
            while i < ch.len() && js_is_space(ch[i]) {
                if ch[i] == '\n' {
                    has_nl = true;
                }
                i += 1;
            }
            if has_nl {
                out.push(' ');
            } else {
                out.extend(&ch[start..i]);
            }
        } else {
            out.push(ch[i]);
            i += 1;
        }
    }
    out
}

/// Port of `transformMathDelimiters` (`math-delims.ts:39`): legacy
/// `\(...\)` becomes inline `$$...$$`, `\[...\]` becomes a display block
/// (degrading to inline when indented, per the list-continuation
/// policy); native dollars pass through with escaped-dollar
/// normalization inside single-dollar spans.
pub fn transform_math_delimiters(markdown: &str) -> String {
    let ch = to_chars(markdown);
    let mut offset = 0usize;
    let mut out = String::new();
    for span in read_content_spans(markdown) {
        let start = offset;
        let raw_len = span.raw_char_len();
        offset += raw_len;
        match span {
            ContentSpan::Math {
                open, body, close, ..
            } if open == "$" => {
                out.push('$');
                out.push_str(&replace_escaped_dollars(&to_chars(&body)));
                out.push_str(&close);
            }
            ContentSpan::Math {
                open,
                body: orig_body,
                close,
                ..
            } if open == "\\(" || open == "\\[" => {
                let body = trim_js(&orig_body);
                if body.is_empty() {
                    // TS returns span.raw (untrimmed) for empty bodies.
                    out.push_str(&open);
                    out.push_str(&orig_body);
                    out.push_str(&close);
                    continue;
                }
                if open == "\\(" {
                    out.push_str("$$");
                    out.push_str(body);
                    out.push_str("$$");
                } else if indented(&ch, start) {
                    out.push_str("$$");
                    out.push_str(&collapse_newline_runs(body));
                    out.push_str("$$");
                } else {
                    let before = if block_position(&ch, start) {
                        ""
                    } else {
                        "\n\n"
                    };
                    let end = start + raw_len;
                    let after = if end == ch.len() || ch[end] == '\n' {
                        ""
                    } else {
                        "\n\n"
                    };
                    out.push_str(before);
                    out.push_str("$$\n");
                    out.push_str(body);
                    out.push_str("\n$$");
                    out.push_str(after);
                }
            }
            other => out.push_str(other.raw()),
        }
    }
    out
}

/// Maximal `[A-Za-z]+` at `pos` in `ch` (char range), if any.
fn letters_at(ch: &[char], pos: usize) -> Option<&[char]> {
    if pos >= ch.len() || !ch[pos].is_ascii_alphabetic() {
        return None;
    }
    let mut e = pos;
    while e < ch.len() && ch[e].is_ascii_alphabetic() {
        e += 1;
    }
    Some(&ch[pos..e])
}

/// Port of `restoreMathEscapes` (`math-delims.ts:67`): recover
/// JSON-swallowed command prefixes (`\f`+`orall` → `\forall`,
/// inline `\n`+`u` → `\nu`) only inside math and outside TeX comments.
pub fn restore_math_escapes(text: &str) -> String {
    if !text
        .chars()
        .any(|c| matches!(c, '\u{8}' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r'))
    {
        return text.to_string();
    }
    map_math_content(text, |body, display| {
        outside_tex_comments_chars(body, |part| {
            let restored = restore_debris(part);
            if display {
                restored
            } else {
                restore_inline_lf(&restored)
            }
        })
    })
}

const DEBRIS: [(char, char); 5] = [
    ('\u{8}', 'b'),
    ('\t', 't'),
    ('\u{b}', 'v'),
    ('\u{c}', 'f'),
    ('\r', 'r'),
];

fn restore_debris(part: &str) -> String {
    let ch = to_chars(part);
    let mut out = String::new();
    let mut i = 0;
    while i < ch.len() {
        let c = ch[i];
        match DEBRIS.iter().find(|&&(d, _)| d == c) {
            Some(&(_, letter)) => {
                if c == '\r' && ch.get(i + 1) == Some(&'\n') {
                    out.push(c);
                    i += 1;
                    continue;
                }
                let restored = letters_at(&ch, i + 1).map(|suffix| {
                    let mut name = String::new();
                    name.push(letter);
                    name.extend(suffix.iter());
                    name
                });
                match restored {
                    Some(name) if known_tex_command(&name) => {
                        out.push('\\');
                        out.push(letter);
                        let suffix_len = name.chars().count() - 1;
                        out.extend(&ch[i + 1..i + 1 + suffix_len]);
                        i += 1 + suffix_len;
                    }
                    _ => {
                        out.push(c);
                        i += 1;
                    }
                }
            }
            None => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

fn restore_inline_lf(part: &str) -> String {
    let ch = to_chars(part);
    let mut out = String::new();
    let mut i = 0;
    while i < ch.len() {
        if ch[i] == '\n' {
            if let Some(suffix) = letters_at(&ch, i + 1) {
                let mut name = String::from("n");
                name.extend(suffix.iter());
                if known_tex_command(&name) {
                    out.push_str("\\n");
                    out.extend(suffix.iter());
                    i += 1 + suffix.len();
                    continue;
                }
            }
        }
        out.push(ch[i]);
        i += 1;
    }
    out
}

const UNIT_TEXT_COMMANDS: &[&str] = &[
    "text", "mathrm", "rm", "mathsf", "mathbf", "Omega", "mu", "circ", "degree",
];

fn command_symbol(c: char) -> bool {
    matches!(c, ',' | ';' | ':' | '!' | '|' | '{' | '}' | '%')
}

/// Bare-unit tail `/^[A-Za-z°Ωμ℃]{1,3}(?:\/[A-Za-z°Ωμ℃]{1,3})?
/// (?:\^(?:\{[-+]?\d+\}|\d))?\s*$/` (`math-delims.ts:103`).
fn bare_unit_tail(s: &[char]) -> bool {
    fn is_class(c: char) -> bool {
        c.is_ascii_alphabetic() || matches!(c, '°' | 'Ω' | 'μ' | '℃')
    }
    fn class_ends(s: &[char], pos: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut e = pos;
        while e < s.len() && is_class(s[e]) && e - pos < 3 {
            e += 1;
            out.push(e);
        }
        out
    }
    fn tail_ok(s: &[char], pos: usize) -> bool {
        s[pos..].iter().all(|&c| js_is_space(c))
    }
    fn caret_ends(s: &[char], pos: usize) -> Vec<usize> {
        let mut out = Vec::new();
        if s.get(pos) != Some(&'^') {
            return out;
        }
        let p = pos + 1;
        if s.get(p) == Some(&'{') {
            let mut k = p + 1;
            if matches!(s.get(k), Some('+') | Some('-')) {
                k += 1;
            }
            let digits_start = k;
            while k < s.len() && s[k].is_ascii_digit() {
                k += 1;
            }
            if k > digits_start && s.get(k) == Some(&'}') {
                out.push(k + 1);
            }
        } else if s.get(p).is_some_and(|c| c.is_ascii_digit()) {
            out.push(p + 1);
        }
        out
    }
    for e1 in class_ends(s, 0) {
        if tail_ok(s, e1) {
            return true;
        }
        for e in caret_ends(s, e1) {
            if tail_ok(s, e) {
                return true;
            }
        }
        if s.get(e1) == Some(&'/') {
            for e2 in class_ends(s, e1 + 1) {
                if tail_ok(s, e2) {
                    return true;
                }
                for e in caret_ends(s, e2) {
                    if tail_ok(s, e) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Port of `isOverescapedControlSpace` (`math-delims.ts:87`).
fn is_overescaped_control_space(
    inner: &[char],
    offset: usize,
    run_length: usize,
    allow_bare_inline_unit: bool,
) -> bool {
    // /[\d}\])][ \t]*$/ on inner[..offset]
    let mut e = offset;
    while e > 0 && (inner[e - 1] == ' ' || inner[e - 1] == '\t') {
        e -= 1;
    }
    if e == 0 {
        return false;
    }
    let last = inner[e - 1];
    if !(last.is_ascii_digit() || matches!(last, '}' | ']' | ')')) {
        return false;
    }
    let after_start = (offset + run_length + 1).min(inner.len());
    let after_space = &inner[after_start..];
    // /^(\\+)([A-Za-z]+)/
    let follow_run = run_len(after_space, 0, '\\');
    if follow_run > 0 {
        if let Some(word_chars) = letters_at(after_space, follow_run) {
            if follow_run == run_length {
                let word: String = word_chars.iter().collect();
                return UNIT_TEXT_COMMANDS.contains(&word.as_str()) && known_tex_command(&word);
            }
        }
    }
    allow_bare_inline_unit && bare_unit_tail(after_space)
}

/// Port of `recoverCommandRuns` (`math-delims.ts:110`).
fn recover_command_runs(inner: &str, display: bool) -> String {
    let ch = to_chars(inner);
    let ranges = tex_ranges_chars(&ch);
    let mut inline_factors: Vec<usize> = Vec::new();
    if !display {
        // inner.matchAll(/(\\+)([A-Za-z]+)/g)
        let mut i = 0;
        while i < ch.len() {
            if ch[i] == '\\' {
                let runlen = run_len(&ch, i, '\\');
                if let Some(word) = letters_at(&ch, i + runlen) {
                    if runlen.is_multiple_of(2) && word.len() > 1 {
                        let in_range = ranges.iter().any(|r| i >= r.start && i < r.end);
                        let word_s: String = word.iter().collect();
                        if !in_range && known_tex_command(&word_s) {
                            inline_factors.push(runlen);
                        }
                    }
                    i += runlen + word.len();
                    continue;
                }
                i += runlen;
            } else {
                i += 1;
            }
        }
    }

    let mut recovered = String::new();
    let mut last = 0usize;
    let mut i = 0usize;
    while i < ch.len() {
        if ch[i] != '\\' {
            i += 1;
            continue;
        }
        let offset = i;
        let runlen = run_len(&ch, i, '\\');
        i += runlen;
        let contexts: Vec<_> = ranges
            .iter()
            .filter(|r| offset >= r.start && offset < r.end)
            .collect();
        let replacement: String = if contexts
            .iter()
            .any(|r| matches!(r.kind, TexRangeKind::Row | TexRangeKind::Comment))
            || !runlen.is_multiple_of(2)
        {
            slice_str(&ch, offset, offset + runlen)
        } else {
            let next = ch.get(offset + runlen).copied();
            let encoded = contexts
                .iter()
                .rev()
                .find(|r| r.kind == TexRangeKind::Encoded);
            let word_chars = letters_at(&ch, offset + runlen);
            if let Some(enc) = encoded {
                let factor = enc.factor.unwrap_or(1);
                let rows = runlen.is_multiple_of(2 * factor);
                let command = match word_chars {
                    Some(w) => {
                        let word: String = w.iter().collect();
                        known_tex_command(&word)
                    }
                    None => match next {
                        Some(' ') => {
                            runlen == factor
                                && is_overescaped_control_space(&ch, offset, runlen, false)
                        }
                        Some(c) => command_symbol(c),
                        None => false,
                    },
                };
                if runlen.is_multiple_of(factor) && (rows || command) {
                    "\\".repeat(runlen / factor)
                } else {
                    slice_str(&ch, offset, offset + runlen)
                }
            } else if next == Some('%') {
                if numeric_percent_escape_chars(&ch, offset + runlen) {
                    "\\".into()
                } else {
                    slice_str(&ch, offset, offset + runlen)
                }
            } else if let Some(w) = word_chars {
                if w.len() > 1 {
                    let word: String = w.iter().collect();
                    if known_tex_command(&word) {
                        "\\".into()
                    } else {
                        slice_str(&ch, offset, offset + runlen)
                    }
                } else {
                    slice_str(&ch, offset, offset + runlen)
                }
            } else if next == Some(' ') {
                if is_overescaped_control_space(
                    &ch,
                    offset,
                    runlen,
                    inline_factors.contains(&runlen),
                ) {
                    "\\".into()
                } else {
                    slice_str(&ch, offset, offset + runlen)
                }
            } else if next.is_some_and(command_symbol) {
                "\\".into()
            } else {
                slice_str(&ch, offset, offset + runlen)
            }
        };
        recovered.push_str(&slice_str(&ch, last, offset));
        recovered.push_str(&replacement);
        last = offset + runlen;
    }
    recovered.push_str(&slice_str(&ch, last, ch.len()));

    // Never turn parseable source into a parse failure.
    if recovered != inner && !can_parse_tex(&recovered, display) && can_parse_tex(inner, display) {
        return inner.to_string();
    }
    recovered
}

/// Port of `healOverescapedCommands` (`math-delims.ts:148`).
pub fn heal_overescaped_commands(text: &str) -> String {
    if text.contains("\\\\") {
        map_math_content(text, recover_command_runs)
    } else {
        text.to_string()
    }
}

/// Port of `repairMathForDisplay` (`math-delims.ts:154`):
/// presentation-only recovery; source arguments are never rewritten by
/// callers using this projection.
pub fn repair_math_for_display(text: &str) -> String {
    heal_overescaped_commands(&restore_math_escapes(
        &crate::content_reader::recover_document_layout(text),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- transformMathDelimiters pure units ----
    // parity: learnharness/tests/render-markdown.test.tsx:25 — spec 06 §2.10

    #[test]
    fn converts_inline_legacy_to_inline_dollars() {
        assert_eq!(transform_math_delimiters("a \\(x^2\\) b"), "a $$x^2$$ b");
    }

    #[test]
    fn converts_block_legacy_in_place() {
        assert_eq!(
            transform_math_delimiters("text\n\n\\[\n\\int x\n\\]\n\nmore"),
            "text\n\n$$\n\\int x\n$$\n\nmore"
        );
    }

    #[test]
    fn pads_mid_paragraph_display_with_blank_lines() {
        assert_eq!(
            transform_math_delimiters("mid \\[x^2\\] para"),
            "mid \n\n$$\nx^2\n$$\n\n para"
        );
    }

    #[test]
    fn indented_display_degrades_to_inline() {
        assert_eq!(
            transform_math_delimiters("- item\n  \\[\n  x^2\n  \\]\n- next"),
            "- item\n  $$x^2$$\n- next"
        );
    }

    #[test]
    fn leaves_currency_and_single_dollars_untouched() {
        let md = "It costs $5 and $10 more. $$big$$ sums too.";
        assert_eq!(transform_math_delimiters(md), md);
        let md2 = "The map $f(x) = x^2$ is smooth.";
        assert_eq!(transform_math_delimiters(md2), md2);
    }

    #[test]
    fn leaves_escaped_delimiters_untouched() {
        assert_eq!(
            transform_math_delimiters("escaped \\\\( and \\\\[ stay"),
            "escaped \\\\( and \\\\[ stay"
        );
    }

    #[test]
    fn does_not_transform_inside_code() {
        assert_eq!(
            transform_math_delimiters("```js\n\\(x\\) and \\[y\\]\n```"),
            "```js\n\\(x\\) and \\[y\\]\n```"
        );
        assert_eq!(
            transform_math_delimiters("run `\\(x\\)` locally"),
            "run `\\(x\\)` locally"
        );
    }

    #[test]
    fn incomplete_spans_wait_untouched() {
        // parity: learnharness/tests/render-markdown.test.tsx:78 — spec 06 §2.10
        assert_eq!(
            transform_math_delimiters("partial \\[ mid-stream"),
            "partial \\[ mid-stream"
        );
        assert_eq!(
            transform_math_delimiters("open \\( no close"),
            "open \\( no close"
        );
        // parity: learnharness/tests/render-streaming-math.test.tsx:52 — spec 06 §2.10
        for src in ["$a<b TAIL", "$$\na<b\nTAIL", "\\(a<b TAIL", "\\[a<b TAIL"] {
            assert_eq!(
                transform_math_delimiters(src),
                src,
                "streaming incomplete: {src}"
            );
        }
    }

    #[test]
    fn later_balanced_pair_converts_after_unbalanced() {
        assert_eq!(
            transform_math_delimiters("\\[ partial\n\nbut \\(ok\\)"),
            "\\[ partial\n\nbut $$ok$$"
        );
    }

    #[test]
    fn heading_math_converts_purely() {
        // parity: learnharness/tests/render-markdown.test.tsx:160 — spec 06 §2.10
        assert_eq!(
            transform_math_delimiters("## The map \\(f(x)\\)"),
            "## The map $$f(x)$$"
        );
    }

    // ---- escaped dollars inside math ----
    // parity: learnharness/tests/render-markdown.test.tsx:276 — spec 06 §2.10

    #[test]
    fn escaped_dollars_in_single_dollar_span_become_textdollar() {
        assert_eq!(
            transform_math_delimiters("It costs $x = \\$5$ at market."),
            "It costs $x = \\text{\\textdollar}5$ at market."
        );
        assert_eq!(
            transform_math_delimiters("$\\$3 + \\text{\\$}4 = \\$7$ exactly."),
            "$\\text{\\textdollar}3 + \\text{\\text{\\textdollar}}4 = \\text{\\textdollar}7$ exactly."
        );
        let md = "$a$ costs $5\\$10$ and $b$";
        assert_eq!(
            transform_math_delimiters(md),
            "$a$ costs $5\\text{\\textdollar}10$ and $b$"
        );
    }

    #[test]
    fn even_backslash_dollars_and_display_spans_stay() {
        let md = "$a\\\\$b$ tail";
        assert_eq!(transform_math_delimiters(md), md);
        let md = "$$x = \\$5,\\ q = \\$12$$";
        assert_eq!(transform_math_delimiters(md), md);
        let md = "It costs \\$5 flat, then $5 and $10 more.";
        assert_eq!(transform_math_delimiters(md), md);
    }

    #[test]
    fn escaped_dollars_untouched_in_code_and_unbalanced() {
        assert_eq!(
            transform_math_delimiters("Type `$x = \\$5$` literally."),
            "Type `$x = \\$5$` literally."
        );
        assert_eq!(
            transform_math_delimiters("```\n$x = \\$5$\n```"),
            "```\n$x = \\$5$\n```"
        );
        assert_eq!(
            transform_math_delimiters("Broken: $x = \\$5"),
            "Broken: $x = \\$5"
        );
        // parity: render-markdown.test.tsx:346 (render-level) — legacy
        // conversion keeps the escaped dollar verbatim.
        assert_eq!(
            transform_math_delimiters("Old form \\(x = \\$5\\) renders."),
            "Old form $$x = \\$5$$ renders."
        );
    }

    // parity: learnharness/tests/render-streaming-math.test.tsx:96 — spec 06 §2.10
    #[test]
    fn native_tex_source_preserved_both_modes_pure_level() {
        let source = "$a<b$ $\\text{a<b}$ $\\verb|a<b|$";
        assert_eq!(transform_math_delimiters(source), source);
        for src in [
            "`$a<b$` TAIL",
            "```text\n$a<b$\n```\n\nTAIL",
            "    $a<b$\n\nTAIL",
        ] {
            assert_eq!(transform_math_delimiters(src), src, "code literal: {src}");
        }
    }

    /// Astral text adjacent to math: TS indexes UTF-16 units, this port
    /// indexes scalar values; delimiters are ASCII so behavior matches.
    // parity: learnharness/tests/render-streaming-math.test.tsx:96 — spec 06 §2.10 (astral extension)
    #[test]
    fn emoji_adjacent_math_matches() {
        assert_eq!(
            transform_math_delimiters("😀 \\(x^2\\) Ω 😀"),
            "😀 $$x^2$$ Ω 😀"
        );
        assert_eq!(
            transform_math_delimiters("😀$a<b$😀 $\\text{😀<b}$"),
            "😀$a<b$😀 $\\text{😀<b}$"
        );
        assert_eq!(
            transform_math_delimiters("😀\\[x\\]😀"),
            "😀\n\n$$\nx\n$$\n\n😀"
        );
        // Form-feed debris after an astral char (restoreMathEscapes).
        assert_eq!(restore_math_escapes("$😀\u{c}orall x$"), "$😀\\forall x$");
        // Over-escaped command healing after an astral char.
        assert_eq!(
            heal_overescaped_commands("😀$\\\\nabla$😀"),
            "😀$\\nabla$😀"
        );
    }

    // ---- healOverescapedCommands pure units ----
    // parity: learnharness/tests/render-markdown.test.tsx:359 — spec 06 §2.10

    #[test]
    fn heals_doubled_and_quadrupled_commands() {
        assert_eq!(heal_overescaped_commands("$\\\\nabla f$"), "$\\nabla f$");
        assert_eq!(
            heal_overescaped_commands("$\\\\\\\\mathbb{R}^n$"),
            "$\\mathbb{R}^n$"
        );
        assert_eq!(
            heal_overescaped_commands("$$\n\\\\nabla f(x)\n$$"),
            "$$\n\\nabla f(x)\n$$"
        );
        assert_eq!(
            heal_overescaped_commands("\\(\\\\nabla\\)"),
            "\\(\\nabla\\)"
        );
    }

    #[test]
    fn heals_punctuation_commands() {
        assert_eq!(heal_overescaped_commands("$\\\\|u\\\\|_2$"), "$\\|u\\|_2$");
        assert_eq!(heal_overescaped_commands("$a\\\\,b$"), "$a\\,b$");
        assert_eq!(heal_overescaped_commands("$a\\\\;b$"), "$a\\;b$");
        assert_eq!(heal_overescaped_commands("$a\\\\:b$"), "$a\\:b$");
        assert_eq!(heal_overescaped_commands("$a\\\\!b$"), "$a\\!b$");
    }

    #[test]
    fn keeps_legitimate_row_breaks_and_odd_runs() {
        let matrix = "\\begin{pmatrix} 1 \\\\ 2 \\\\\\ 3\\end{pmatrix}";
        assert_eq!(heal_overescaped_commands(matrix), matrix);
        let aligned = "f(x) \\\\& g(x) \\\\[6pt] h(x)";
        assert_eq!(heal_overescaped_commands(aligned), aligned);
        let cell = "$a \\\\\\nabla b$";
        assert_eq!(heal_overescaped_commands(cell), cell);
    }

    #[test]
    fn heal_touches_nothing_outside_math() {
        assert_eq!(
            heal_overescaped_commands("path C:\\\\Users\\\\amos"),
            "path C:\\\\Users\\\\amos"
        );
        assert_eq!(
            heal_overescaped_commands("`$\\\\nabla$` in code"),
            "`$\\\\nabla$` in code"
        );
        assert_eq!(
            heal_overescaped_commands("```\n$\\\\nabla$\n```"),
            "```\n$\\\\nabla$\n```"
        );
        assert_eq!(heal_overescaped_commands("$\\\\nabla"), "$\\\\nabla");
    }

    #[test]
    fn heals_raw_doubled_gradient_descent_question() {
        // parity: render-markdown.test.tsx:427 — clean form, heal the doubled form.
        let clean = "Let $f : \\mathbb{R}^n \\to \\mathbb{R}$ be differentiable at $x$, with $\\nabla f(x) \\neq 0$. The directional derivative along a unit direction $u$ is $D_u f(x) = \\nabla f(x)^\\top u$. Among all unit directions $\\|u\\|_2 = 1$, which one makes $D_u f(x) **most negative** (steepest descent)?";
        let doubled: String = clean.replace('\\', "\\\\");
        assert_eq!(heal_overescaped_commands(&doubled), clean);
        let ir = "Let $A \\in \\mathbb{R}^{m \\times k}$ and $B \\in \\mathbb{R}^{k \\times n}$, and let $C = AB$ be their matrix product.";
        let doubled_ir: String = ir.replace('\\', "\\\\");
        assert_eq!(heal_overescaped_commands(&doubled_ir), ir);
    }

    // ---- repairMathForDisplay composition ----
    // parity: learnharness/tests/repair-math-display.test.tsx:52 — spec 06 §2.10

    #[test]
    fn repair_preserves_clean_and_code_and_recovers_doubled() {
        let tex = r"\nabla f(x) \in \mathbb{R}^{m \times n}";
        let clean = format!("${tex}$");
        let doubled = clean.replace('\\', "\\\\");
        let quadrupled = clean.replace('\\', "\\\\\\\\");
        // TS line 26 (regular string: \f is a real form feed).
        let debris = "$\u{c}orall x \\in \\mathbb{R}$".to_string();
        let repaired_debris = r"\forall x \in \mathbb{R}";
        let matrix = format!(
            "$$\n{}\n$$",
            r"\\begin{pmatrix}1 & 2 \\ 3 & 4\\end{pmatrix}"
        );
        let repaired_matrix = r"\begin{pmatrix}1 & 2 \\ 3 & 4\end{pmatrix}";

        let unchanged: Vec<String> = vec![
            clean.clone(),
            r"outside \\nabla".to_string(),
            r"$a \\\nabla b$".to_string(),
            r"$a \\\\\nabla b$".to_string(),
            r"$a \\ 2 \\& 3 \\[6pt] 4$".to_string(),
            "$$\na \\\\\\\\ 2\nb\n$$".to_string(),
            format!("`{doubled}`"),
            format!("```tex\n{doubled}\n```"),
            format!("`{debris}`"),
            format!("```tex\n{debris}\n```"),
            r"$\\nabla".to_string(),
            "$$A = \\\\begin{pmatrix}\n1 & 2\n\\\\end{pmatrix}$$".to_string(),
        ];
        for value in &unchanged {
            assert_eq!(
                &repair_math_for_display(value),
                value,
                "unchanged: {value:?}"
            );
        }
        let extra = [
            r"\(\\nabla\)".to_string(),
            "\\[\n\\\\nabla\n\\]".to_string(),
        ];
        for value in unchanged
            .iter()
            .chain([&doubled, &quadrupled, &debris, &matrix])
            .chain(extra.iter())
        {
            assert_eq!(
                repair_math_for_display(value),
                heal_overescaped_commands(&restore_math_escapes(value)),
                "old composition byte-for-byte: {value:?}"
            );
        }
        assert_eq!(repair_math_for_display(&doubled), clean);
        assert_eq!(repair_math_for_display(&quadrupled), clean);
        assert_eq!(
            repair_math_for_display(&debris),
            format!("${repaired_debris}$")
        );
        assert_eq!(
            repair_math_for_display(&matrix),
            format!("$$\n{repaired_matrix}\n$$")
        );
    }

    // ---- content-recovery cases ----
    // parity: learnharness/tests/content-recovery.test.ts — spec 06 §2.10

    #[test]
    fn document_paragraphs_and_framing_recover() {
        // content-recovery.test.ts:6 (String.raw: every \n below is literal).
        let source = r"First.\n\nSecond: $\nabla f\neq0$.\n\n$$\n\frac{1}{2}\n$$";
        let expected = "First.\n\nSecond: $\\nabla f\\neq0$.\n\n$$\n\\frac{1}{2}\n$$";
        assert_eq!(repair_math_for_display(source), expected);
    }

    #[test]
    fn jacobian_document_escapes_with_unknown_math_command() {
        // content-recovery.test.ts:10 (String.raw).
        let source = r"Jacobian:\n\n$$\nJ=\begin{pmatrix}1&2\\3&4\end{pmatrix}\n$$";
        let expected = "Jacobian:\n\n$$\nJ=\\begin{pmatrix}1&2\\\\3&4\\end{pmatrix}\n$$";
        assert_eq!(repair_math_for_display(source), expected);
    }

    #[test]
    fn encoded_environment_profiles_decode_by_factor() {
        // content-recovery.test.ts:14
        for (source, expected) in [
            (
                "$\\\\begin{pmatrix}a&b\\\\\\\\c&d\\\\end{pmatrix}$",
                "$\\begin{pmatrix}a&b\\\\c&d\\end{pmatrix}$",
            ),
            (
                "$\\\\begin{pmatrix}1&2\\\\\\\\3&4\\\\end{pmatrix}$",
                "$\\begin{pmatrix}1&2\\\\3&4\\end{pmatrix}$",
            ),
            (
                "$\\\\begin{pmatrix}a&b\\\\\\\\\\\\nabla f&d\\\\end{pmatrix}$",
                "$\\begin{pmatrix}a&b\\\\\\nabla f&d\\end{pmatrix}$",
            ),
            ("$\\\\substack{a\\\\\\\\beta}$", "$\\substack{a\\\\beta}$"),
        ] {
            assert_eq!(
                repair_math_for_display(source),
                expected,
                "source: {source}"
            );
            assert_eq!(
                repair_math_for_display(expected),
                expected,
                "stable: {expected}"
            );
        }
    }

    #[test]
    fn native_substack_and_comment_literals_stay() {
        // content-recovery.test.ts:25
        let source = "$\\substack{a\\\\beta}$";
        assert_eq!(repair_math_for_display(source), source);
        let comment = "$x % literal \\n\\n\ny$";
        assert_eq!(repair_math_for_display(comment), comment);
    }

    #[test]
    fn inline_lost_prefixes_only_known_full_commands() {
        // content-recovery.test.ts:31 (regular TS strings: \n is a real
        // LF that swallowed the command prefix; expected values are raw).
        assert_eq!(repair_math_for_display("$\nabla f$"), "$\\nabla f$");
        assert_eq!(repair_math_for_display("$x+\ny$"), "$x+\ny$");
        assert_eq!(repair_math_for_display("$x+\nu$"), "$x+\\nu$");
        assert_eq!(repair_math_for_display("$$\nabla f\n$$"), "$$\nabla f\n$$");
    }

    #[test]
    fn physical_display_newlines_and_comments_survive() {
        // content-recovery.test.ts:37
        let source = "$$\n\\begin{aligned}a&=b\\\\% row comment\nc&=d\\end{aligned}\n$$";
        assert_eq!(repair_math_for_display(source), source);
    }

    #[test]
    fn proper_nu_survives_every_context() {
        // content-recovery.test.ts:41
        for source in [
            r"$\nu$".to_string(),
            format!("$$\n{}\n$$", r"\nu"),
            r"$\nabla f+\nu+\neq$".to_string(),
        ] {
            assert_eq!(
                repair_math_for_display(&source),
                source,
                "source: {source:?}"
            );
        }
        assert_eq!(
            repair_math_for_display(r"First.\n\n$\nu$"),
            "First.\n\n$\\nu$"
        );
        // TS line 46 (regular string): LF + variable u in display.
        assert_eq!(repair_math_for_display("$$\nu\n$$"), "$$\nu\n$$");
    }

    #[test]
    fn tabs_recover_known_commands() {
        // content-recovery.test.ts:48
        assert_eq!(
            repair_math_for_display("$$\nx\t+\ty\n$$"),
            "$$\nx\t+\ty\n$$"
        );
        assert_eq!(repair_math_for_display("$a\to b$"), "$a\\to b$");
        assert_eq!(repair_math_for_display("$$\na\to b\n$$"), "$$\na\\to b\n$$");
        assert_eq!(
            repair_math_for_display("$$\r\nx+1\r\n$$"),
            "$$\r\nx+1\r\n$$"
        );
    }

    #[test]
    fn markdown_containers_protect_code() {
        // content-recovery.test.ts:54
        for source in [
            "> ~~~text\n> $\\\\alpha$ \\n\\n\n> ~~~",
            "> > ~~~text\n> > $\\\\alpha$\n> > ~~~",
            "- ~~~text\n  $\\\\alpha$\n  ~~~",
            "> ~~~text\n> $\\\\alpha$\n\n~~~text\n$\\\\beta$\n~~~",
        ] {
            assert_eq!(
                repair_math_for_display(source),
                source,
                "repair: {source:?}"
            );
            assert_eq!(
                transform_math_delimiters(source),
                source,
                "transform: {source:?}"
            );
            assert_eq!(
                repair_math_for_display(&format!("{source}\n\n$\\\\gamma$")),
                format!("{source}\n\n$\\gamma$")
            );
        }
    }

    #[test]
    fn numeric_percentages_recover() {
        // content-recovery.test.ts:66
        for (source, expected) in [
            ("$60\\\\%$", "$60\\%$"),
            ("$50\\\\%+10\\\\%=60\\\\%$", "$50\\%+10\\%=60\\%$"),
            ("$\\text{ (50\\\\%)}$", "$\\text{ (50\\%)}$"),
        ] {
            assert_eq!(
                repair_math_for_display(source),
                expected,
                "source: {source}"
            );
        }
        // content-recovery.test.ts:73 (regular TS string: 2 real slashes).
        let source = "$60\\\\% explanation of this row\nx$";
        assert_eq!(repair_math_for_display(source), source);
        let ambiguous = "$x\\\\%$";
        assert_eq!(repair_math_for_display(ambiguous), ambiguous);
    }

    #[test]
    fn code_retains_all_bytes() {
        // content-recovery.test.ts:79
        let code = "```text\n\\(x\u{1f600}abla\\)\n\\n\\n\n```\n`\\n\\n $60\\\\%$ \\(x\\)`";
        assert_eq!(repair_math_for_display(code), code);
        assert_eq!(restore_math_escapes(code), code);
    }

    #[test]
    fn math_matching_cannot_consume_blank_paragraph_or_code() {
        // content-recovery.test.ts:84
        let source = "Price $5.\n\nThen $x$ and `code` remains.";
        assert_eq!(repair_math_for_display(source), source);
        assert_eq!(
            repair_math_for_display("$not `code` math$"),
            "$not `code` math$"
        );
    }

    #[test]
    fn windows_paths_and_n_commands_are_not_escapes() {
        // content-recovery.test.ts:89 (String.raw source; literal \n\n
        // between sentences decodes to a real blank line).
        let source = r"Path C:\new\notes; symbols $\nu+\ni+\neq+\nabla f$.\n\nNext paragraph.";
        let expected =
            "Path C:\\new\\notes; symbols $\\nu+\\ni+\\neq+\\nabla f$.\n\nNext paragraph.";
        assert_eq!(repair_math_for_display(source), expected);
    }

    #[test]
    fn declared_n_macros_are_not_document_escapes() {
        // content-recovery.test.ts:93
        let source = "$\\newcommand{\\nThing}{x}\\nThing$.\\n\\nNext.";
        let expected = "$\\newcommand{\\nThing}{x}\\nThing$.\n\nNext.";
        assert_eq!(repair_math_for_display(source), expected);
    }

    #[test]
    fn partial_recovery_cannot_break_parseable_tex() {
        // content-recovery.test.ts:97
        let source = "$x\\\\frac{a}$";
        assert_eq!(repair_math_for_display(source), source);
    }

    #[test]
    fn legacy_and_recovery_share_code_barriers() {
        // content-recovery.test.ts:101
        for source in [
            "    \\(x\\) \\n\\n",
            "\\[\n~~~tex\n\\n\\n \\(x\\)\n\\]\n~~~",
        ] {
            assert_eq!(
                repair_math_for_display(source),
                source,
                "repair: {source:?}"
            );
            assert_eq!(
                transform_math_delimiters(source),
                source,
                "transform: {source:?}"
            );
        }
        let comment = "$60% \\n\\n\nx$";
        assert_eq!(repair_math_for_display(comment), comment);
    }

    #[test]
    fn escaped_fenced_code_blocks_recover() {
        // content-recovery.test.ts:109
        let sql = "Consider the following SQL query:\\n\\n```sql\\nSELECT *\\nFROM users u\\nLEFT JOIN orders o ON u.id = o.user_id\\nWHERE o.status = 'PENDING';\\n```\\n\\nWhat is the behavioral impact of the `WHERE o.status = 'PENDING'` clause on this `LEFT JOIN`?";
        let expected_sql = "Consider the following SQL query:\n\n```sql\nSELECT *\nFROM users u\nLEFT JOIN orders o ON u.id = o.user_id\nWHERE o.status = 'PENDING';\n```\n\nWhat is the behavioral impact of the `WHERE o.status = 'PENDING'` clause on this `LEFT JOIN`?";
        assert_eq!(repair_math_for_display(sql), expected_sql);
        assert_eq!(repair_math_for_display(expected_sql), expected_sql);

        let isolated = "```python\\ndef solve(n):\\n    return n * 2\\n```";
        let expected_python = "```python\ndef solve(n):\n    return n * 2\n```";
        assert_eq!(repair_math_for_display(isolated), expected_python);
        assert_eq!(repair_math_for_display(expected_python), expected_python);
    }

    #[test]
    fn recovery_converges_after_one_pass() {
        // content-recovery.test.ts:122 (first/last are regular TS
        // strings with real FF/TAB/LF debris; middles are String.raw).
        for source in [
            "$\u{c}orall x,\theta+\to$".to_string(),
            r"First.\n\n$$\nJ=\\frac{1}{2}+60\\%\n$$".to_string(),
            r"$\begin{pmatrix}a&b\\c&d\end{pmatrix}$".to_string(),
            "```text\n\\(\nabla\\)\n```".to_string(),
            "$\nabla f$".to_string(),
        ] {
            let once = repair_math_for_display(&source);
            assert_eq!(repair_math_for_display(&once), once, "source: {source:?}");
        }
    }

    #[test]
    fn over_escaped_unit_control_spaces_recover() {
        // content-recovery.test.ts:130 (String.raw literals).
        let unit_question = r#"某材料电导率 $\\sigma = 10^{6}\\ \\text{S/m}$（课件 p. 91 第一题的数值）。用它做一根长 $l = 2\\ \\text{m}$、横截面积 $A = 10^{-6}\\ \\text{m}^2$（$1\\ \\text{mm}^2$）的导线，电阻 $R$ 是多少？"#;
        let expected_question = r#"某材料电导率 $\sigma = 10^{6}\ \text{S/m}$（课件 p. 91 第一题的数值）。用它做一根长 $l = 2\ \text{m}$、横截面积 $A = 10^{-6}\ \text{m}^2$（$1\ \text{mm}^2$）的导线，电阻 $R$ 是多少？"#;
        assert_eq!(repair_math_for_display(unit_question), expected_question);
        assert_eq!(
            repair_math_for_display(expected_question),
            expected_question
        );

        for (source, expected) in [
            (
                r"$R = 2\\times10^{12}\\ \\Omega$",
                r"$R = 2\times10^{12}\ \Omega$",
            ),
            (
                r"$\\lambda = 1.55\\ \\mu\text{m}$",
                r"$\lambda = 1.55\ \mu\text{m}$",
            ),
            (
                "$$\np = \\\\frac{10^{20}}{10^{16}} = 10^{4}\\\\ \\\\text{cm}^{-3}\n$$",
                "$$\np = \\frac{10^{20}}{10^{16}} = 10^{4}\\ \\text{cm}^{-3}\n$$",
            ),
            (r"$l = 2\\\\ \\\\text{m}$", r"$l = 2\ \text{m}$"),
            (
                r"$\\begin{aligned} l &= 2\\ \\text{m} \\\\ A &= 10^{-6}\\ \\text{m}^2 \\end{aligned}$",
                r"$\begin{aligned} l &= 2\ \text{m} \\ A &= 10^{-6}\ \text{m}^2 \end{aligned}$",
            ),
            (r"$\\sigma = 10^{6}\\ S/m$", r"$\sigma = 10^{6}\ S/m$"),
        ] {
            let repaired = repair_math_for_display(source);
            assert_eq!(repaired, expected, "source: {source}");
            assert_eq!(repair_math_for_display(&repaired), repaired);
        }

        assert_eq!(
            repair_math_for_display(r"$a \\ \text{where } b$"),
            r"$a \\ \text{where } b$"
        );
        assert_eq!(repair_math_for_display(r"$a \\ 2$"), r"$a \\ 2$");
        assert_eq!(
            repair_math_for_display(&format!(
                "$$\n{}\n$$",
                r"\\begin{pmatrix}1 & 2 \\ 3 & 4\\end{pmatrix}"
            )),
            format!("$$\n{}\n$$", r"\begin{pmatrix}1 & 2 \\ 3 & 4\end{pmatrix}")
        );
    }

    #[test]
    fn control_space_recovery_requires_unit_evidence() {
        // content-recovery.test.ts:157 (String.raw literals).
        for (source, expected) in [
            (r"$a \\ \\frac{b}{c}$", r"$a \\ \frac{b}{c}$"),
            (r"$2\\ \\alpha$", r"$2\\ \alpha$"),
            (r"$2\\ \\;$", r"$2\\ \;$"),
            (r"$\\sigma = 2\\ x=3$", r"$\sigma = 2\\ x=3$"),
            (r"$\\sigma = 2\\\\ m$", r"$\sigma = 2\\\\ m$"),
            (
                r"$\\begin{aligned} x &= 1\\\\ \\text{m} &= 2\\end{aligned}$",
                r"$\begin{aligned} x &= 1\\ \text{m} &= 2\end{aligned}$",
            ),
        ] {
            assert_eq!(
                repair_math_for_display(source),
                expected,
                "source: {source}"
            );
            assert_eq!(
                repair_math_for_display(expected),
                expected,
                "stable: {expected}"
            );
        }
        for source in [
            r"$2\\ m$".to_string(),
            r"$2\\ \text{m}$".to_string(),
            r"$\begin{aligned} x &= 1\\ \text{m} &= 2\end{aligned}$".to_string(),
            r"$\substack{1\\ \text{m}}$".to_string(),
            format!("$$\nx % {}\ny\n$$", r"2\\ \\text{m}"),
            format!("`{}`", r"$2\\ \\text{m}$"),
        ] {
            assert_eq!(repair_math_for_display(&source), source, "kept: {source}");
        }
    }

    // ---- golden teaching fixture ----
    // parity: learnharness/tests/fixtures/golden-data/chats/chat_mv27rrra_feff23b6.json — spec 06 §2.10

    #[test]
    fn golden_teaching_fixture_legacy_math_is_lossless_and_idempotent() {
        let data: serde_json::Value = serde_json::from_str(include_str!(
            "../../../learnharness/tests/fixtures/golden-data/chats/chat_mv27rrra_feff23b6.json"
        ))
        .expect("golden fixture parses");
        fn collect(v: &serde_json::Value, out: &mut Vec<String>) {
            match v {
                serde_json::Value::Object(m) => {
                    for value in m.values() {
                        collect(value, out);
                    }
                }
                serde_json::Value::Array(a) => {
                    for value in a {
                        collect(value, out);
                    }
                }
                serde_json::Value::String(s) => out.push(s.clone()),
                _ => {}
            }
        }
        let mut strings = Vec::new();
        collect(&data["messages"], &mut strings);

        fn unescaped_openers(s: &str, needle: &str) -> usize {
            let ch: Vec<char> = s.chars().collect();
            let needle: Vec<char> = needle.chars().collect();
            let mut n = 0;
            let mut i = 0;
            while i + needle.len() <= ch.len() {
                if ch[i..].starts_with(&needle) && !escaped_at(&ch, i) {
                    n += 1;
                }
                i += 1;
            }
            n
        }
        fn collapse_ws(s: &str) -> String {
            let mut out = String::new();
            let mut in_run = false;
            for c in s.chars() {
                if js_is_space(c) {
                    if !in_run {
                        out.push(' ');
                        in_run = true;
                    }
                } else {
                    out.push(c);
                    in_run = false;
                }
            }
            out
        }

        // Spot-check: 246 literal `\(` occurrences across all message
        // strings (including thinkingSignature echoes of the same spans).
        let total_open_paren: usize = strings.iter().map(|s| s.matches("\\(").count()).sum();
        assert_eq!(total_open_paren, 246);

        for s in &strings {
            if !s.contains("\\(") && !s.contains("\\[") {
                continue;
            }
            let once = transform_math_delimiters(s);
            // Lossless: no unescaped legacy opener survives conversion.
            assert_eq!(
                unescaped_openers(&once, "\\(") + unescaped_openers(&once, "\\["),
                0,
                "legacy opener survived in: {s:?}"
            );
            // Idempotent.
            assert_eq!(
                transform_math_delimiters(&once),
                once,
                "not idempotent: {s:?}"
            );
            // Every recognized legacy span body survives (whitespace-normalized).
            let collapsed_once = collapse_ws(&once);
            for span in read_content_spans(s) {
                if let ContentSpan::Math { open, body, .. } = &span {
                    if open == "\\(" || open == "\\[" {
                        let want = collapse_ws(trim_js(body));
                        assert!(
                            collapsed_once.contains(want.trim()),
                            "span body lost: {want:?} from {s:?}"
                        );
                    }
                }
            }
            let _ = crate::content_reader::blank_line_at(&to_chars(s), 0);
        }
    }
}
