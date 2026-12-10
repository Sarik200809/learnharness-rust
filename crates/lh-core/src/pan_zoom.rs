//! Shared pan/zoom viewport math (pure). TS: `components/pan-zoom.ts`
//! (whole file, lines 1–55) — the "fit floor" semantics harvested from the
//! plan popup (`components/plan-block.tsx`) so the session overlays (the
//! plan focus, the mermaid/image focus in `components/session-overlay.tsx`)
//! run the SAME geometry: fully zoomed out IS the fit (whichever axis
//! binds), panning locks at the floor (nothing to move), wheel zooms to
//! the cursor, ceiling 4×. Spec: `spec/spikes/mermaid-gpui.md` §7.
//!
//! The GPUI-side state machine that drives these functions lives in
//! `lh-app` (`crate::stage`, mirroring `session-overlay.tsx:150-234`);
//! this module is the pure math both overlays share.
//!
//! NaN note: for finite inputs every operation below is the same IEEE-754
//! double arithmetic as the TS originals, so results are bit-identical
//! (the pinned tests in `tests/pan-zoom.test.ts` all use finite inputs).
//! For NaN inputs Rust's `f64::min`/`max` suppress NaN (return the other
//! operand) where JS `Math.min`/`Math.max` propagate it — e.g. a NaN zoom
//! factor clamps to the floor here instead of yielding a NaN view. No
//! pinned case (and no caller: GPUI deltas/sizes are finite) exercises
//! NaN, so this is a documented degenerate-input divergence only.

/// Zoom ceiling for every surface that uses this math (raised 2×→4× for
/// reading node titles closely, owner, plan-graph round 3).
/// TS: `ZOOM_MAX` (`components/pan-zoom.ts:13`).
pub const ZOOM_MAX: f64 = 4.0;

/// Viewport breathing room subtracted by the fit.
/// TS: `FIT_PAD` (`components/pan-zoom.ts:15`).
pub const FIT_PAD: f64 = 16.0;

/// The fit never zooms IN past this — a tiny diagram must not blow up.
/// TS: `FIT_ZOOM_MAX` (`components/pan-zoom.ts:17`).
pub const FIT_ZOOM_MAX: f64 = 1.5;

/// The fit floor: the smallest zoom the fit ever returns (a true fit can
/// be far below this for wide graphs; the floor only guards degenerate
/// viewports — see [`fit_zoom_for`]). TS has no named constant: the
/// literal `0.02` in `Math.max(0.02, …)` (`components/pan-zoom.ts:31`).
pub const FIT_ZOOM_MIN: f64 = 0.02;

/// A width/height pair in px (diagram-natural or viewport units).
/// TS: the inline `{ w: number; h: number }` parameters
/// (`components/pan-zoom.ts:29,35,47,48`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Size {
    pub w: f64,
    pub h: f64,
}

/// A point in viewport coordinates (zoom focus).
/// TS: the inline `{ x: number; y: number }` focus parameter
/// (`components/pan-zoom.ts:46`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

/// A pan/zoom viewport state (translate + scale; origin top-left).
/// TS: `Viewport` interface (`components/pan-zoom.ts:19-24`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    pub zoom: f64,
    pub x: f64,
    pub y: f64,
}

