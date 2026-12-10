//! Contract tests: oracle `mermaid-render.ts` behaviors replayed against
//! `lh-ui-mermaid`, corpus shapes taken from the spike corpus
//! (`/tmp/opencode/merman-spike/corpus/corpus.json`, `spec/spikes/merman.md`).
//!
//! Note on "no href anywhere" assertions: they run over the *paintable
//! payload* (DrawList JSON value / outlined SVG), not over `Debug` of the
//! whole outcome — the outcome also retains the caller's exact source
//! (copy/Retry parity, as in `lh-ui-math`), and a click statement in that
//! source legitimately contains the substring `href` as authored text.
//! The contract is that no link *carrier* reaches the UI.

use lh_ui_mermaid::{
    render, IncompleteReason, MermaidCache, MermaidErrorKind, MermaidTheme, RenderContext,
    RenderOutcome, RenderRoute,
};

fn ctx() -> RenderContext {
    RenderContext::default()
}

fn theme() -> MermaidTheme {
    MermaidTheme::default()
}

/// The paintable payload as one string: DrawList JSON or outlined SVG.
fn payload(outcome: &RenderOutcome) -> String {
    match outcome.rendered() {
        Some(r) => {
            let mut s = String::new();
            if let Some(v) = &r.draw_list {
                s.push_str(&v.to_string());
            }
            if let Some(svg) = &r.outlined_svg {
                s.push_str(svg);
            }
            s
        }
        None => String::new(),
    }
}

fn rendered(source: &str) -> lh_ui_mermaid::RenderedDiagram {
    match render(source, &theme(), &ctx()) {
        RenderOutcome::Rendered(r) => *r,
        other => panic!(
            "expected Rendered for {source:?}, got {}",
            kind_name(&other)
        ),
    }
}

fn kind_name(o: &RenderOutcome) -> &'static str {
    match o {
        RenderOutcome::Rendered(_) => "Rendered",
        RenderOutcome::Error(_) => "Error",
        RenderOutcome::IncompleteFence { .. } => "IncompleteFence",
    }
}

fn assert_interactions_nulled(value: &serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(interaction) = map.get("interaction") {
                assert!(
                    interaction.is_null(),
                    "interaction must be null (D94): {interaction}"
                );
            }
            assert!(!map.contains_key("href"), "href key must be removed (D94)");
            for v in map.values() {
                assert_interactions_nulled(v);
            }
        }
        serde_json::Value::Array(items) => items.iter().for_each(assert_interactions_nulled),
        _ => {}
    }
}

// parity: learnharness/tests/render-md-blocks.test.tsx oracle literals via
// spec/spikes/merman.md corpus (O-graphTD etc.) — spec 06 §2.10
#[test]
fn flowchart_td_renders_via_draw_list() {
    let r = rendered("graph TD\nA --> B");
    assert_eq!(r.route, RenderRoute::DrawList);
    assert!(r.view_box.width > 0.0 && r.view_box.height > 0.0);
    let dl = r.draw_list.as_ref().expect("draw_list present");
    assert_interactions_nulled(dl);
    // Holder cap: em = naturalWidth / 16 (md-blocks.tsx:166,185).
    assert!((r.holder_em() - r.view_box.width / 16.0).abs() < 1e-9);
}

#[test]
fn flowchart_lr_renders() {
    // parity: learnharness/docs/architecture.md:25-37 (spike corpus O-arch25 shape)
    let r = rendered("flowchart LR\nA[Start] --> B[Done]\nB --> C{Cond}\nC --> D[End]");
    assert_eq!(r.route, RenderRoute::DrawList);
    assert!(r.view_box.width > 100.0);
}

#[test]
fn sequence_renders() {
    // parity: learnharness/tests/host-markdown.test.tsx:171 (O-host-seq); spec 06 §2.10
    let r = rendered("sequenceDiagram\nAlice->>Bob: Hello\nBob-->>Alice: Hi");
    assert_eq!(r.route, RenderRoute::DrawList);
    assert!(r.view_box.width > 0.0);
}

#[test]
fn class_renders() {
    let r = rendered("classDiagram\nclass Animal\nAnimal : +int age\nclass Dog\nAnimal <|-- Dog");
    assert_eq!(r.route, RenderRoute::DrawList);
}

