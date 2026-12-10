//! Rendering: route selection, interaction nulling, and error mapping.
//!
//! Routing (spike `spec/spikes/merman.md:187-192`, task contract):
//! 1. **DrawList first** on the prepared source (synthesized classic
//!    frontmatter per family). Every group `interaction` is nulled and
//!    every `href` key removed before storage (D94, oracle
//!    `links:false` — `mermaid-render.ts:47`).
//! 2. **Outlined-SVG** when DrawList admission fails for a non-parse
//!    reason (no compact renderer for the family: mindmap/block/sankey).
//!    The bundled-font renderer is built once; output is paths only and
//!    must pass a fail-closed anchor/image/foreignObject scan before it
//!    is exposed (D94, `images:false`/`links:false`).
//! 3. **Error** otherwise. Parse/`NoDiagram` failures are definitive —
//!    outlined would fail identically, so they short-circuit to the
//!    `MermaidError` shape. Classic/native SVG is *never* a route in v1:
//!    it is the only output shape that can carry anchors, `<img>`, and
//!    `foreignObject` HTML (spike §Contract verdicts), and the task
//!    contract forbids a svg-with-anchor outcome.
//!
//! parity:
//! - `learnharness/components/mermaid-render.ts:43-48` — `fontSize:16`,
//!   `images:false`, `links:false` pinned host options.
//! - `spec/spikes/merman.md:76` — 0 panics across 71 corpus cases × all
//!   routes (spike wrapped calls in `catch_unwind` defensively); this
//!   wrapper relies on merman's typed `RenderError` and pins the
//!   no-panic claim with truncation tests in `tests/contract.rs`.
//! - Deviation D94/D96 rows in `spec/parity-deviations.md`.

use std::sync::OnceLock;

use merman::{LayoutBackend, OperationControl, RenderError, Renderer};
use serde_json::Value;

use crate::error::{DiagnosticSpan, MermaidError, MermaidErrorKind};
use crate::outcome::{RenderOutcome, RenderRoute, RenderedDiagram, ViewBox};
use crate::prepare::{check_incomplete as gate_check, prepare, PreparedSource};
use crate::theme::{MermaidTheme, RenderContext};

fn plain_renderer() -> &'static Renderer {
    static RENDERER: OnceLock<Renderer> = OnceLock::new();
    RENDERER.get_or_init(Renderer::new)
}

fn build_outlined_renderer() -> Result<Renderer, String> {
    // Upstream example recipe (`merman-0.12.0/examples/render_outlined_svg.rs`):
    // bundled Cousine fonts + Dagre default layout (spike duty 6).
    let fonts = merman::svg::export::NativeFontContext::from_font_bytes(
        merman::svg::export::bundled_font_data(),
        Default::default(),
        &OperationControl::new(),
    )
    .map_err(|e| format!("bundled font context: {e:?}"))?;
    Renderer::builder()
        .with_default_layout(LayoutBackend::Dagre)
        .with_native_font_context(fonts)
        .map_err(|e| format!("outlined renderer fonts: {e:?}"))?
        .build()
        .map_err(|e| format!("outlined renderer build: {e:?}"))
}

fn outlined_renderer() -> &'static Result<Renderer, String> {
    static RENDERER: OnceLock<Result<Renderer, String>> = OnceLock::new();
    RENDERER.get_or_init(build_outlined_renderer)
}

/// Render one fence body. Infailable at this boundary: every failure is a
/// typed [`RenderOutcome::Error`] or [`RenderOutcome::IncompleteFence`].
///
/// parity: `learnharness/components/mermaid-render.ts:134-168` —
/// `renderMermaid` never throws; it returns `{svg, error}`.
pub fn render(source: &str, theme: &MermaidTheme, ctx: &RenderContext) -> RenderOutcome {
    if let Some(reason) = gate_check(source, ctx) {
        return RenderOutcome::IncompleteFence {
            source: source.to_string(),
            reason,
        };
    }
    let prepared = prepare(source, theme, ctx);
    render_prepared(source, &prepared, ctx)
}

