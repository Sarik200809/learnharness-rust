//! Source preparation: the string-level pipeline that makes merman honor
//! the oracle contracts before any rendering happens (spike wrapper duties
//! 1–2, deviations D93/D95).
//!
//! Pipeline, in order:
//! 1. Strip a leading frontmatter block (`--- … ---`) wholesale. The oracle
//!    pele ignores frontmatter `config:` (`spec/spikes/merman.md:162`);
//!    merman honors it (a dark `config.theme` flips output), so the only
//!    way to keep house tokens authoritative is removal. Any `theme:`
//!    override inside it dies with the block.
//! 2. Strip every source `%%{init}%%` directive (single- or multi-line
//!    JSON, anywhere in the source). Same rationale; an init `theme:` /
//!    `themeVariables` / `fontSize` override never reaches the engine.
//!    Other directives (`%%{wrap}%%`, …) are left for merman.
//! 3. Clamp `\rule` dimensions inside `$$…$$` TeX spans to ≤25em by
//!    rewrite (D95), restoring Temml `maxSize:[25,300]` (`mermaid-render.ts:56`).
//! 4. Synthesize the wrapper's own frontmatter per family (spike:
//!    upstream DrawList recipes `merman-0.12.0/tests/draw_list.rs:7-17`):
//!    flowchart → dagre + classic + `htmlLabels:false` + linear curve;
//!    sequence/class → classic + `theme: default`; others → plain config
//!    (theme variables + font size only, no look/theme switch).
//!
//! parity:
//! - `learnharness/components/mermaid-render.ts:14-21` — `%%{init}%%`
//!   ignored, TeX `maxSize:[25,300]` caps `\rule`, pele matches `$$…$$`
//!   spans only (so the clamp applies inside `$$…$$` and nowhere else).
//! - `spec/spikes/merman.md:152-156,165` — merman has no size cap
//!   (`\rule{9999em}` → 140034px viewBox on the plain path); the wrapper
//!   rewrite is measured-safe in both directions (oracle test asserts the
//!   clamped `25em` appears, `tests/render-md-blocks.test.tsx:110`).
//! - `spec/parity-deviations.md` D93 (init/frontmatter stripping), D95
//!   (`\rule` rewrite).

use crate::theme::{MermaidTheme, RenderContext};

/// Temml `maxSize` first component: the per-dimension cap in em applied to
/// `\rule` by rewrite (D95). The oracle's second component (300) bounds
/// total box height inside the TeX engine; at the mermaid-label level the
/// spike measured only the per-dimension rewrite, and this wrapper follows
/// the spike duty verbatim ("≤25em").
///
/// parity: `learnharness/components/mermaid-render.ts:56` —
/// `maxSize: [25, 300]`.
pub const MAX_RULE_DIM_EM: f64 = 25.0;

/// Which synthesized-frontmatter recipe a source gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recipe {
    /// `layout: dagre, look: classic, htmlLabels: false,
    /// flowchart: {htmlLabels: false, curve: linear}` — without it the
    /// compact DrawList rejects flowchart
    /// (`flowchart-requires-classic-dagre-linear-svg-labels`, spike
    /// `spec/spikes/merman.md:90-95`).
    Flowchart,
    /// `look: classic, theme: default` — sequence and class compact
    /// admission needs it (`sequence-look-or-palette` / `class-look`).
    SequenceClassic,
    /// No look/theme switch; only house `themeVariables` + `fontSize`.
    Plain,
}

/// Result of [`prepare`]: the text fed to merman plus audit fields.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedSource {
    /// Synthesized frontmatter + stripped, clamped body.
    pub text: String,
    /// Stripped + clamped body without synthesized frontmatter.
    pub body: String,
    pub recipe: Recipe,
    /// First meaningful line of the body (diagram header candidate).
    pub header: Option<String>,
    /// Number of `\rule` dimensions rewritten by the clamp.
    pub clamped_rules: usize,
}

/// Why a source looks like a partial (still-streaming) fence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncompleteReason {
    /// A recognized diagram header with no body lines yet. Merman renders
    /// this as an empty 16×16 diagram, so the gate must catch it
    /// (`spec/spikes/merman.md:80-81,169`).
    HeaderOnly,
    /// Last meaningful line ends with a dangling edge operator
    /// (`A -->`, `A->>`, …) — the classic streaming truncation shape.
    DanglingOperator,
    /// Last meaningful line has an odd number of unescaped `"` — an
    /// unterminated quoted label (`A["unterminated`).
    UnterminatedQuote,
}