/// The fit zoom for a box in a viewport: never below a true fit (the old
/// 0.15 floor could sit ABOVE the fit for wide graphs — the epsilon only
/// guards degenerate viewports), never above [`FIT_ZOOM_MAX`]. Pure.
/// TS: `fitZoomFor` (`components/pan-zoom.ts:29-32`).
pub fn fit_zoom_for(box_size: Size, viewport: Size) -> f64 {
    // TS: `if (!viewport.w || !viewport.h || box.w === 0) return 1;`
    // JS `!x` is true for 0 and NaN, so NaN viewport dims take the same
    // degenerate return; `box.w === 0` is a plain zero test in TS too.
    if viewport.w == 0.0
        || viewport.h == 0.0
        || viewport.w.is_nan()
        || viewport.h.is_nan()
        || box_size.w == 0.0
    {
        return 1.0;
    }
    // TS: `Math.max(0.02, Math.min((w - FIT_PAD) / box.w,
    // (h - FIT_PAD) / box.h, FIT_ZOOM_MAX))`. `box.h === 0` divides to
    // ±Infinity in both languages and the min/max chain resolves it the
    // same way for finite viewport dims.
    FIT_ZOOM_MIN.max(
        ((viewport.w - FIT_PAD) / box_size.w)
            .min((viewport.h - FIT_PAD) / box_size.h)
            .min(FIT_ZOOM_MAX),
    )
}

/// Centers a box (at the given zoom) in the viewport. Pure.
/// TS: `fitGraphView` (`components/pan-zoom.ts:34-37`).
pub fn fit_graph_view(box_size: Size, viewport: Size, zoom: f64) -> Viewport {
    Viewport {
        zoom,
        x: (viewport.w - box_size.w * zoom) / 2.0,
        y: (viewport.h - box_size.h * zoom) / 2.0,
    }
}

/// Zoom by `factor` keeping `focus` (viewport coordinates) visually
/// fixed, clamped to [`floor`, [`ZOOM_MAX`]]. At the floor the view
/// re-fits + RE-CENTERS (the fit IS the floor — a locked view there has
/// nothing to move). Pure.
/// TS: `zoomedGraphView` (`components/pan-zoom.ts:39-55`).
///
/// The TS version returns the *same object* on the `zoom == view.zoom`
/// early return (its test pins identity with `assert.equal(out, view)`);
/// Rust [`Viewport`] is `Copy`, so the early return is an equal value —
/// observable identity does not exist for this port and no caller needs it.
pub fn zoomed_graph_view(
    view: Viewport,
    factor: f64,
    floor: f64,
    focus: Point,
    box_size: Size,
    viewport: Size,
) -> Viewport {
    // TS: `const zoom = Math.min(Math.max(view.zoom * factor, floor), ZOOM_MAX);`
    let zoom = (view.zoom * factor).max(floor).min(ZOOM_MAX);
    if zoom == view.zoom {
        return view;
    }
    if zoom <= floor {
        return fit_graph_view(box_size, viewport, floor);
    }
    let k = zoom / view.zoom;
    Viewport {
        zoom,
        x: focus.x - (focus.x - view.x) * k,
        y: focus.y - (focus.y - view.y) * k,
    }
}

#[cfg(test)]
mod tests {
    // Every case in `learnharness/tests/pan-zoom.test.ts` (9 `it`s),
    // translated 1:1. All pinned values are finite doubles computed with
    // the same IEEE-754 operations as JS, so equality is exact — no
    // tolerance anywhere below (the one non-representable input, 0.48,
    // is only ever compared against itself).
    use super::*;

    fn size(w: f64, h: f64) -> Size {
        Size { w, h }
    }

    // parity: learnharness/tests/pan-zoom.test.ts:15-17
    #[test]
    fn fit_zoom_binds_on_width_for_wide_box() {
        assert_eq!(
            fit_zoom_for(size(800.0, 400.0), size(400.0, 300.0)),
            384.0 / 800.0
        );
    }

    // parity: learnharness/tests/pan-zoom.test.ts:19-21
    #[test]
    fn fit_zoom_binds_on_height_for_tall_box() {
        assert_eq!(
            fit_zoom_for(size(400.0, 800.0), size(400.0, 300.0)),
            284.0 / 800.0
        );
    }

    // parity: learnharness/tests/pan-zoom.test.ts:23-25
    #[test]
    fn fit_zoom_caps_at_fit_zoom_max() {
        assert_eq!(
            fit_zoom_for(size(50.0, 50.0), size(1000.0, 1000.0)),
            FIT_ZOOM_MAX
        );
    }

