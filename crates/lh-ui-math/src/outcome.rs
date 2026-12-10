//! Render outcomes: what the UI paints for one TeX span.
//!
//! parity:
//! - `learnharness/components/transcript-math.ts:46` — the oracle keeps the
//!   raw TeX source as `data-tex` on every rendered formula (copy affordance);
//!   both variants here retain the exact source string.
//! - `learnharness/components/mermaid-render.ts:29` — "Invalid or untrusted
//!   TeX falls back cleanly to literal `$$...$$` text" (spec 06 §2.10).
//! - `spec/spikes/math.md` §Security verdict — RaTeX's `DisplayItem` has
//!   exactly four variants (`GlyphPath`, `Line`, `Rect`, `Path`); there is no
//!   link/image/attribute carrier, so `\href` renders label-only and
//!   `\htmlClass` etc. drop attributes by construction (deviations D90/D92).

use ratex_types::DisplayList;

use crate::error::MathError;

/// Inline vs display math for one span.
///
/// parity: `components/transcript-math.ts:5` selects
/// `createMathPlugin({ singleDollarTextMath: true })` — `$…$` inline,
/// `$$…$$` display; the spike mapped display→`MathStyle::Display`,
/// inline→`MathStyle::Text` (`/tmp/opencode/math-spike/ratex-harness/src/main.rs:20`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DisplayMode {
    Inline,
    Display,
}

impl DisplayMode {
    pub fn is_display(self) -> bool {
        matches!(self, DisplayMode::Display)
    }

    pub fn from_bool(display: bool) -> Self {
        if display {
            DisplayMode::Display
        } else {
            DisplayMode::Inline
        }
    }
}

/// Baseline metrics of one formula, in em, height and depth separate so the
/// renderer can baseline-align inline math without a strut guess.
///
/// parity: `spec/spikes/math.md` §Heights — 2×2 `pmatrix` (display)
/// height 1.45 / depth 0.95; `\frac{a}{b}` (display) 1.108 / 0.686.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FormulaMetrics {
    pub width_em: f64,
    /// Above the baseline.
    pub height_em: f64,
    /// Below the baseline.
    pub depth_em: f64,
}

impl FormulaMetrics {
    pub fn from_display_list(list: &DisplayList) -> Self {
        Self {
            width_em: list.width,
            height_em: list.height,
            depth_em: list.depth,
        }
    }

    pub fn total_height_em(&self) -> f64 {
        self.height_em + self.depth_em
    }
}

/// A formula RaTeX laid out successfully. Carries the exact source TeX
/// (`data-tex` parity) and the renderer-agnostic display list in em.
#[derive(Debug, Clone)]
pub struct RenderedMath {
    /// Exact source TeX as passed in (never rewritten).
    pub tex: String,
    pub display_mode: DisplayMode,
    /// Flat drawing commands in em; baseline at `y = display_list.height`.
    pub display_list: DisplayList,
}

impl RenderedMath {
    pub fn metrics(&self) -> FormulaMetrics {
        FormulaMetrics::from_display_list(&self.display_list)
    }

    pub fn width_em(&self) -> f64 {
        self.display_list.width
    }

    pub fn height_em(&self) -> f64 {
        self.display_list.height
    }

    pub fn depth_em(&self) -> f64 {
        self.display_list.depth
    }

    pub fn total_height_em(&self) -> f64 {
        self.display_list.height + self.display_list.depth
    }
}

/// A formula that did not render: the UI paints the literal source instead.
///
/// parity: `learnharness/components/mermaid-render.ts:29,55` — invalid or
/// untrusted TeX (`throwOnError: true`) falls back to literal `$$…$$` text;
/// spec 06 §2.10 (Markdown rendering) keeps the source for copy either way.
#[derive(Debug, Clone)]
pub struct LiteralMath {
    /// Exact source TeX, byte-for-byte as passed in.
    pub tex: String,
    pub display_mode: DisplayMode,
    /// Why it fell back (parse/layout/oversize). For logging and tests; the
    /// UI does not show it inline.
    pub error: MathError,
}

impl LiteralMath {
    /// The literal text the UI paints: `$$tex$$` for display, `$tex$` for
    /// inline — the oracle fallback shape (`mermaid-render.ts:29`).
    pub fn fallback_text(&self) -> String {
        match self.display_mode {
            DisplayMode::Display => format!("$${}$$", self.tex),
            DisplayMode::Inline => format!("${}$", self.tex),
        }
    }
}

/// The outcome of rendering one TeX span. No UI types cross this boundary.
#[derive(Debug, Clone)]
pub enum RenderOutcome {
    Rendered(RenderedMath),
    Literal(LiteralMath),
}

impl RenderOutcome {
    /// Exact source TeX, whichever variant (data-tex parity).
    pub fn tex(&self) -> &str {
        match self {
            RenderOutcome::Rendered(r) => &r.tex,
            RenderOutcome::Literal(l) => &l.tex,
        }
    }

    pub fn display_mode(&self) -> DisplayMode {
        match self {
            RenderOutcome::Rendered(r) => r.display_mode,
            RenderOutcome::Literal(l) => l.display_mode,
        }
    }

    pub fn is_rendered(&self) -> bool {
        matches!(self, RenderOutcome::Rendered(_))
    }

    /// `Some(error)` iff this is the literal fallback.
    pub fn error(&self) -> Option<&MathError> {
        match self {
            RenderOutcome::Rendered(_) => None,
            RenderOutcome::Literal(l) => Some(&l.error),
        }
    }

    pub fn rendered(&self) -> Option<&RenderedMath> {
        match self {
            RenderOutcome::Rendered(r) => Some(r),
            RenderOutcome::Literal(_) => None,
        }
    }

    pub fn literal(&self) -> Option<&LiteralMath> {
        match self {
            RenderOutcome::Rendered(_) => None,
            RenderOutcome::Literal(l) => Some(l),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_text_wraps_by_mode() {
        let inline = LiteralMath {
            tex: "\\frac{a}{b".into(),
            display_mode: DisplayMode::Inline,
            error: MathError::Layout {
                message: "x".into(),
            },
        };
        assert_eq!(inline.fallback_text(), "$\\frac{a}{b$");
        let display = LiteralMath {
            display_mode: DisplayMode::Display,
            ..inline
        };
        assert_eq!(display.fallback_text(), "$$\\frac{a}{b$$");
        assert!(DisplayMode::from_bool(true).is_display());
        assert!(!DisplayMode::from_bool(false).is_display());
    }

    #[test]
    fn metrics_sum_height_and_depth() {
        let list = DisplayList {
            items: vec![],
            width: 1.5,
            height: 1.45,
            depth: 0.95,
        };
        let m = FormulaMetrics::from_display_list(&list);
        assert_eq!(m.total_height_em(), 2.4);
    }
}