/// Lines that carry diagram content: non-blank, not `%%` comments or
/// directives. Used by family detection and the incomplete gate only.
pub fn meaningful_lines(src: &str) -> Vec<&str> {
    src.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("%%"))
        .collect()
}

/// Remove a leading YAML frontmatter block (`---` … `---`) if present.
/// A leading `---` with no closing line is left untouched (merman then
/// reports its own frontmatter diagnostic, which is the honest verdict).
pub fn strip_frontmatter(src: &str) -> &str {
    // split_inclusive keeps exact byte lengths (CRLF-safe).
    let mut offset = 0usize;
    let mut segments = src.split_inclusive('\n');
    let Some(first) = segments.next() else {
        return src;
    };
    if first.trim() != "---" {
        return src;
    }
    offset += first.len();
    for seg in segments {
        offset += seg.len();
        let trimmed = seg.trim();
        if trimmed == "---" || trimmed == "..." {
            return &src[offset.min(src.len())..];
        }
    }
    src
}

/// Remove every `%%{init … }%%` directive span in the source. An unclosed
/// directive (streaming truncation mid-directive) is removed to end of
/// input — it carries no diagram content either way.
pub fn strip_init_directives(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    loop {
        let Some(start) = find_init_directive(rest) else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        match after.find("}%%") {
            Some(end) => {
                rest = &after[end + 3..];
                // Swallow the remainder of the line when only blanks
                // followed the directive, so no empty husk line remains.
                let line_end = rest.find('\n').unwrap_or(rest.len());
                if rest[..line_end].trim().is_empty() {
                    // Drop through (and including) the newline.
                    rest = if line_end < rest.len() {
                        &rest[line_end + 1..]
                    } else {
                        ""
                    };
                }
            }
            None => break,
        }
    }
    out
}

fn find_init_directive(s: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(rel) = s[from..].find("%%{") {
        let at = from + rel;
        let after = &s[at + 3..];
        let name_end = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        if &after[..name_end] == "init" {
            return Some(at);
        }
        from = at + 3;
    }
    None
}

/// Steps 1–2 of the pipeline (no clamp, no synthesis).
pub fn strip_source_directives(src: &str) -> String {
    strip_init_directives(strip_frontmatter(src))
}

/// Diagram-header prefixes recognized for recipe selection and the
/// incomplete gate. Gate-only: an unrecognized first line is still handed
/// to merman, which answers `NoDiagram` — the gate must never invent a
/// verdict merman would not reach. (Aligned with `supported_diagrams()`
/// ids in spike `spec/spikes/merman.md:82`, minus arcane spellings.)
const KNOWN_HEADERS: &[&str] = &[
    "flowchart",
    "graph",
    "sequenceDiagram",
    "classDiagram",
    "stateDiagram-v2",
    "stateDiagram",
    "erDiagram",
    "mindmap",
    "gantt",
    "pie",
    "gitGraph",
    "user-journey",
    "journey",
    "quadrantChart",
    "timeline",
    "block-beta",
    "sankey-beta",
    "xychart-beta",
    "c4Diagram",
    "C4",
    "architecture-beta",
    "packet-beta",
    "radar-beta",
    "kanban",
    "requirementDiagram",
    "ishikawa",
    "treemap-beta",
    "wardley-beta",
    "zenuml",
    "eventmodeling",
    "cynefin",
    "info",
];

fn header_word(line: &str) -> &str {
    line.split_whitespace().next().unwrap_or("")
}

pub fn is_recognized_header(line: &str) -> bool {
    let word = header_word(line.trim());
    KNOWN_HEADERS.contains(&word)
}

/// Recipe for a body whose first meaningful line is `header`.
pub fn recipe_for_header(header: &str) -> Recipe {
    match header_word(header) {
        "flowchart" | "graph" => Recipe::Flowchart,
        "sequenceDiagram" | "classDiagram" => Recipe::SequenceClassic,
        _ => Recipe::Plain,
    }
}

