//! Render outcomes: what the UI paints for one mermaid fence.
//!
//! parity:
//! - `learnharness/components/mermaid-render.ts:65` —
//!   `DiagramRenderResult = { svg, error: null } | { svg: null, error }`;
//!   here the success arm is a renderer-agnostic payload (DrawList JSON
//!   value or outlined SVG) instead of a DOM SVG string, and the error arm
//!   is [`MermaidError`] for the `MermaidError` + Retry card
//!   (`components/md-blocks.tsx:176`, `components/mermaid-error.tsx:13-49`).
//! - `learnharness/components/md-blocks.tsx:151,168-174` (spike
//!   `spec/spikes/merman.md:17`) — incomplete fence while streaming shows a
//!   spinner skeleton, never a doomed parse: [`RenderOutcome::IncompleteFence`].
//! - `components/md-blocks.tsx:166,185` — holder cap `em = naturalWidth/16`:
//!   [`RenderedDiagram::holder_em`].
//! - Deviation D94 (`spec/parity-deviations.md`): no outcome variant carries
//!   an anchor. DrawList interactions are nulled before storage; outlined
//!   SVG (paths only, links dropped by construction) is the only SVG this
//!   crate exposes, and only after a fail-closed safety scan. Classic/
//!   native `<foreignObject>` SVG — the route that can carry `<a href>`,
//!   `<img>`, and scripts — is never exposed in v1.

use serde_json::Value;

use crate::error::MermaidError;
use crate::prepare::IncompleteReason;

/// Which internal route produced a [`RenderedDiagram`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderRoute {
    /// Merman `DrawList` v1 (compact JSON, interactions nulled). The
    /// GPUI-replayable payload; carries math as typed items.
    DrawList,
    /// Outlined SVG (glyph paths only) for families without a compact
    /// renderer (mindmap/block/sankey per spike `spec/spikes/merman.md:93-94,187-190`).
    /// Downstream rasterizes it (e.g. resvg pixmap); it contains no
    /// anchors, images, `<foreignObject>`, or `<text>` by construction.
    OutlinedSvg,
}

/// Diagram-coordinate bounds (`viewBox`) of a rendered chart.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewBox {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// A successfully rendered chart. Exactly one of `draw_list` /
/// `outlined_svg` is `Some`, matching `route`.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderedDiagram {
    /// Exact caller source (never rewritten) — copy/retry parity.
    pub source: String,
    /// Source actually fed to merman (see [`crate::prepare`]).
    pub prepared_source: String,
    pub route: RenderRoute,
    /// Merman DrawList v1 as a JSON value with every group `interaction`
    /// nulled and every `href` key removed (D94, `links:false`). Schema:
    /// `{schemaVersion, family, viewport:{viewBox,width,height,canvas},
    /// metadata, markers, groups, edgeLayers}`.
    pub draw_list: Option<Value>,
    /// The same nulled payload as merman's typed [`merman::draw_list::DrawList`]
    /// (spike `spec/spikes/mermaid-gpui.md` §9.1): parsed once at the render
    /// seam via `DrawList::from_json`, which validates schema/geometry/refs;
    /// a validation failure becomes a typed [`crate::RenderOutcome::Error`],
    /// never a panic. `Some` exactly when [`Self::draw_list`] is `Some`.
    /// GPUI replay matches exhaustively on this typed form; the `Value` is
    /// kept for back-compat/cache-key stability and payload inspection.
    pub draw_list_typed: Option<merman::draw_list::DrawList>,
    /// Outlined SVG (paths only). Present only on the
    /// [`RenderRoute::OutlinedSvg`] route; verified anchor/image/FO-free
    /// before storage (fail-closed scan in the render module).
    pub outlined_svg: Option<String>,
    /// Merman-reported diagram family (e.g. `"flowchart"`), when known.
    pub family: Option<String>,
    pub view_box: ViewBox,
    /// Font size the holder-em divisor was captured with.
    pub font_size: f64,
}

impl RenderedDiagram {
    /// Holder width cap in em: `viewBoxWidth / font_size` (oracle divisor
    /// 16, `components/md-blocks.tsx:166,185`). Non-finite geometry or a
    /// degenerate font size yields 0 rather than NaN/inf reaching layout.
    pub fn holder_em(&self) -> f64 {
        let divisor = if self.font_size.is_finite() && self.font_size > 0.0 {
            self.font_size
        } else {
            crate::theme::FONT_SIZE_PX
        };
        let width = if self.view_box.width.is_finite() {
            self.view_box.width
        } else {
            0.0
        };
        (width / divisor).max(0.0)
    }
}

/// The outcome of rendering one fence body. No GPUI types cross this
/// boundary.
#[derive(Debug, Clone, PartialEq)]
pub enum RenderOutcome {
    Rendered(Box<RenderedDiagram>),
    /// Parse/route failure → oracle `MermaidError` + Retry card.
    Error(MermaidError),
    /// Partial fence (streaming): the UI paints a skeleton and must not
    /// retry merman until the fence closes (spike duty 5). The exact
    /// caller source is retained for the eventual settled render.
    IncompleteFence {
        source: String,
        reason: IncompleteReason,
    },
}

impl RenderOutcome {
    /// Exact caller source, whichever variant (data-tex/copy parity).
    pub fn source(&self) -> &str {
        match self {
            RenderOutcome::Rendered(r) => &r.source,
            RenderOutcome::Error(e) => &e.source,
            RenderOutcome::IncompleteFence { source, .. } => source,
        }
    }

    pub fn is_rendered(&self) -> bool {
        matches!(self, RenderOutcome::Rendered(_))
    }

    pub fn is_incomplete(&self) -> bool {
        matches!(self, RenderOutcome::IncompleteFence { .. })
    }

    pub fn rendered(&self) -> Option<&RenderedDiagram> {
        match self {
            RenderOutcome::Rendered(r) => Some(r),
            _ => None,
        }
    }

    pub fn error(&self) -> Option<&MermaidError> {
        match self {
            RenderOutcome::Error(e) => Some(e),
            _ => None,
        }
    }

    pub fn incomplete_reason(&self) -> Option<IncompleteReason> {
        match self {
            RenderOutcome::IncompleteFence { reason, .. } => Some(*reason),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diagram(width: f64, font_size: f64) -> RenderedDiagram {
        RenderedDiagram {
            source: "flowchart LR\nA --> B".into(),
            prepared_source: String::new(),
            route: RenderRoute::DrawList,
            draw_list: Some(Value::Null),
            draw_list_typed: None,
            outlined_svg: None,
            family: Some("flowchart".into()),
            view_box: ViewBox {
                x: 0.0,
                y: 0.0,
                width,
                height: 10.0,
            },
            font_size,
        }
    }

    #[test]
    fn holder_em_divides_by_font_size() {
        // parity: components/md-blocks.tsx:166,185 — em = naturalWidth/16
        assert_eq!(diagram(320.0, 16.0).holder_em(), 20.0);
        assert_eq!(diagram(f64::NAN, 16.0).holder_em(), 0.0);
        assert_eq!(diagram(320.0, 0.0).holder_em(), 20.0);
    }
}
