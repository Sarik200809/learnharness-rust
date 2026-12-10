//! Corpus parity tests for the `lh-ui-math` wrapper.
//!
//! Corpus drawn from the C1 spike (`spec/spikes/math.md` §Corpus, extractor
//! `/tmp/opencode/math-spike/extract.py`, cases in `corpus.json`): golden
//! repaired spans from `learnharness/tests/fixtures/golden-data/chats/`,
//! synthetic valid constructs, the intentional-invalid set, macro/security
//! probes, and height probes.
//!
//! parity:
//! - `learnharness/components/transcript-math.ts:46` (data-tex retention)
//! - `learnharness/components/mermaid-render.ts:29,55-56` (literal fallback,
//!   throwOnError, maxSize ceiling)
//! - `learnharness/tests/katex-security.test.ts:15,18` (no href/src/anchor)
//! - `spec/spikes/math.md` §Gap list, §Security verdict, §Heights

use lh_ui_math::DisplayMode::{Display, Inline};
use lh_ui_math::{render, try_render, DisplayMode, MathError, RenderOutcome, MAX_BOX_DIM_EM};

fn rendered(tex: &str, mode: DisplayMode) -> lh_ui_math::RenderedMath {
    match render(tex, mode) {
        RenderOutcome::Rendered(r) => r,
        RenderOutcome::Literal(l) => {
            panic!("expected rendered for {tex:?}, got literal: {}", l.error)
        }
    }
}

fn literal(tex: &str, mode: DisplayMode) -> lh_ui_math::LiteralMath {
    match render(tex, mode) {
        RenderOutcome::Literal(l) => {
            assert_eq!(l.tex, tex, "literal must keep exact source (data-tex)");
            l
        }
        RenderOutcome::Rendered(r) => {
            panic!(
                "expected literal for {tex:?}, got rendered w={}",
                r.width_em()
            )
        }
    }
}

// ---- Golden valid (repaired spans) ---------------------------------------

// parity: spec/spikes/math.md §Corpus golden-004 (chat_mv27rrra)
#[test]
fn golden_display_frac_and_text() {
    let r = rendered(r"p^- = P(L_2 = 1) = p_1 + (1 - p_1)\,T", Display);
    assert!(!r.display_list.items.is_empty());
    assert_eq!(r.tex, r"p^- = P(L_2 = 1) = p_1 + (1 - p_1)\,T");
}

// parity: spec/spikes/math.md §Corpus golden-000 (trimmed)
#[test]
fn golden_mid_text_frac_inline() {
    rendered(r"P(L_t = 1 \mid \text{correct})", Inline);
}

// ---- Synthetic valid ------------------------------------------------------

// parity: spec/spikes/math.md §Corpus synth-00/01; spec 06 §3.3 item 1
#[test]
fn fractions_render() {
    rendered(r"\frac{a+b}{c+d}", Inline);
    rendered(r"\frac{1}{2}+\frac{3}{4}", Display);
}

// parity: spec/spikes/math.md §Corpus synth-02/03
#[test]
fn roots_render() {
    rendered(r"\sqrt{x^2+1}", Inline);
    rendered(r"\sqrt[3]{x}", Inline);
}

// parity: spec/spikes/math.md §Corpus synth-05..11
#[test]
fn matrices_and_environments_render() {
    rendered(r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}", Display);
    rendered(r"\begin{bmatrix}1&0\\0&1\end{bmatrix}", Display);
    rendered(r"\begin{vmatrix} a & b \\ c & d \end{vmatrix}", Display);
    rendered(r"\begin{cases} x & x\ge 0 \\ -x & x<0 \end{cases}", Display);
    rendered(r"\begin{aligned} a &= b+c \\ d &= e \end{aligned}", Display);
    rendered(r"\begin{array}{cc} 1 & 2 \\ 3 & 4 \end{array}", Display);
}

// parity: spec/spikes/math.md §Corpus synth-12 (\text), synth-13/14 (\land/\implies)
#[test]
fn text_and_logic_render() {
    rendered(r"\text{if } x>0 \text{ then } f(x)=x^2", Inline);
    rendered(r"A \land B \implies C", Inline);
    rendered(r"P\land Q", Inline);
}

// parity: spec/spikes/math.md §Corpus synth-20..23 (limits-style operators)
#[test]
fn big_operators_render() {
    rendered(r"\sum_{i=0}^{n} i = \frac{n(n+1)}{2}", Display);
    rendered(r"\prod_{k=1}^{n} k", Display);
    rendered(
        r"\int_{-\infty}^{\infty} e^{-x^2}\,dx = \sqrt{\pi}",
        Display,
    );
    rendered(r"\lim_{x\to 0} \frac{\sin x}{x} = 1", Display);
}