/// Incomplete-fence heuristic over the *stripped* source (frontmatter and
/// init directives already removed; callers pass `strip_source_directives`
/// output). `None` means "let merman decide". See
/// [`RenderContext::enforce_incomplete_gate`] for the override and the
/// documented false-positive shapes.
pub fn incomplete_reason(stripped: &str) -> Option<IncompleteReason> {
    let lines = meaningful_lines(stripped);
    let first = lines.first()?;
    if lines.len() == 1 && is_recognized_header(first) {
        return Some(IncompleteReason::HeaderOnly);
    }
    let last = lines.last()?;
    if ends_with_dangling_operator(last) {
        return Some(IncompleteReason::DanglingOperator);
    }
    if odd_unescaped_quotes(last) {
        return Some(IncompleteReason::UnterminatedQuote);
    }
    None
}

/// Gate applied to the *original* caller source (directives stripped
/// first): returns the reason when the fence looks partial and the
/// context enforces the gate. See [`RenderContext::enforce_incomplete_gate`].
pub fn check_incomplete(source: &str, ctx: &RenderContext) -> Option<IncompleteReason> {
    if !ctx.enforce_incomplete_gate {
        return None;
    }
    let stripped = strip_source_directives(source);
    incomplete_reason(&stripped)
}

fn ends_with_dangling_operator(line: &str) -> bool {
    let t = line.trim_end();
    t.ends_with('>')
        || t.ends_with("--")
        || t.ends_with('|')
        || t.ends_with("x--")
        || t.ends_with("o--")
}

fn odd_unescaped_quotes(line: &str) -> bool {
    let mut count = 0usize;
    let mut prev = '\0';
    for c in line.chars() {
        if c == '"' && prev != '\\' {
            count += 1;
        }
        prev = c;
    }
    count % 2 == 1
}

/// Clamp `\rule{<dim>}{<dim>}` dimensions inside `$$…$$` spans to
/// ≤[`MAX_RULE_DIM_EM`]em by rewrite (D95). Returns the rewritten source
/// and how many dimensions were rewritten.
///
/// Covered dimension shapes: an optionally signed decimal (`12`, `1.5`,
/// `.5`) immediately followed by one of
/// `em ex pt pc bp in cm mm dd cc sp`. Absolute units convert at the
/// oracle's 16px em (`1in = 96px`, TeX pt = 1/72.27in); `ex` uses the
/// conventional ≈0.5em x-height ratio (overestimates, so it clamps on the
/// safe side). A rewritten dimension is emitted as `25em` (sign kept).
///
/// Documented uncovered forms (left byte-identical):
/// - unitless dimensions (`\rule{5}{5}` — invalid TeX, RaTeX rejects);
/// - macro/expression dimensions (`\rule{\w}{1em}`, `1em+2pt`);
/// - `\rule` outside `$$…$$` spans, and inside an unclosed `$$` (pele's
///   `/\$\$(.+?)\$\$/g` never matches those either, `mermaid-render.ts:20`);
/// - the oracle's second `maxSize` component (300em total-height bound),
///   which lives inside Temml's layout; per-dimension 25em is the spike
///   duty and strictly tighter for `\rule` boxes.
pub fn clamp_rule_dims(src: &str) -> (String, usize) {
    let mut out = String::with_capacity(src.len());
    let mut clamped = 0usize;
    let mut rest = src;
    loop {
        let Some(open) = rest.find("$$") else {
            out.push_str(rest);
            break;
        };
        let after_open = &rest[open + 2..];
        let Some(close) = after_open.find("$$") else {
            // Unclosed span: pele never treats it as TeX; leave untouched.
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..open + 2]);
        let (rewritten, n) = clamp_rules_in_span(&after_open[..close]);
        clamped += n;
        out.push_str(&rewritten);
        out.push_str("$$");
        rest = &after_open[close + 2..];
    }
    (out, clamped)
}

/// Em-per-unit factors for `\rule` dimension conversion (see
/// [`clamp_rule_dims`] docs for the reference sizes).
fn unit_factor_em(unit: &str) -> Option<f64> {
    Some(match unit {
        "em" => 1.0,
        "ex" => 0.5,
        "pt" => 96.0 / 72.27 / 16.0,
        "pc" => 12.0 * 96.0 / 72.27 / 16.0,
        "bp" => (96.0 / 72.0) / 16.0,
        "in" => 96.0 / 16.0,
        "cm" => 96.0 / 2.54 / 16.0,
        "mm" => 96.0 / 25.4 / 16.0,
        "dd" => 1.07 * 96.0 / 72.27 / 16.0,
        "cc" => 12.0 * 1.07 * 96.0 / 72.27 / 16.0,
        "sp" => 96.0 / 72.27 / 16.0 / 65536.0,
        _ => return None,
    })
}