#[test]
fn state_renders() {
    let r = rendered("stateDiagram-v2\n[*] --> Still\nStill --> [*]");
    assert!(r.view_box.width > 0.0);
}

#[test]
fn er_renders() {
    let r = rendered("erDiagram\nCUSTOMER ||--o{ ORDER : places\nORDER ||--|{ ITEM : contains");
    assert!(r.view_box.width > 0.0);
}

#[test]
fn mindmap_uses_outlined_route() {
    // parity: spec/spikes/merman.md:93-94,187-190 — mindmap has no compact
    // DrawList renderer in 0.12.0; outlined-SVG is the GPUI-safe route.
    let r = rendered("mindmap\n  root((mind))\n    A\n    B");
    assert_eq!(r.route, RenderRoute::OutlinedSvg);
    let svg = r.outlined_svg.as_deref().expect("outlined svg present");
    let lower = svg.to_lowercase();
    assert!(!lower.contains("<a "), "outlined svg must carry no anchor");
    assert!(!lower.contains("href="));
    assert!(!lower.contains("<foreignobject"));
    assert!(!lower.contains("<text"));
    assert!(svg.contains("<path"));
    assert!(r.view_box.width > 0.0);
}

#[test]
fn block_and_sankey_render_via_outlined() {
    // parity: spec/spikes/merman.md:93-94 — block/sankey share mindmap's
    // missing compact renderer.
    for src in [
        "block-beta\ncolumns 2\nA B\nC D",
        "sankey-beta\nA,B,10\nB,C,5",
    ] {
        let r = rendered(src);
        assert_eq!(r.route, RenderRoute::OutlinedSvg, "{src}");
    }
}

#[test]
fn init_dark_is_stripped() {
    // parity: learnharness/components/mermaid-render.ts:16-17 — upstream
    // %%{init}%% directives ignored in favor of house tokens; D93.
    // Spike measured merman honoring init (30.2k→12.1k flip).
    let plain = rendered("flowchart LR\nA --> B");
    let with_init = rendered(
        "%%{init: {\"theme\": \"dark\", \"themeVariables\": {\"background\": \"#ff0000\", \"primaryColor\": \"#00ff00\"}}}%%\nflowchart LR\nA --> B",
    );
    assert_eq!(plain.prepared_source, with_init.prepared_source);
    let p = payload(&RenderOutcome::Rendered(Box::new(with_init)));
    assert!(!p.to_lowercase().contains("#ff0000"), "{p}");
    assert!(!p.to_lowercase().contains("#00ff00"), "{p}");
}

#[test]
fn frontmatter_config_is_stripped() {
    // parity: D93 — oracle pele ignores frontmatter config; merman honors
    // it natively (spike C-frontmatter-config dark flip).
    let plain = rendered("flowchart LR\nA --> B");
    let with_fm = rendered("---\ntitle: T\nconfig:\n  theme: dark\n---\nflowchart LR\nA --> B");
    assert_eq!(plain.prepared_source, with_fm.prepared_source);
}

#[test]
fn click_links_are_nulled() {
    // parity: learnharness/components/mermaid-render.ts:47 — links:false;
    // D94. Spike measured merman emitting xlink:href + DrawList href.
    let outcome = render(
        "flowchart LR\nA[\"x\"] --> B\nclick A href \"https://example.invalid/\" \"tip\"",
        &theme(),
        &ctx(),
    );
    let p = payload(&outcome);
    assert!(!p.contains("example.invalid"), "link URL leaked: {p}");
    assert!(!p.contains("\"href\""), "href carrier leaked: {p}");
    if let Some(r) = outcome.rendered() {
        if let Some(dl) = &r.draw_list {
            assert_interactions_nulled(dl);
        }
    } else {
        panic!("click chart should render, got {}", kind_name(&outcome));
    }
}