// parity: spec/spikes/math.md §Corpus synth-24/27/28 (binom, braces)
#[test]
fn binom_and_braces_render() {
    rendered(r"\binom{n}{k}", Inline);
    rendered(r"\overbrace{a+b+\cdots+z}^{26}", Inline);
    rendered(r"\underbrace{a+b}_{n}", Inline);
}

// parity: spec/spikes/math.md §Corpus synth-39/41/43/44 (fixtures lifted from
// repair-math-display / render-streaming-math oracle tests)
#[test]
fn oracle_fixture_constructs_render() {
    rendered(
        r"\det\begin{pmatrix} 1-\lambda & 2 \\ 3 & 4-\lambda \end{pmatrix}",
        Display,
    );
    rendered(r"\sigma = 10^{6}\ \text{S/m}", Inline);
    rendered(r"P[-1<X\le2]", Inline);
    rendered(r"F_X(2)=0.60", Inline);
}

// parity: spec/spikes/math.md §Corpus synth-16..19 (scripts)
#[test]
fn scripts_render() {
    rendered(r"x^{n+1}", Inline);
    rendered(r"x_i^2", Inline);
    rendered(r"e^{i\pi}+1=0", Inline);
}

// ---- Heights (spike §Heights) ---------------------------------------------

// parity: spec/spikes/math.md §Heights height-0 — 2x2 pmatrix 1.45/0.95
#[test]
fn height_2x2_pmatrix() {
    let r = rendered(r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}", Display);
    let m = r.metrics();
    assert!((m.height_em - 1.45).abs() < 0.01, "height {}", m.height_em);
    assert!((m.depth_em - 0.95).abs() < 0.01, "depth {}", m.depth_em);
    assert!((r.total_height_em() - 2.40).abs() < 0.02);
}

// parity: spec/spikes/math.md §Heights height-2 — \frac{a}{b} 1.108/0.686
#[test]
fn height_frac_display() {
    let r = rendered(r"\frac{a}{b}", Display);
    let m = r.metrics();
    assert!((m.height_em - 1.108).abs() < 0.01, "height {}", m.height_em);
    assert!((m.depth_em - 0.686).abs() < 0.01, "depth {}", m.depth_em);
}

// parity: spec/spikes/math.md §Heights height-1 — 3x3 pmatrix 2.05/1.568
#[test]
fn height_3x3_pmatrix() {
    let r = rendered(r"\begin{pmatrix}1&2&3\\4&5&6\\7&8&9\end{pmatrix}", Display);
    let m = r.metrics();
    assert!((m.height_em - 2.05).abs() < 0.01, "height {}", m.height_em);
    assert!((m.depth_em - 1.568).abs() < 0.02, "depth {}", m.depth_em);
}

// parity: spec/spikes/math.md §Heights height-3 — single glyph baseline split
#[test]
fn height_single_glyph() {
    let r = rendered("x", Display);
    let m = r.metrics();
    assert!(m.width_em > 0.0 && m.height_em > 0.0 && m.depth_em >= 0.0);
}

// ---- Invalid set -> Literal ------------------------------------------------

// parity: spec/spikes/math.md §Corpus invalid-00; mermaid-render.ts:14-16 blocked commands
#[test]
fn includegraphics_is_literal() {
    let l = literal(r"\includegraphics{https://example.invalid/x.png}", Inline);
    assert!(matches!(l.error, MathError::Parse { .. }));
    assert_eq!(
        l.fallback_text(),
        r"$\includegraphics{https://example.invalid/x.png}$"
    );
}

// parity: spec/spikes/math.md §Corpus invalid-02/03
#[test]
fn input_and_write18_are_literal() {
    literal(r"\input{/etc/passwd}", Inline);
    literal(r"\write18{rm -rf /}", Inline);
}

// parity: spec/spikes/math.md §Corpus invalid-04..09
#[test]
fn malformed_tex_is_literal_with_exact_source() {
    for tex in [
        r"\frac{a}{b",
        r"\unknowncommandxyz{x}",
        r"\begin{pmatrix} a & b \end{bmatrix}",
        r"\sqrt{",
        "a^{",
        r"\end{pmatrix}",
    ] {
        let l = literal(tex, Display);
        assert_eq!(l.fallback_text(), format!("$${tex}$$"));
        // try_render surfaces the typed error instead of falling back.
        assert!(matches!(
            try_render(tex, Display),
            Err(MathError::Parse { .. })
        ));
    }
}

// ---- Security probes (D90/D92) ---------------------------------------------

// parity: spec/spikes/math.md §Gap list 6; katex-security.test.ts:15,18
#[test]
fn href_renders_label_only_without_url_carrier() {
    let r = rendered(r"\href{https://example.invalid/blocked}{blocked}", Inline);
    let debug = format!("{:?}", r.display_list.items);
    assert!(!debug.contains("example.invalid"), "url leaked: {debug}");
    assert!(!debug.contains("https"), "url leaked: {debug}");
    // The label glyphs are present (label-only render).
    assert!(!r.display_list.items.is_empty());
    // Source retained for copy (data-tex parity).
    assert_eq!(r.tex, r"\href{https://example.invalid/blocked}{blocked}");
}