fn clamp_rules_in_span(span: &str) -> (String, usize) {
    let mut out = String::with_capacity(span.len());
    let mut clamped = 0usize;
    let mut rest = span;
    loop {
        let Some(at) = rest.find("\\rule") else {
            out.push_str(rest);
            break;
        };
        let after_cmd = &rest[at + 5..];
        match parse_rule_dims(after_cmd) {
            Some((dim1, dim2, consumed)) => {
                out.push_str(&rest[..at]);
                out.push_str("\\rule{");
                out.push_str(&clamp_dim(dim1, &mut clamped));
                out.push_str("}{");
                out.push_str(&clamp_dim(dim2, &mut clamped));
                out.push('}');
                rest = &after_cmd[consumed..];
            }
            None => {
                // Not a `<dim><dim>` shape we cover: copy through the
                // command name and keep scanning after it.
                out.push_str(&rest[..at + 5]);
                rest = after_cmd;
            }
        }
    }
    (out, clamped)
}

/// One parsed dimension: raw text (unit included) and signed value.
struct Dim<'a> {
    raw: &'a str,
    value: f64,
    unit: &'a str,
}

/// Parse `{<dim>} {<dim>}` (whitespace tolerated) at the start of `s`.
/// Returns both dims and bytes consumed (including braces/spaces).
fn parse_rule_dims(s: &str) -> Option<(Dim<'_>, Dim<'_>, usize)> {
    let (d1, n1) = parse_braced_dim(s)?;
    let between = &s[n1..];
    let ws = between.len() - between.trim_start().len();
    let (d2, n2) = parse_braced_dim(&s[n1 + ws..])?;
    Some((
        Dim {
            raw: d1.0,
            value: d1.1,
            unit: d1.2,
        },
        Dim {
            raw: d2.0,
            value: d2.1,
            unit: d2.2,
        },
        n1 + ws + n2,
    ))
}

/// Parse `{<number><unit>}`; returns (raw_inner, value, unit, consumed).
fn parse_braced_dim(s: &str) -> Option<((&str, f64, &str), usize)> {
    let inner_start = s.strip_prefix('{')?;
    let close = inner_start.find('}')?;
    let inner = &inner_start[..close];
    let value = parse_dim_value(inner)?;
    let (num_len, _) = value;
    let (raw_num, unit) = inner.split_at(num_len);
    let v: f64 = raw_num.parse().ok()?;
    Some(((inner, v, unit), close + 2))
}

/// Recognize `<sign>? (<digits>[.<digits>] | .<digits>) <letters>` at the
/// start of `inner`, returning (number byte len, unit). The unit must be a
/// known `\rule` unit so macro-ish contents stay uncovered.
fn parse_dim_value(inner: &str) -> Option<(usize, &str)> {
    let bytes = inner.as_bytes();
    let mut i = 0;
    if i < bytes.len() && (bytes[i] == b'-' || bytes[i] == b'+') {
        i += 1;
    }
    let digits_start = i;
    let mut seen_digit = false;
    let mut seen_dot = false;
    while i < bytes.len() {
        match bytes[i] {
            b'0'..=b'9' => {
                seen_digit = true;
                i += 1;
            }
            b'.' if !seen_dot => {
                seen_dot = true;
                i += 1;
            }
            _ => break,
        }
    }
    if !seen_digit || i == digits_start {
        return None;
    }
    let unit = &inner[i..];
    unit_factor_em(unit)?;
    Some((i, unit))
}

fn clamp_dim(dim: Dim<'_>, clamped: &mut usize) -> String {
    let Some(factor) = unit_factor_em(dim.unit) else {
        return dim.raw.to_string();
    };
    let em = dim.value * factor;
    if em.abs() > MAX_RULE_DIM_EM {
        *clamped += 1;
        if dim.value < 0.0 {
            "-25em".to_string()
        } else {
            "25em".to_string()
        }
    } else {
        dim.raw.to_string()
    }
}