    // parity: learnharness/tests/pan-zoom.test.ts:27-29
    #[test]
    fn fit_zoom_degenerate_viewport_renders_at_1x() {
        assert_eq!(fit_zoom_for(size(400.0, 300.0), size(0.0, 0.0)), 1.0);
        // Extra (pan-zoom.ts:30): each guard arm on its own — zero height
        // alone, and a zero-width box in a healthy viewport.
        assert_eq!(fit_zoom_for(size(400.0, 300.0), size(400.0, 0.0)), 1.0);
        assert_eq!(fit_zoom_for(size(0.0, 300.0), size(400.0, 300.0)), 1.0);
    }

    // parity: learnharness/tests/pan-zoom.test.ts:33-39
    #[test]
    fn fit_graph_view_centers_the_box() {
        assert_eq!(
            fit_graph_view(size(800.0, 400.0), size(400.0, 300.0), 0.5),
            Viewport {
                x: (400.0 - 400.0) / 2.0,
                y: (300.0 - 200.0) / 2.0,
                zoom: 0.5,
            }
        );
    }

    // parity: learnharness/tests/pan-zoom.test.ts:47-53
    #[test]
    fn zoomed_view_keeps_focus_visually_fixed() {
        let content = size(800.0, 400.0);
        let viewport = size(400.0, 300.0);
        let floor = fit_zoom_for(content, viewport);
        let out = zoomed_graph_view(
            Viewport {
                x: 0.0,
                y: 0.0,
                zoom: 1.0,
            },
            1.25,
            floor,
            Point { x: 200.0, y: 150.0 },
            content,
            viewport,
        );
        assert_eq!(out.zoom, 1.25);
        // focus.x - x_out = (focus.x - x_in) * k → the cursor anchors.
        assert_eq!(200.0 - out.x, 200.0 * 1.25);
        assert_eq!(150.0 - out.y, 150.0 * 1.25);
    }

    // parity: learnharness/tests/pan-zoom.test.ts:55-59
    #[test]
    fn zoomed_view_clamps_at_floor_and_refits_recents() {
        let content = size(800.0, 400.0);
        let viewport = size(400.0, 300.0);
        let floor = fit_zoom_for(content, viewport);
        let near_floor = Viewport {
            x: -100.0,
            y: 40.0,
            zoom: floor * 1.1,
        };
        let out = zoomed_graph_view(
            near_floor,
            0.5,
            floor,
            Point { x: 200.0, y: 150.0 },
            content,
            viewport,
        );
        assert_eq!(out, fit_graph_view(content, viewport, floor));
    }

    // parity: learnharness/tests/pan-zoom.test.ts:61-65
    #[test]
    fn zoomed_view_clamps_at_zoom_max() {
        let content = size(800.0, 400.0);
        let viewport = size(400.0, 300.0);
        let floor = fit_zoom_for(content, viewport);
        let at_max = Viewport {
            x: 0.0,
            y: 0.0,
            zoom: ZOOM_MAX,
        };
        let out = zoomed_graph_view(
            at_max,
            2.0,
            floor,
            Point { x: 200.0, y: 150.0 },
            content,
            viewport,
        );
        assert_eq!(out, at_max);
    }

    // parity: learnharness/tests/pan-zoom.test.ts:67-71
    // TS pins object identity (`assert.equal(out, view)`); Viewport is
    // Copy here, so equality of the returned value is the port's pin.
    #[test]
    fn zoomed_view_noops_when_factor_lands_on_current_zoom() {
        let content = size(800.0, 400.0);
        let viewport = size(400.0, 300.0);
        let floor = fit_zoom_for(content, viewport);
        let view = Viewport {
            x: -37.0,
            y: 12.0,
            zoom: 1.0,
        };
        let out = zoomed_graph_view(
            view,
            1.0,
            floor,
            Point { x: 0.0, y: 0.0 },
            content,
            viewport,
        );
        assert_eq!(out, view);
    }
}