#[test]
fn img_label_carries_no_image_or_link() {
    // parity: learnharness/components/mermaid-render.ts:46 — images:false;
    // D94. The label text itself is painted as text (inert data), but no
    // image/link carrier may exist in the payload.
    let outcome = render(
        "flowchart LR\nA[\"<img src=https://example.invalid/x.png>\"] --> B",
        &theme(),
        &ctx(),
    );
    assert!(outcome.is_rendered(), "got {}", kind_name(&outcome));
    let p = payload(&outcome).to_lowercase();
    assert!(!p.contains("\"href\""), "{p}");
    assert!(!p.contains("<image"), "{p}");
    assert!(!p.contains("xlink:href"), "{p}");
}

#[test]
fn rule_9999em_is_clamped_sane() {
    // parity: learnharness/tests/render-md-blocks.test.tsx:109-110 — the
    // oracle asserts the clamped 25em; D95. Spike: unclamped merman
    // produced a 140034px viewBox on the plain path.
    let r = rendered("flowchart LR\nA[\"$$\\rule{9999em}{9999em}$$\"]");
    assert!(
        r.prepared_source.contains("\\rule{25em}{25em}"),
        "{}",
        r.prepared_source
    );
    assert!(!r.prepared_source.contains("9999em"));
    assert!(
        r.view_box.width < 5000.0,
        "viewBox insane: {:?}",
        r.view_box
    );
}

#[test]
fn rule_30em_clamps_to_25em() {
    let r = rendered("flowchart LR\nA[\"$$\\rule{30em}{1em}$$\"] --> B");
    assert!(
        r.prepared_source.contains("\\rule{25em}{1em}"),
        "{}",
        r.prepared_source
    );
}

#[test]
fn invalid_syntax_is_typed_error() {
    // parity: learnharness/components/md-blocks.tsx:176 — error →
    // MermaidError card; D96 message replacement.
    let outcome = render("not a diagram @@@\nA --> B", &theme(), &ctx());
    let err = outcome.error().expect("typed error");
    assert!(
        matches!(
            err.kind,
            MermaidErrorKind::NoDiagram | MermaidErrorKind::Parse
        ),
        "{err:?}"
    );
    assert!(!err.message.is_empty());
    assert_eq!(err.source, "not a diagram @@@\nA --> B");
}

#[test]
fn empty_and_comment_only_are_errors_not_incomplete() {
    for src in ["", "%% just a comment\n"] {
        let outcome = render(src, &theme(), &ctx());
        assert!(
            outcome.error().is_some(),
            "{src:?} -> {}",
            kind_name(&outcome)
        );
    }
}

#[test]
fn incomplete_shapes_return_incomplete_fence() {
    // parity: learnharness/components/md-blocks.tsx:151 — incomplete
    // fence while streaming → skeleton, no doomed parse (spec 06 §2.10).
    let cases: [(&str, IncompleteReason); 3] = [
        ("flowchart LR\n", IncompleteReason::HeaderOnly),
        ("flowchart LR\nA --> ", IncompleteReason::DanglingOperator),
        (
            "flowchart LR\nA[\"unterminated",
            IncompleteReason::UnterminatedQuote,
        ),
    ];
    for (src, reason) in cases {
        let outcome = render(src, &theme(), &ctx());
        assert_eq!(outcome.incomplete_reason(), Some(reason), "{src:?}");
        assert_eq!(outcome.source(), src);
    }
}

#[test]
fn tex_label_renders_typeset_not_literal() {
    // parity: learnharness/components/mermaid-render.ts:50-57,138-159 —
    // valid $$…$$ compiles (RaTeX here); no literal TeX leaks (D96 shape).
    let outcome = render(
        "flowchart LR\nA[\"$$\\frac{a}{b}$$\"] --> B",
        &theme(),
        &ctx(),
    );
    assert!(outcome.is_rendered(), "got {}", kind_name(&outcome));
    let p = payload(&outcome);
    assert!(!p.contains("frac"), "literal TeX leaked into payload: {p}");
    assert!(!p.contains("$$"), "literal $$ leaked into payload: {p}");
}