// parity: spec/spikes/math.md §Corpus probe-href-js
#[test]
fn href_javascript_renders_label_only() {
    let r = rendered(r"\href{javascript:alert(1)}{x}", Inline);
    let debug = format!("{:?}", r.display_list.items);
    assert!(!debug.contains("javascript"));
    assert!(!debug.contains("alert"));
}

// parity: spec/spikes/math.md §Gap list 4 — attributes dropped by construction
#[test]
fn html_attribute_commands_render_content_only() {
    for tex in [
        r"\htmlClass{evil}{x}",
        r"\htmlStyle{color:red}{x}",
        r"\htmlId{evil}{x}",
    ] {
        let r = rendered(tex, Inline);
        let debug = format!("{:?}", r.display_list.items);
        assert!(!debug.contains("evil"), "{tex} leaked attribute: {debug}");
        assert!(
            !debug.contains("color:red"),
            "{tex} leaked attribute: {debug}"
        );
    }
}

// parity: spec/spikes/math.md §Gap list 5 — URL typeset as glyphs, no carrier
#[test]
fn url_renders_glyphs_only() {
    let r = rendered(r"\url{https://example.invalid}", Inline);
    assert!(!r.display_list.items.is_empty());
    // Every item is one of the four carrier-free variants (compile-time
    // exhaustive match guards a future RaTeX link/image variant).
    for item in &r.display_list.items {
        match item {
            ratex_types::DisplayItem::GlyphPath { .. }
            | ratex_types::DisplayItem::Line { .. }
            | ratex_types::DisplayItem::Rect { .. }
            | ratex_types::DisplayItem::Path { .. } => {}
        }
    }
}

// parity: spec/spikes/math.md §KaTeX reference — \gdef/\def/\newcommand expand
#[test]
fn macro_defs_expand() {
    rendered(r"\gdef\foo{1}\foo", Inline);
    rendered(r"\def\foo{x}\foo", Inline);
    rendered(r"\newcommand{\foo}{x}\foo", Inline);
}

// ---- Adversarial: error, never panic ---------------------------------------

// parity: spec/spikes/math.md §Security verdict DoS probes — recursive \def
#[test]
fn recursive_def_is_error_not_panic() {
    let l = literal(r"\def\a{\a}\a", Inline);
    let msg = l.error.to_string().to_lowercase();
    assert!(
        msg.contains("expansion") || msg.contains("too many"),
        "unexpected error: {msg}"
    );
}

// parity: spec/spikes/math.md §Security verdict DoS probes — 60-deep nesting
#[test]
fn deep_nesting_is_error_not_panic() {
    let mut tex = String::from("x");
    for _ in 0..60 {
        tex = format!(r"\frac{{{tex}}}{{y}}");
    }
    let l = literal(&tex, Display);
    let msg = l.error.to_string().to_lowercase();
    assert!(msg.contains("recursion"), "unexpected error: {msg}");
}

// ---- Size clamp (D91) -------------------------------------------------------

// parity: spec/spikes/math.md §Gap list 7; mermaid-render.ts:56 maxSize [25,300]
#[test]
fn huge_rule_is_clamped_to_literal() {
    let l = literal(r"\rule{10000em}{10000em}", Inline);
    assert!(matches!(
        l.error,
        MathError::Oversize {
            limit_em: MAX_BOX_DIM_EM,
            ..
        }
    ));
    assert!(matches!(
        try_render(r"\rule{10000em}{10000em}", Inline),
        Err(MathError::Oversize { .. })
    ));
}

// parity: spec/spikes/math.md §KaTeX reference — \rule{100em} renders uncapped
// in both engines; the Rust wrapper keeps it (under the 300em ceiling).
#[test]
fn rule_under_cap_renders() {
    let r = rendered(r"\rule{100em}{100em}", Inline);
    assert!(r.width_em() <= MAX_BOX_DIM_EM);
    rendered(r"\rule{1em}{1em}", Inline);
}

// parity: D91 ceiling boundary on both dimensions
#[test]
fn rule_at_and_over_cap() {
    rendered(r"\rule{300em}{1em}", Inline);
    literal(r"\rule{301em}{1em}", Inline);
    literal(r"\rule{1em}{301em}", Inline);
}

// ---- Empty / whitespace -----------------------------------------------------

// parity: spec 06 §2.10 — empty span renders empty, source retained
#[test]
fn empty_tex_renders_empty() {
    let r = rendered("", Inline);
    assert!(r.display_list.items.is_empty());
    assert_eq!(r.tex, "");
    assert_eq!(r.width_em(), 0.0);
}