/// Route a prepared source through DrawList → outlined-SVG → error.
/// Shared by [`render`] and the cache (which keys on prepared text).
pub(crate) fn render_prepared(
    source: &str,
    prepared: &PreparedSource,
    ctx: &RenderContext,
) -> RenderOutcome {
    let font_size = ctx.effective_font_size();
    // Blocked/invalid TeX stays on the DrawList route as literal
    // source-text items — the oracle shape (invalid TeX → literal
    // `$$…$$`, diagram still renders; `mermaid-render.ts:29`). Without
    // this, merman's Strict default rejects the whole chart and the
    // wrapper would degrade to outlined glyphs for one bad label.
    // `with_expand_markers(true)` (spike spec/spikes/mermaid-gpui.md §2/§9.2,
    // measured: markers=0, arrowheads + surface-contrast edge overlays baked
    // into ordinary path items) removes the replay-side marker placer from
    // the GPUI layer entirely; bake happens inside merman before the
    // wrapper's interaction nulling, which still sees group `interaction`.
    let request = plain_renderer()
        .default_draw_list_request()
        .with_native_math_fallback(merman::svg::NativeMathFallbackPolicy::FallbackToSourceText)
        .with_expand_markers(true);
    match plain_renderer().render_draw_list_json_with(
        &prepared.text,
        request,
        OperationControl::new(),
    ) {
        Ok(json) => draw_list_outcome(source, prepared, &json, font_size),
        Err(draw_err) if is_definitive(&draw_err) => {
            RenderOutcome::Error(from_merman(source, &prepared.text, draw_err))
        }
        Err(draw_err) => outlined_outcome(source, prepared, font_size, &draw_err),
    }
}

fn draw_list_outcome(
    source: &str,
    prepared: &PreparedSource,
    json: &str,
    font_size: f64,
) -> RenderOutcome {
    let mut value: Value = match serde_json::from_str(json) {
        Ok(v) => v,
        Err(e) => {
            return RenderOutcome::Error(MermaidError::new(
                source.to_string(),
                prepared.text.clone(),
                format!("draw-list JSON parse failed: {e}"),
                MermaidErrorKind::Internal,
            ));
        }
    };
    null_interactions(&mut value);
    let view_box = match view_box_from_draw_list(&value) {
        Some(vb) => vb,
        None => {
            return RenderOutcome::Error(MermaidError::new(
                source.to_string(),
                prepared.text.clone(),
                "draw-list payload carries no viewport.viewBox".to_string(),
                MermaidErrorKind::Internal,
            ));
        }
    };
    let family = value
        .get("family")
        .and_then(Value::as_str)
        .map(str::to_string);
    // Typed parse at the render seam (spike §9.1): `DrawList::from_json`
    // validates schemaVersion/geometry/refs over the *nulled* payload, so
    // the typed form can never carry an interaction either. A validation
    // failure is a typed error card, never a panic.
    let nulled_json = match serde_json::to_string(&value) {
        Ok(s) => s,
        Err(e) => {
            return RenderOutcome::Error(MermaidError::new(
                source.to_string(),
                prepared.text.clone(),
                format!("draw-list JSON serialize failed: {e}"),
                MermaidErrorKind::Internal,
            ));
        }
    };
    let typed = match merman::draw_list::DrawList::from_json(&nulled_json) {
        Ok(d) => d,
        Err(e) => {
            return RenderOutcome::Error(MermaidError::new(
                source.to_string(),
                prepared.text.clone(),
                format!("draw-list typed parse failed: {e:?}"),
                MermaidErrorKind::Internal,
            ));
        }
    };
    RenderOutcome::Rendered(Box::new(RenderedDiagram {
        source: source.to_string(),
        prepared_source: prepared.text.clone(),
        route: RenderRoute::DrawList,
        draw_list: Some(value),
        draw_list_typed: Some(typed),
        outlined_svg: None,
        family,
        view_box,
        font_size,
    }))
}

fn outlined_outcome(
    source: &str,
    prepared: &PreparedSource,
    font_size: f64,
    draw_err: &RenderError,
) -> RenderOutcome {
    let combined = |tail: String| {
        RenderOutcome::Error(MermaidError::new(
            source.to_string(),
            prepared.text.clone(),
            format!("draw-list route failed ({draw_err}); {tail}"),
            MermaidErrorKind::Unsupported,
        ))
    };
    match outlined_renderer() {
        Err(init_err) => combined(format!("outlined-svg renderer unavailable: {init_err}")),
        Ok(renderer) => match renderer.render_outlined_svg(&prepared.text) {
            Ok(out) => {
                let svg = out.svg().to_string();
                if let Some(banned) = outlined_safety_violation(&svg) {
                    return combined(format!(
                        "outlined-svg output failed safety scan ({banned} present); refusing to expose it"
                    ));
                }
                match view_box_from_svg(&svg) {
                    Some(view_box) => RenderOutcome::Rendered(Box::new(RenderedDiagram {
                        source: source.to_string(),
                        prepared_source: prepared.text.clone(),
                        route: RenderRoute::OutlinedSvg,
                        draw_list: None,
                        draw_list_typed: None,
                        outlined_svg: Some(svg),
                        family: prepared
                            .header
                            .as_deref()
                            .map(|h| h.split_whitespace().next().unwrap_or("").to_string())
                            .filter(|w| !w.is_empty()),
                        view_box,
                        font_size,
                    })),
                    None => {
                        combined("outlined-svg output carries no parseable viewBox".to_string())
                    }
                }
            }
            Err(e2) if is_definitive(&e2) => {
                RenderOutcome::Error(from_merman(source, &prepared.text, e2))
            }
            Err(e2) => combined(format!("outlined-svg route failed ({e2})")),
        },
    }
}

