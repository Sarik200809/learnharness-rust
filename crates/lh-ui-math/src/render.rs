//! Parse → layout → display-list, with literal fallback and the size clamp.
//!
//! Call sequence reused from the spike harness
//! (`/tmp/opencode/math-spike/ratex-harness/src/main.rs:18-29`): `parse` →
//! `layout` (`MathStyle::Display`/`Text` by mode) → `validate_layout` →
//! `to_display_list`.
//!
//! Security/robustness posture (deviations D90/D91/D92, `spec/spikes/math.md`):
//! - No `catch_unwind`: RaTeX itself returns `Err` on adversarial input —
//!   0 panics across all 180 spike cases; recursive `\def` →
//!   expansion-budget error; 60-deep nesting → recursion-limit error.
//!   Verified again by this crate's tests.
//! - `\includegraphics`/`\input`/`\write18` are parse-rejected by RaTeX →
//!   `Literal`. `\href` renders its label only; its URL argument never
//!   reaches a `DisplayItem` (no carrier exists). `\htmlClass`/`\htmlStyle`/
//!   `\htmlId`/`\url` render content as plain glyphs, attributes dropped.
//! - Size clamp (D91): post-layout check on the `DisplayList` — reject
//!   width > 300em or height+depth > 300em (or any non-finite dimension).
//!   A pre-layout `\rule` text scan was rejected as fragile: dimensions can
//!   hide behind macros, unit conversions (pt/mm/ex), and non-`\rule`
//!   inflators (`\raisebox`, `\scalebox`, `\smash` inverses); the post-layout
//!   box is the one number every path funnels through. `validate_layout`
//!   runs first so item-count DoS is bounded before conversion; the clamp
//!   then bounds geometry. The 300em ceiling mirrors the oracle's own
//!   mermaid-path cap (`learnharness/components/mermaid-render.ts:56`,
//!   `maxSize: [25, 300]`); only the ceiling is taken — the 25em floor would
//!   distort small rules and is not a bound.

use ratex_types::MathStyle;

use crate::error::MathError;
use crate::outcome::{DisplayMode, LiteralMath, RenderOutcome, RenderedMath};

/// Maximum allowed box width, and maximum allowed height+depth, in em.
/// parity: `learnharness/components/mermaid-render.ts:56` — Temml
/// `maxSize: [25, 300]` on the mermaid path (ceiling only, see module docs).
pub const MAX_BOX_DIM_EM: f64 = 300.0;

/// Render one TeX span. Never fails: any parse/layout/clamp failure returns
/// [`RenderOutcome::Literal`] with the exact source preserved.
pub fn render(tex: &str, mode: DisplayMode) -> RenderOutcome {
    match try_render(tex, mode) {
        Ok(rendered) => RenderOutcome::Rendered(rendered),
        Err(error) => RenderOutcome::Literal(LiteralMath {
            tex: tex.to_string(),
            display_mode: mode,
            error,
        }),
    }
}

/// Render one TeX span, returning the typed error instead of falling back.
pub fn try_render(tex: &str, mode: DisplayMode) -> Result<RenderedMath, MathError> {
    let ast = ratex_parser::parse(tex).map_err(|e| MathError::Parse {
        message: e.message,
        position: e.loc.map(|loc| loc.start),
    })?;
    let style = match mode {
        DisplayMode::Display => MathStyle::Display,
        DisplayMode::Inline => MathStyle::Text,
    };
    let opts = ratex_layout::LayoutOptions {
        style,
        ..Default::default()
    };
    let tree = ratex_layout::layout(&ast, &opts);
    ratex_layout::validate_layout(&tree).map_err(|message| MathError::Layout { message })?;
    let display_list = ratex_layout::to_display_list(&tree);
    check_size(&display_list)?;
    Ok(RenderedMath {
        tex: tex.to_string(),
        display_mode: mode,
        display_list,
    })
}

/// Post-layout dimension clamp (D91). Non-finite dimensions are oversize:
/// NaN comparisons would otherwise slip past a plain `>` check.
fn check_size(list: &ratex_types::DisplayList) -> Result<(), MathError> {
    let total_height = list.height + list.depth;
    let oversize = |dim: f64| !dim.is_finite() || dim > MAX_BOX_DIM_EM;
    if oversize(list.width) || oversize(total_height) {
        return Err(MathError::Oversize {
            width_em: list.width,
            height_em: list.height,
            depth_em: list.depth,
            limit_em: MAX_BOX_DIM_EM,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_boundary() {
        let list = |w: f64, h: f64, d: f64| ratex_types::DisplayList {
            items: vec![],
            width: w,
            height: h,
            depth: d,
        };
        assert!(check_size(&list(300.0, 300.0, 0.0)).is_ok());
        assert!(matches!(
            check_size(&list(300.1, 0.0, 0.0)),
            Err(MathError::Oversize { .. })
        ));
        assert!(matches!(
            check_size(&list(0.0, 200.0, 100.1)),
            Err(MathError::Oversize { .. })
        ));
        assert!(matches!(
            check_size(&list(f64::NAN, 0.0, 0.0)),
            Err(MathError::Oversize { .. })
        ));
        assert!(matches!(
            check_size(&list(0.0, f64::INFINITY, 0.0)),
            Err(MathError::Oversize { .. })
        ));
    }
}