fn yaml_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Synthesized frontmatter for `recipe` + house `theme` (spike duty 1/4).
/// Always carries the font-size pin so `fontSize: 16` holds on every
/// family (`mermaid-render.ts:45`).
fn synthesize_frontmatter(recipe: Recipe, theme: &MermaidTheme, ctx: &RenderContext) -> String {
    let mut fm = String::from("---\nconfig:\n");
    match recipe {
        Recipe::Flowchart => {
            fm.push_str("  layout: dagre\n  look: classic\n  htmlLabels: false\n  flowchart:\n    htmlLabels: false\n    curve: linear\n");
        }
        Recipe::SequenceClassic => {
            fm.push_str("  look: classic\n  theme: default\n");
        }
        Recipe::Plain => {}
    }
    if theme.has_variables() {
        fm.push_str("  themeVariables:\n");
        let mut var = |key: &str, val: &str| {
            if !val.is_empty() {
                fm.push_str(&format!("    {key}: {}\n", yaml_quote(val)));
            }
        };
        var("background", &theme.bg);
        var("primaryColor", &theme.surface);
        // MERMAID-CONTRAST (VIS probe 10 Dec 2026, /tmp/opencode/lh-vis/
        // REPORT.md §6): merman's compact flowchart scene fills nodes from
        // `themeVariables.mainBkg` (merman-render-flow `fill_color` →
        // `CompatibilityBinding.main_bkg`), NOT from `primaryColor` — with
        // only primaryColor authored, the fill resolves to staged white
        // (255,255,255) on every theme, so dark-theme labels (fg
        // near-white) vanish. Emitting mainBkg = surface fixes both the
        // DrawList and outlined routes (shared prepared source) with
        // viewBox-identical geometry (bisected against merman 0.12.0 /
        // render-flow 0.12.2: `theme: base|default|dark` also derives a
        // fill but changes height 495→505, so no theme switch is added).
        var("mainBkg", &theme.surface);
        var("secondaryColor", &theme.surface_alt);
        var("primaryTextColor", &theme.fg);
        var("textColor", &theme.fg);
        var("lineColor", &theme.line);
        var("primaryBorderColor", &theme.accent);
        var("fontFamily", &theme.font);
    }
    let font_size = ctx.effective_font_size();
    let font_size = if font_size.fract() == 0.0 && font_size <= 1000.0 {
        font_size as u32
    } else {
        16
    };
    fm.push_str(&format!("  fontSize: {font_size}\n---\n"));
    fm
}