/// Parse/NoDiagram are properties of the source, not the route: trying
/// another route cannot succeed, so they map straight to the error card.
fn is_definitive(err: &RenderError) -> bool {
    matches!(err, RenderError::NoDiagram | RenderError::Parse(_))
}

/// Map a merman failure onto the oracle-shaped [`MermaidError`] (D96).
fn from_merman(source: &str, prepared: &str, err: RenderError) -> MermaidError {
    let mut error = match &err {
        RenderError::NoDiagram => MermaidError::new(
            source.to_string(),
            prepared.to_string(),
            "no Mermaid diagram detected".to_string(),
            MermaidErrorKind::NoDiagram,
        ),
        RenderError::Parse(diag) => {
            let details = diag.terminal_diagnostic_details();
            let kind = match diag.class() {
                merman::TerminalDiagnosticClass::ResourceLimit => MermaidErrorKind::ResourceLimit,
                merman::TerminalDiagnosticClass::Parse => MermaidErrorKind::Parse,
                _ => MermaidErrorKind::Internal,
            };
            let mut e = MermaidError::new(
                source.to_string(),
                prepared.to_string(),
                diag.terminal_safe_message(),
                kind,
            );
            if !details.code.is_empty() {
                e.code = Some(details.code);
            }
            e.diagram_type = details.diagram_type;
            e.span = details.span.map(|s| DiagnosticSpan {
                start: s.start,
                end: s.end,
            });
            e
        }
        RenderError::ResourceLimitExceeded(_) => MermaidError::new(
            source.to_string(),
            prepared.to_string(),
            err.to_string(),
            MermaidErrorKind::ResourceLimit,
        ),
        RenderError::Svg(_) | RenderError::Export(_) | RenderError::UnsupportedTarget(_) => {
            MermaidError::new(
                source.to_string(),
                prepared.to_string(),
                err.to_string(),
                MermaidErrorKind::Unsupported,
            )
        }
        _ => MermaidError::new(
            source.to_string(),
            prepared.to_string(),
            err.to_string(),
            MermaidErrorKind::Internal,
        ),
    };
    error.prepared_source = prepared.to_string();
    error
}

/// D94: null every DrawList `interaction` (the only href/tooltip carrier
/// in the v1 schema) and remove any stray `href` key at any depth, so no
/// link can reach the UI through a payload. Label *text* that merely
/// contains the word "href" is a string value, not a key, and survives.
fn null_interactions(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if map.contains_key("interaction") {
                map.insert("interaction".to_string(), Value::Null);
            }
            map.remove("href");
            for v in map.values_mut() {
                null_interactions(v);
            }
        }
        Value::Array(items) => {
            for item in items {
                null_interactions(item);
            }
        }
        _ => {}
    }
}

fn view_box_from_draw_list(value: &Value) -> Option<ViewBox> {
    let vb = value.get("viewport")?.get("viewBox")?;
    Some(ViewBox {
        x: vb.get("x")?.as_f64()?,
        y: vb.get("y")?.as_f64()?,
        width: vb.get("width")?.as_f64()?,
        height: vb.get("height")?.as_f64()?,
    })
}

fn view_box_from_svg(svg: &str) -> Option<ViewBox> {
    let at = svg.find("viewBox")?;
    let rest = &svg[at..];
    let quote = rest.chars().find(|c| *c == '"' || *c == '\'')?;
    let start = rest.find(quote)? + 1;
    let end = rest[start..].find(quote)? + start;
    let nums: Vec<f64> = rest[start..end]
        .split_whitespace()
        .filter_map(|t| t.parse().ok())
        .collect();
    if nums.len() == 4 {
        Some(ViewBox {
            x: nums[0],
            y: nums[1],
            width: nums[2],
            height: nums[3],
        })
    } else {
        None
    }
}

