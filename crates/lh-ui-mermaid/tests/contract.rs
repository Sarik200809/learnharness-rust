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

/// VIS probe chart (`/tmp/opencode/lh-vis/REPORT.md` §4/§6): the exact
/// flowchart whose dark-theme nodes rendered white-on-white.
const VIS_PROBE: &str = "flowchart TD\n    A[Start] --> B{Math ok?}\n    B -->|yes| C[Render block]\n    B -->|no| D[Fallback text]\n    C --> E[Done]";

fn dark_theme() -> MermaidTheme {
    // Dark `--card`/`--foreground` shape: near-black bg, dark surface,
    // near-white fg (VIS pixel probe: text srgb(232,237,245)).
    MermaidTheme {
        bg: "#101216".into(),
        fg: "#e8edf5".into(),
        muted: "#8d94a3".into(),
        line: "#3a4152".into(),
        surface: "#1a1d23".into(),
        surface_alt: "#22262f".into(),
        border: "#333a47".into(),
        accent: "#7aa2f7".into(),
        font: "sans-serif".into(),
        ..MermaidTheme::default()
    }
}

fn light_theme() -> MermaidTheme {
    MermaidTheme {
        bg: "#ffffff".into(),
        fg: "#1a1d23".into(),
        muted: "#6b7280".into(),
        line: "#9aa3b2".into(),
        surface: "#f2f4f8".into(),
        surface_alt: "#e8ecf2".into(),
        border: "#c9cfda".into(),
        accent: "#3366cc".into(),
        font: "sans-serif".into(),
        ..MermaidTheme::default()
    }
}

fn rgb(c: lh_ui_mermaid::draw_list::DrawColor) -> (u8, u8, u8) {
    (
        c.red.round() as u8,
        c.green.round() as u8,
        c.blue.round() as u8,
    )
}

/// Every filled paint color on `DrawRole::Node` shape items, in order.
fn node_shape_fills(r: &lh_ui_mermaid::RenderedDiagram) -> Vec<(u8, u8, u8)> {
    use lh_ui_mermaid::draw_list::{DrawItem, DrawRole};
    let typed = r.draw_list_typed.as_ref().expect("typed draw list");
    let mut fills = Vec::new();
    for group in typed.groups() {
        if group.role != DrawRole::Node {
            continue;
        }
        for item in &group.items {
            let paint = match item {
                DrawItem::Rect { paint, .. }
                | DrawItem::Circle { paint, .. }
                | DrawItem::Ellipse { paint, .. }
                | DrawItem::Polygon { paint, .. } => Some(paint),
                DrawItem::Path(p) => Some(&p.paint),
                DrawItem::WindowedPath { path, .. } => Some(&path.paint),
                DrawItem::Text(_) | DrawItem::TextRuns(_) => None,
            };
            if let Some(fill) = paint.and_then(|p| p.fill) {
                fills.push(rgb(fill));
            }
        }
    }
    fills
}

/// Every text fill color on `DrawRole::Node` text items, in order.
fn node_text_fills(r: &lh_ui_mermaid::RenderedDiagram) -> Vec<(u8, u8, u8)> {
    use lh_ui_mermaid::draw_list::{DrawItem, DrawRole};
    let typed = r.draw_list_typed.as_ref().expect("typed draw list");
    let mut fills = Vec::new();
    for group in typed.groups() {
        if group.role != DrawRole::Node {
            continue;
        }
        for item in &group.items {
            match item {
                DrawItem::Text(t) => fills.push(rgb(t.style.fill)),
                DrawItem::TextRuns(runs) => fills.push(rgb(runs.style.fill)),
                _ => {}
            }
        }
    }
    fills
}

#[test]
fn dark_theme_flowchart_nodes_fill_with_surface_not_white() {
    // parity: spec/spikes/merman.md — VIS probe 10 Dec 2026,
    // /tmp/opencode/lh-vis/REPORT.md §6. Regression: on the dark theme the
    // DrawList node fill was srgb(255,255,255) against fg
    // srgb(232,237,245) (≈1.15:1, labels invisible) because the wrapper
    // authored only `primaryColor`, which merman's compact flowchart
    // scene ignores for node fill (it reads `themeVariables.mainBkg`).
    let r = match render(VIS_PROBE, &dark_theme(), &ctx()) {
        RenderOutcome::Rendered(r) => *r,
        other => panic!("expected Rendered, got {}", kind_name(&other)),
    };
    assert_eq!(r.route, RenderRoute::DrawList);
    assert!(
        r.prepared_source.contains("mainBkg: '#1a1d23'"),
        "{}",
        r.prepared_source
    );
    let fills = node_shape_fills(&r);
    assert!(!fills.is_empty(), "expected filled node shapes");
    assert!(
        fills.iter().all(|&f| f == (0x1a, 0x1d, 0x23)),
        "dark node fill must be the surface token #1a1d23, got {fills:?}"
    );
    assert!(
        !fills.contains(&(255, 255, 255)),
        "dark node fill must not be white (VIS §6 defect): {fills:?}"
    );
    let texts = node_text_fills(&r);
    assert!(!texts.is_empty(), "expected node labels");
    assert!(
        texts.iter().all(|&f| f == (232, 237, 245)),
        "dark node text must be the fg token #e8edf5, got {texts:?}"
    );
    assert_interactions_nulled(r.draw_list.as_ref().expect("draw_list present"));
}

#[test]
fn light_theme_flowchart_fill_is_surface_and_geometry_matches_dark() {
    // parity: spec/spikes/merman.md — VIS probe 10 Dec 2026,
    // /tmp/opencode/lh-vis/REPORT.md §6. Light theme keeps working (fill
    // follows the light surface token, dark text on it) and themeVariables
    // must not move geometry: light/dark/default viewBoxes are identical
    // for the same source.
    let dark = match render(VIS_PROBE, &dark_theme(), &ctx()) {
        RenderOutcome::Rendered(r) => *r,
        other => panic!("expected Rendered, got {}", kind_name(&other)),
    };
    let light = match render(VIS_PROBE, &light_theme(), &ctx()) {
        RenderOutcome::Rendered(r) => *r,
        other => panic!("expected Rendered, got {}", kind_name(&other)),
    };
    let fills = node_shape_fills(&light);
    assert!(!fills.is_empty(), "expected filled node shapes");
    assert!(
        fills.iter().all(|&f| f == (0xf2, 0xf4, 0xf8)),
        "light node fill must be the surface token #f2f4f8, got {fills:?}"
    );
    let texts = node_text_fills(&light);
    assert!(
        texts.iter().all(|&f| f == (0x1a, 0x1d, 0x23)),
        "light node text must be the fg token #1a1d23, got {texts:?}"
    );
    assert_eq!(
        dark.view_box, light.view_box,
        "viewBox must not change across themes (spike invariant)"
    );
    let plain = match render(VIS_PROBE, &theme(), &ctx()) {
        RenderOutcome::Rendered(r) => *r,
        other => panic!("expected Rendered, got {}", kind_name(&other)),
    };
    assert_eq!(
        plain.view_box, dark.view_box,
        "viewBox must not change vs the unthemed render"
    );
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