#[test]
fn blocked_tex_falls_back_to_literal_text() {
    // parity: learnharness/components/mermaid-render.ts:29,54-55 —
    // trust:false + throwOnError → literal $$…$$ fallback, diagram still
    // renders (D90/D96 shapes).
    let outcome = render(
        "flowchart LR\nA[\"$$\\includegraphics{https://example.invalid/x.png}$$\"]",
        &theme(),
        &ctx(),
    );
    assert!(outcome.is_rendered(), "got {}", kind_name(&outcome));
    let p = payload(&outcome);
    assert!(
        p.contains("includegraphics"),
        "literal fallback text missing from payload: {p}"
    );
    assert!(!p.contains("\"href\""), "{p}");
    assert!(!p.contains("<img"), "{p}");
}

#[test]
fn xss_tex_carries_no_script_tag() {
    // parity: learnharness/tests/light-surfaces.test.tsx XSS shape via
    // spike (spec/spikes/merman.md:144-146).
    let outcome = render(
        "flowchart LR\nA[\"$$\\text{</math><script>alert(1)</script>}$$\"]",
        &theme(),
        &ctx(),
    );
    assert!(outcome.is_rendered(), "got {}", kind_name(&outcome));
    let p = payload(&outcome).to_lowercase();
    assert!(!p.contains("<script"), "{p}");
    assert!(!p.contains("alert(1)"), "{p}");
}

#[test]
fn theme_tokens_reach_preparation_and_payload() {
    // parity: spec/spikes/merman.md:168 — custom themeVariables hexes
    // appear verbatim; classic viewBox invariant across themes.
    let custom = MermaidTheme {
        surface: "#445566".into(),
        fg: "#778899".into(),
        line: "#aabbcc".into(),
        ..MermaidTheme::default()
    };
    let src = "flowchart LR\nA[Start] --> B[Done]";
    let plain = render(src, &theme(), &ctx());
    let themed = render(src, &custom, &ctx());
    let (pr, tr) = (
        plain.rendered().expect("plain renders"),
        themed.rendered().expect("themed renders"),
    );
    assert!(
        tr.prepared_source.contains("primaryColor: '#445566'"),
        "{}",
        tr.prepared_source
    );
    assert_ne!(payload(&plain), payload(&themed), "theme must change paint");
    // No geometry jump across themes (spike-verified invariant).
    assert_eq!(pr.view_box, tr.view_box);
}

#[test]
fn cache_hits_evicts_and_keys_theme() {
    let cache = MermaidCache::new(2);
    let src = "flowchart LR\nA[One] --> B";
    let first = cache.render(src, &theme(), &ctx());
    let second = cache.render(src, &theme(), &ctx());
    assert!(std::sync::Arc::ptr_eq(&first, &second));
    cache.render("flowchart LR\nA[Two] --> B", &theme(), &ctx());
    // Recency: [src1, src2]; touch src1 then insert src3 evicts src2.
    cache.render(src, &theme(), &ctx());
    cache.render("flowchart LR\nA[Three] --> B", &theme(), &ctx());
    let stats = cache.stats();
    assert_eq!(stats.len, 2);
    assert_eq!(stats.evictions, 1);
    assert!(stats.hits >= 2);
    // Theme is part of the key.
    let custom = MermaidTheme {
        surface: "#445566".into(),
        ..MermaidTheme::default()
    };
    let themed = cache.render(src, &custom, &ctx());
    assert!(!std::sync::Arc::ptr_eq(&themed, &first));
}

#[test]
fn truncations_never_panic() {
    // parity: spec/spikes/merman.md:75-76 — 0 panics over the corpus;
    // merman errors are typed. Ten arbitrary cuts of one valid diagram
    // must each produce some typed outcome.
    let valid = "flowchart LR\nA[Start $$x^2$$] --> B[Done]\nB --> C{Cond}\nC --> D[End]";
    let cuts: Vec<usize> = valid
        .char_indices()
        .map(|(i, _)| i)
        .step_by(7)
        .take(10)
        .collect();
    assert_eq!(cuts.len(), 10);
    for cut in cuts {
        let src = &valid[..cut];
        let outcome = render(src, &theme(), &ctx());
        // Exhaustive match: every truncation lands in a typed arm.
        match &outcome {
            RenderOutcome::Rendered(_) => {}
            RenderOutcome::Error(_) => {}
            RenderOutcome::IncompleteFence { .. } => {}
        }
    }
}