/// Fail-closed scan for the outlined route (D94): outlined SVG is paths
/// only by construction (spike measured 0 `<a>`/`href`/`<img>`/
/// `<foreignObject>`/`<text>`), but anything smuggling a carrier back in
/// is refused rather than exposed. Returns the offending marker.
fn outlined_safety_violation(svg: &str) -> Option<&'static str> {
    let lower = svg.to_lowercase();
    [
        "<a ",
        "<a>",
        "href=",
        "<img",
        "<image",
        "<foreignobject",
        "<script",
        "javascript:",
    ]
    .into_iter()
    .find(|banned| lower.contains(banned))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prepare::IncompleteReason;
    use crate::theme::MermaidTheme;
    use serde_json::json;

    #[test]
    fn interactions_are_nulled_at_any_depth() {
        let mut v = json!({
            "groups": [
                {"interaction": {"href": "https://example.invalid/", "tooltip": "tip"}, "items": []},
                {"interaction": null, "items": [{"kind": "text", "text": "the word href in a label"}]}
            ],
            "nested": {"href": "https://example.invalid/"}
        });
        null_interactions(&mut v);
        let s = v.to_string();
        assert!(!s.contains("example.invalid"), "{s}");
        assert!(!s.contains("\"href\""), "{s}");
        // Label text containing the word survives (it is not a carrier).
        assert!(s.contains("the word href in a label"), "{s}");
        assert_eq!(v["groups"][0]["interaction"], Value::Null);
    }

    #[test]
    fn outlined_scan_refuses_carriers() {
        assert!(outlined_safety_violation("<svg><path d=\"M0 0\"/></svg>").is_none());
        assert!(outlined_safety_violation("<svg><a xlink:href=\"x\"/></svg>").is_some());
        assert!(outlined_safety_violation("<svg><foreignObject/></svg>").is_some());
    }

    #[test]
    fn viewbox_parsing() {
        let svg = "<svg viewBox=\"0 0 196 78.4\" width=\"196\">";
        let vb = view_box_from_svg(svg).unwrap();
        assert_eq!(vb.width, 196.0);
        assert_eq!(vb.height, 78.4);
        assert!(view_box_from_svg("<svg>").is_none());
    }

    #[test]
    fn incomplete_gate_is_checked_before_rendering() {
        // parity: spec/spikes/merman.md:80-81 — header-only must not reach
        // merman (it renders an empty 16x16 diagram there).
        let out = render(
            "flowchart LR\n",
            &MermaidTheme::default(),
            &RenderContext::default(),
        );
        assert_eq!(out.incomplete_reason(), Some(IncompleteReason::HeaderOnly));
        // Override lets merman decide (settled content): empty render or
        // a typed error, but never IncompleteFence.
        let ctx = RenderContext {
            enforce_incomplete_gate: false,
            ..RenderContext::default()
        };
        let out = render("flowchart LR\nA -->", &MermaidTheme::default(), &ctx);
        assert!(!out.is_incomplete());
    }

    #[test]
    fn typed_draw_list_present_and_markers_baked() {
        // parity: spec/spikes/mermaid-gpui.md §2/§9.1/§9.2 — with
        // expand_markers(true) markers=0 and arrowheads bake into paths
        // (flowchart probe: 4 shafts become 8 path items); the typed form
        // validates and carries no interaction (D94).
        let src = "flowchart LR\n  A[Start] --> B{Decision?}\n  B -->|Yes| C[Process]\n  B -->|No| D[End]\n  C --> D\n  click C href \"https://example.invalid/\" \"tip\"";
        let out = render(src, &MermaidTheme::default(), &RenderContext::default());
        let r = out.rendered().expect("flowchart renders");
        let typed = r.draw_list_typed.as_ref().expect("typed draw list present");
        assert!(
            typed.markers().is_empty(),
            "markers must be baked (spike §2)"
        );
        assert_eq!(typed.schema_version(), 1);
        let value = r.draw_list.as_ref().expect("value draw list kept");
        assert_eq!(
            value["markers"].as_array().map(Vec::len),
            Some(0),
            "value markers must be baked too"
        );
        let mut path_items = 0usize;
        for group in typed.groups() {
            assert!(
                group.interaction.is_none(),
                "typed interactions nulled (D94)"
            );
            for item in &group.items {
                if let merman::draw_list::DrawItem::Path(path) = item {
                    path_items += 1;
                    assert_eq!(path.start_marker, None, "start markers baked");
                    assert_eq!(path.end_marker, None, "end markers baked");
                }
            }
        }
        // 4 edge shafts + 4 baked heads (spike §2 measured 4→8).
        assert!(
            path_items >= 8,
            "expected baked heads, got {path_items} paths"
        );
    }

    #[test]
    fn outlined_route_takes_surface_fill_from_main_bkg() {
        // parity: spec/spikes/merman.md — VIS probe 10 Dec 2026,
        // /tmp/opencode/lh-vis/REPORT.md §6 (MERMAID-CONTRAST). The outlined
        // route shares the prepared source, so the surface `mainBkg` must
        // reach its node fills too (bisected: classic theme staging derives
        // mainBkg=white/#ECECFF from primaryColor alone — never the surface).
        let theme = MermaidTheme {
            surface: "#1a1d23".into(),
            fg: "#e8edf5".into(),
            ..MermaidTheme::default()
        };
        let src = "flowchart TD\n    A[Start] --> B{Math ok?}\n    B -->|yes| C[Render block]\n    B -->|no| D[Fallback text]\n    C --> E[Done]";
        let prepared = crate::prepare::prepare(src, &theme, &RenderContext::default());
        assert!(
            prepared.text.contains("mainBkg: '#1a1d23'"),
            "{}",
            prepared.text
        );
        let renderer = outlined_renderer().as_ref().expect("outlined renderer");
        let out = renderer
            .render_outlined_svg(&prepared.text)
            .expect("flowchart renders outlined for comparison");
        let svg = out.svg().to_lowercase();
        assert!(
            svg.contains("#1a1d23"),
            "outlined node fill must be the surface token: {:.300}",
            out.svg()
        );
    }

    #[test]
    fn outlined_route_carries_no_typed_draw_list() {
        let out = render(
            "mindmap\n  root((mind))\n    A\n    B",
            &MermaidTheme::default(),
            &RenderContext::default(),
        );
        let r = out.rendered().expect("mindmap renders outlined");
        assert_eq!(r.route, RenderRoute::OutlinedSvg);
        assert!(r.draw_list.is_none());
        assert!(r.draw_list_typed.is_none());
    }

    fn prepared_stub() -> PreparedSource {
        PreparedSource {
            text: "flowchart LR\nA --> B".into(),
            body: "flowchart LR\nA --> B".into(),
            recipe: crate::prepare::Recipe::Plain,
            header: None,
            clamped_rules: 0,
        }
    }

    #[test]
    fn typed_parse_failures_become_typed_errors_not_panics() {
        // parity: spec/spikes/mermaid-gpui.md §9.1 — DrawList::from_json
        // validation failures at the render seam map to RenderOutcome::Error.
        let base = |over: &str| -> String {
            format!(
                r#"{{"schemaVersion":1,"family":"flowchart","viewport":{{"viewBox":{{"x":0.0,"y":0.0,"width":100.0,"height":50.0}},"width":100.0,"height":50.0,"canvas":null}},"metadata":{{"title":null,"description":null}},"markers":[],"groups":[{over}],"edgeLayers":{{"clips":[],"paths":[]}}}}"#
            )
        };
        // Unknown item kind: serde rejects at from_json — typed error.
        let unknown = base(
            r#"{"id":null,"role":"node","effects":null,"interaction":null,"items":[{"kind":"mystery"}]}"#,
        );
        let out = draw_list_outcome("flowchart LR\nA --> B", &prepared_stub(), &unknown, 16.0);
        match &out {
            RenderOutcome::Error(e) => {
                assert_eq!(e.kind, MermaidErrorKind::Internal);
                assert!(e.message.contains("typed parse failed"), "{}", e.message);
            }
            other => panic!("expected typed Error, got {other:?}"),
        }
        // Wrong schemaVersion: rejected the same way.
        let wrong_version =
            base(r#"{"id":null,"role":"node","effects":null,"interaction":null,"items":[]}"#)
                .replace("\"schemaVersion\":1", "\"schemaVersion\":99");
        let out = draw_list_outcome(
            "flowchart LR\nA --> B",
            &prepared_stub(),
            &wrong_version,
            16.0,
        );
        assert!(matches!(out, RenderOutcome::Error(_)), "{out:?}");
        // A valid minimal payload parses typed (empty groups are admitted
        // by merman's validator; if a future validator tightens this, the
        // assertion below still holds as a typed error, never a panic —
        // so only assert no-panic here via the match).
        let valid = base(
            r#"{"id":null,"role":"node","effects":null,"interaction":{"href":"https://example.invalid/"},"items":[]}"#,
        );
        let out = draw_list_outcome("flowchart LR\nA --> B", &prepared_stub(), &valid, 16.0);
        match &out {
            RenderOutcome::Rendered(r) => {
                let typed = r.draw_list_typed.as_ref().expect("typed present");
                assert!(
                    typed.groups().iter().all(|g| g.interaction.is_none()),
                    "interaction nulled before typed parse (D94)"
                );
            }
            RenderOutcome::Error(_) | RenderOutcome::IncompleteFence { .. } => {}
        }
    }
}