/// Full preparation pipeline (strip → clamp → synthesize). The header is
/// read from the stripped body before synthesis so recipe selection never
/// sees our own frontmatter.
pub fn prepare(source: &str, theme: &MermaidTheme, ctx: &RenderContext) -> PreparedSource {
    let stripped = strip_source_directives(source);
    let header = meaningful_lines(&stripped).first().map(|l| l.to_string());
    let recipe = header
        .as_deref()
        .map(recipe_for_header)
        .unwrap_or(Recipe::Plain);
    let (body, clamped) = clamp_rule_dims(&stripped);
    let text = format!("{}{}", synthesize_frontmatter(recipe, theme, ctx), body);
    PreparedSource {
        text,
        body,
        recipe,
        header,
        clamped_rules: clamped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_frontmatter_and_init() {
        // parity: spec/spikes/merman.md:162 — dark config/init must not flip
        let fm = "---\ntitle: T\nconfig:\n  theme: dark\n---\nflowchart LR\nA --> B";
        assert_eq!(strip_frontmatter(fm), "flowchart LR\nA --> B");
        let init = "%%{init: {\"theme\": \"dark\"}}%%\nflowchart LR\nA --> B";
        assert_eq!(strip_init_directives(init), "flowchart LR\nA --> B");
        // Multi-line init JSON.
        let multi = "%%{init: {\n  \"theme\": \"dark\"\n}}%%\nflowchart LR\nA --> B";
        assert_eq!(strip_init_directives(multi), "flowchart LR\nA --> B");
        // Non-init directives survive.
        let wrap = "%%{wrap}%%\nflowchart LR\nA --> B";
        assert!(strip_init_directives(wrap).contains("%%{wrap}%%"));
        // Unclosed frontmatter left alone for merman to judge.
        let unclosed = "---\nconfig:\n  theme: dark\nflowchart LR\nA --> B";
        assert_eq!(strip_frontmatter(unclosed), unclosed);
    }

    #[test]
    fn clamps_rule_dims_inside_tex_only() {
        // parity: learnharness/components/mermaid-render.ts:56 maxSize [25,300];
        // spec/spikes/merman.md:165 — oracle emits \rule{9999em}{9999em} shapes.
        let src = "flowchart LR\nA[\"$$\\rule{9999em}{30em}$$ x \\rule{99em}{1em}\"]";
        let (out, n) = clamp_rule_dims(src);
        assert_eq!(n, 2);
        assert!(out.contains("\\rule{25em}{25em}"), "{out}");
        // Outside $$…$$ untouched.
        assert!(out.contains("x \\rule{99em}{1em}"), "{out}");
        // Small dims untouched; absolute units convert (400pt ≈ 33.2em).
        let (out, n) = clamp_rule_dims("$$\\rule{10em}{1em}$$ $$\\rule{400pt}{200mm}$$");
        assert_eq!(n, 2, "{out}");
        assert!(out.contains("\\rule{10em}{1em}"), "{out}");
        assert!(out.contains("\\rule{25em}{25em}"), "{out}");
        // ex at 0.5em: 60ex = 30em → clamped; 40ex = 20em kept.
        let (out, n) = clamp_rule_dims("$$\\rule{60ex}{40ex}$$");
        assert_eq!(n, 1, "{out}");
        assert!(out.contains("\\rule{25em}{40ex}"), "{out}");
        // Negative oversize keeps its sign; unclosed $$ untouched.
        let (out, n) = clamp_rule_dims("$$\\rule{-99em}{1em}$$");
        assert_eq!(n, 1);
        assert!(out.contains("\\rule{-25em}{1em}"), "{out}");
        let src = "$$\\rule{99em}{1em}";
        let (out, n) = clamp_rule_dims(src);
        assert_eq!(n, 0);
        assert_eq!(out, src);
        // Unitless / macro dims uncovered, left byte-identical.
        let (out, n) = clamp_rule_dims("$$\\rule{5}{1em}$$ $$\\rule{\\w}{1em}$$");
        assert_eq!(n, 0, "{out}");
    }

    #[test]
    fn incomplete_gate_shapes() {
        assert_eq!(
            incomplete_reason("flowchart LR\n"),
            Some(IncompleteReason::HeaderOnly)
        );
        assert_eq!(
            incomplete_reason("flowchart LR\nA -->"),
            Some(IncompleteReason::DanglingOperator)
        );
        assert_eq!(
            incomplete_reason("sequenceDiagram\nA->>"),
            Some(IncompleteReason::DanglingOperator)
        );
        assert_eq!(
            incomplete_reason("flowchart LR\nA[\"unterminated"),
            Some(IncompleteReason::UnterminatedQuote)
        );
        assert_eq!(incomplete_reason(""), None);
        assert_eq!(incomplete_reason("not a diagram @@@\nA --> B"), None);
        assert_eq!(incomplete_reason("flowchart LR\nA --> B"), None);
    }

    #[test]
    fn prepare_synthesizes_recipes_and_theme() {
        let theme = MermaidTheme {
            surface: "#445566".into(),
            fg: "#778899".into(),
            ..MermaidTheme::default()
        };
        let ctx = RenderContext::default();
        // parity: spec/spikes/merman.md:96-105 — flowchart recipe flips
        // labels from foreignObject to <text> on the SVG path.
        let p = prepare(
            "%%{init: {\"theme\": \"dark\"}}%%\nflowchart LR\nA --> B",
            &theme,
            &ctx,
        );
        assert_eq!(p.recipe, Recipe::Flowchart);
        assert!(p.text.contains("layout: dagre"), "{}", p.text);
        assert!(p.text.contains("curve: linear"), "{}", p.text);
        assert!(p.text.contains("primaryColor: '#445566'"), "{}", p.text);
        // MERMAID-CONTRAST: node fill reads mainBkg, not primaryColor
        // (VIS probe 10 Dec 2026, /tmp/opencode/lh-vis/REPORT.md §6).
        assert!(p.text.contains("mainBkg: '#445566'"), "{}", p.text);
        assert!(p.text.contains("fontSize: 16"), "{}", p.text);
        assert!(!p.text.contains("dark"), "{}", p.text);
        assert_eq!(p.header.as_deref(), Some("flowchart LR"));

        let p = prepare("sequenceDiagram\nA->>B: Hi", &theme, &ctx);
        assert_eq!(p.recipe, Recipe::SequenceClassic);
        assert!(p.text.contains("look: classic"), "{}", p.text);

        let p = prepare("mindmap\n  root((x))", &theme, &ctx);
        assert_eq!(p.recipe, Recipe::Plain);
        assert!(!p.text.contains("look:"), "{}", p.text);
    }
}
