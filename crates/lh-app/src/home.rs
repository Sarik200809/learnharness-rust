//! Home screen (knowledge graph canvas + top-right chrome) and
//! New-session draft screens.
//!
//! Mirrors `learnharness/components/home.tsx` (the graph is the home's
//! main view, `home.tsx:192-199`; dock floats over it), `components/graph-view.tsx`
//! (empty state + top-right chrome), and `learnharness/components/new-session.tsx`.
//! The graph canvas itself is `crate::graph_view` (GUI2 wiring below).

use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{h_flex, tooltip::Tooltip, v_flex, Icon};
use gpui_kit::{prelude::FluentBuilder as _, *};

use crate::app_view::LearnHarnessApp;
use crate::composer::render_dock_shell_and_stats;
use crate::graph_view::{
    detail_card_position, detail_card_size_estimate, render_graph_scene_camera,
    render_node_detail, GraphCallbacks, DEFAULT_GRAPH_HEIGHT, DEFAULT_GRAPH_WIDTH,
};
use crate::sidebar::render_sidebar_reopen_button;
use crate::stage::bounds_snapshot;
use crate::theme::{LhTheme, RADIUS_LG, TEXT_SM, TEXT_XS};

/// Box (px) for the graph canvas inside the measured Home area: the
/// area minus this region's padding (`px_4` ⇒ 32 total horizontally,
/// `py_2` ⇒ 16 vertically), clamped to the component's sane minimums
/// (240×160, `render_graph_scene_sized`). An unmeasured/degenerate
/// area (0 before the measuring canvas's first prepaint, non-finite)
/// falls back to the component defaults (960×600) — one frame, then
/// the measured size converges via the deferred notify.
pub(crate) fn graph_box_size(width: f32, height: f32) -> (f32, f32) {
    const PAD_W: f32 = 32.0;
    const PAD_H: f32 = 16.0;
    let w = if width.is_finite() && width > PAD_W {
        (width - PAD_W).max(240.0)
    } else {
        DEFAULT_GRAPH_WIDTH
    };
    let h = if height.is_finite() && height > PAD_H {
        (height - PAD_H).max(160.0)
    } else {
        DEFAULT_GRAPH_HEIGHT
    };
    (w, h)
}

/// Render the Home screen (`/`, graph canvas + chrome + dock).
/// Matches `.scratch/ts-screens/home.png`.
pub fn render_home_screen(
    app: &LearnHarnessApp,
    cx: &Context<LearnHarnessApp>,
) -> impl IntoElement {
    let lh = LhTheme::global(cx).clone();
    let muted = lh.text_muted;
    let fg = lh.text;
    let hover_bg = lh.hover_surface;
    let pill_bg = lh.surface.opacity(0.85);

    // ─── graph UI (GUI2) ─── sized graph element + measuring canvas.
    // Sizing: the component needs a concrete box, so the Home area is
    // measured with the stage's bounds-slot idiom (absolute canvas,
    // prepaint records, deferred one-frame notify only on change —
    // `stage.rs` measuring canvas / `app_view` stage precedent) and
    // `graph_box_size` converts it. Before the first measure (and on
    // any degenerate read) the component defaults apply.
    let graph_bounds = bounds_snapshot(&app.graph_bounds);
    let (graph_w, graph_h) = graph_box_size(graph_bounds.w as f32, graph_bounds.h as f32);
    // Node clicks: the component's plain `Fn(String)` callback has no
    // `&mut App`/view Context (see `drain_graph_click` in app_view), so
    // it records the id in the shared slot; the ancestor listener on
    // the graph region below drains it into the selection. Poison in
    // the slot falls back to the inner value (stage precedent).
    let click_slot = app.graph_click_slot.clone();
    // ─── graph detail (GUI3) ─── close callback: plain `Fn(&mut App)`
    // (stage-callback seam, `graph_view::GraphCallbacks`), backed by a
    // WeakEntity update clearing the selection (oracle card dismiss:
    // `graph-view.tsx:1382,1400-1404` — the oracle has no X button;
    // the Rust-only X stays as an accessible dismiss alongside the
    // 3b empty-stage click and Esc).
    let close_weak = cx.entity().downgrade();
    // ─── graph detail (GUI3B) ─── empty-stage click dismisses the
    // card (oracle `onStageClick`, `graph-view.tsx:1382`); same
    // WeakEntity clear as the X button. Session rows deep-link to
    // their chat (oracle `propositionSessionHref`,
    // `session-navigation.ts:23-26` — chat-only here, no Rust
    // message-anchor scroll yet): `select_chat` needs a Window, so
    // the callback carries `&mut Window`/`&mut App` and lands via
    // `WeakEntity::update_in(app)` (the stage-callback seam; this
    // GPUI's `Window` is not a `VisualContext`, so the window comes
    // from the weak entity's window lookup, not the event's).
    let stage_weak = cx.entity().downgrade();
    let session_weak = cx.entity().downgrade();
    // ─── graph camera (GCAM) ─── WeakEntity camera seams (stage
    // precedent): wheel/drag mutate the app-owned `graph_camera` and
    // dismiss the selection on applied moves (`onCameraMove`,
    // `graph-view.tsx:1400-1404`); the measuring-canvas change defers
    // one notify that syncs the resize lifecycle in app_view.
    let wheel_weak = cx.entity().downgrade();
    let drag_start_weak = cx.entity().downgrade();
    let drag_move_weak = cx.entity().downgrade();
    let drag_end_weak = cx.entity().downgrade();
    let cam_measure_weak = cx.entity().downgrade();
    let graph_callbacks = GraphCallbacks {
        on_wheel: Arc::new(move |fx, fy, dy, line_mode, app| {
            let _ = wheel_weak.update(app, |this, cx| {
                this.graph_camera_wheel(fx, fy, dy, line_mode, cx);
            });
        }),
        on_drag_start: Arc::new(move |x, y, app| {
            let _ = drag_start_weak.update(app, |this, cx| this.graph_drag_start(x, y, cx));
        }),
        on_drag_move: Arc::new(move |x, y, app| {
            let _ = drag_move_weak.update(app, |this, cx| this.graph_drag_move(x, y, cx));
        }),
        on_drag_end: Arc::new(move |app| {
            let _ = drag_end_weak.update(app, |this, cx| this.graph_drag_end(cx));
        }),
        measure_bounds: Some(app.graph_canvas_bounds.clone()),
        on_measure_changed: Arc::new(move |window, _app| {
            let weak = cam_measure_weak.clone();
            window.on_next_frame(move |_, cx| {
                let _ = weak.update(cx, |this, cx| this.sync_graph_camera_size(cx));
            });
        }),
        on_node_click: Arc::new(move |id: String| {
            let mut guard = click_slot.lock().unwrap_or_else(|p| p.into_inner());
            *guard = Some(id);
        }),
        on_detail_close: Arc::new(move |app| {
            let _ = close_weak.update(app, |this, cx| this.clear_graph_selection(cx));
        }),
        on_stage_click: Arc::new(move |app| {
            let _ = stage_weak.update(app, |this, cx| this.clear_graph_selection(cx));
        }),
        on_session_open: Arc::new(move |chat_id: String, _window, app| {
            let _ = session_weak.update_in(app, |this, window, cx| {
                this.select_chat(chat_id, window, cx);
            });
        }),
    };
    // ─── graph detail (GUI3B) ─── anchored placement: the selected
    // node's screen position from the SAME fit transform the canvas
    // paints with (effective camera over the scene bounds in the measured
    // graph box), the estimated card size, and the graph box as the
    // container — all pure inputs already here. parity:
    // `observeNodeCardPosition` (`graph-view.tsx:941-964`); the oracle
    // measures real card height, we estimate it (see
    // `detail_card_size_estimate`).
    let detail_placed: Option<(AnyElement, (f32, f32))> =
        app.graph_scene.as_ref().and_then(|scene| {
            let id = app.graph_selected.as_deref()?;
            let detail = scene.node_detail(id)?;
            let node = scene.node(id)?;
            let bounds = scene.world_bounds()?;
            // GCAM: anchor from the effective camera (fit at rest).
            let fit = app.graph_camera.effective_fit(bounds, graph_w, graph_h);
            let node_pos = fit.map(node.position);
            let card_size = detail_card_size_estimate(&detail);
            let pos = detail_card_position(node_pos, card_size, (graph_w, graph_h));
            let card = render_node_detail(scene, id, &lh, &graph_callbacks)?;
            Some((card, pos))
        });
    let graph_el: AnyElement = match &app.graph_scene {
        // An empty scene renders the component's oracle empty state
        // (`graph-view.tsx:1516-1527`) inside `render_graph_scene_camera`.
        // GCAM: camera-aware render (app-owned `graph_camera`).
        Some(scene) => render_graph_scene_camera(
            scene,
            &lh,
            app.graph_selected.as_deref(),
            &graph_callbacks,
            graph_w,
            graph_h,
            &app.graph_camera,
        ),
        // Nothing fetched yet (loading): same chrome as the component
        // container, empty — never the oracle empty-state copy, which
        // would claim "start a session" before any fetch landed.
        None => div()
            .w(px(graph_w))
            .h(px(graph_h))
            .rounded(px(12.0))
            .border_1()
            .border_color(lh.border)
            .bg(lh.background)
            .into_any_element(),
    };
    // ─── graph detail (GUI3B) ─── canvas + anchored card in one
    // relative wrapper exactly the graph box: the wrapper's origin IS
    // the canvas origin the fit transform maps into, so the placement
    // coordinates apply verbatim (no padding/centering offsets, and
    // the error line above cannot shift the anchor). The oracle card
    // is likewise absolutely positioned inside the canvas container
    // (`graph-view.tsx:1529,1666-1674`).
    let graph_stack: AnyElement = {
        let mut stack = div()
            .relative()
            .w(px(graph_w))
            .h(px(graph_h))
            .child(graph_el);
        if let Some((card, (x, y))) = detail_placed {
            stack = stack.child(
                div()
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .child(card),
            );
        }
        stack.into_any_element()
    };
    // Measuring canvas (stage idiom): absolute inset-0 over the graph
    // region, paints nothing, records bounds into the app's slot and
    // defers exactly one notify per change to `on_next_frame`.
    let measure_slot = app.graph_bounds.clone();
    let measure_weak = cx.entity().downgrade();
    let measure_el = div()
        .absolute()
        .left(px(0.0))
        .top(px(0.0))
        .right(px(0.0))
        .bottom(px(0.0))
        .child(
            canvas(
                move |bounds, window, _cx| {
                    let changed = {
                        let mut guard = measure_slot.lock().unwrap_or_else(|p| p.into_inner());
                        guard.record(
                            f32::from(bounds.origin.x) as f64,
                            f32::from(bounds.origin.y) as f64,
                            f32::from(bounds.size.width) as f64,
                            f32::from(bounds.size.height) as f64,
                        )
                    };
                    if changed {
                        let weak = measure_weak.clone();
                        window.on_next_frame(move |_, cx| {
                            let _ = weak.update(cx, |_, cx| cx.notify());
                        });
                    }
                },
                |_, _, _, _| {},
            )
            .w_full()
            .h_full(),
        )
        .into_any_element();

    div()
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .h_full()
        .bg(lh.background)
        // Floating top-left reopen sidebar button when collapsed
        .when(!app.sidebar_open, |el| {
            el.child(
                div()
                    .absolute()
                    .top_2()
                    .left_3()
                    .child(render_sidebar_reopen_button(app, cx)),
            )
        })
        // Floating top-right chrome: Chains + Extract files… pills (inert)
        .child(
            h_flex()
                .absolute()
                .top_2()
                .right_2()
                .items_center()
                .gap_2()
                .font_family(lh.mono_font.clone())
                .child(
                    h_flex()
                        .id("home-chains-pill")
                        .h(px(36.0))
                        .items_center()
                        .gap(px(6.0))
                        .px_3()
                        .rounded(px(RADIUS_LG))
                        .border_1()
                        .border_color(lh.border)
                        .bg(pill_bg)
                        .text_size(px(TEXT_SM))
                        .text_color(muted)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg).text_color(fg))
                        .tooltip(|window, cx| Tooltip::new("Not ported yet").build(window, cx))
                        .child(Icon::new(LucideIcon::ListTree).size(px(14.0)))
                        .child("Chains"),
                )
                .child(
                    h_flex()
                        .id("home-extract-pill")
                        .h(px(36.0))
                        .items_center()
                        .gap(px(6.0))
                        .px_3()
                        .rounded(px(RADIUS_LG))
                        .border_1()
                        .border_color(lh.border)
                        .bg(pill_bg)
                        .text_size(px(TEXT_SM))
                        .text_color(muted)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg).text_color(fg))
                        .tooltip(|window, cx| Tooltip::new("Not ported yet").build(window, cx))
                        .child(Icon::new(LucideIcon::Waypoints).size(px(14.0)))
                        .child("Extract files…"),
                ),
        )
        // ─── graph UI (GUI2) ─── the phase-1 canvas replaces the old
        // hand-rolled empty-state branch (two empty states would
        // otherwise show): an empty scene now renders the component's
        // oracle empty state, a fetch error shows the composer-style
        // action-error line over the empty canvas box. Sizing via the
        // measuring canvas above; the ancestor `cx.listener` drains
        // node clicks recorded by `graph_callbacks` (hit divs bubble
        // here) into `graph_selected`.
        // Outer `div` (gpui-kit `v_flex` has no `on_click`): ancestor
        // click listener + measured relative box; inner `v_flex`
        // centers the error line / canvas.
        .child(
            div()
                .relative()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .w_full()
                .px_4()
                .py_2()
                .id("home-graph-region")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.drain_graph_click(cx);
                }))
                .child(measure_el)
                .child(
                    v_flex()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .font_family(lh.mono_font.clone())
                        .when_some(app.graph_error.as_ref(), |el, err| {
                            el.child(
                                h_flex()
                                    .w(px(graph_w))
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .rounded(px(8.0))
                                    .border_1()
                                    .border_color(lh.lh_error.opacity(0.5))
                                    .bg(lh.lh_error.opacity(0.10))
                                    .px_3()
                                    .py_2()
                                    .font_family(lh.mono_font.clone())
                                    .text_size(px(TEXT_XS))
                                    .text_color(lh.lh_error)
                                    .child(div().flex_1().child(err.clone()))
                                    .child(
                                        div()
                                            .id("dismiss-graph-err")
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.graph_error = None;
                                                cx.notify();
                                            }))
                                            .child(Icon::new(LucideIcon::X).size(px(14.0))),
                                    ),
                            )
                        })
                        // ─── graph detail (GUI3B) ─── canvas + anchored
                        // card stack (see `graph_stack` above); the 3a
                        // corner mount is gone.
                        .child(graph_stack),
                ),
        )
        // Bottom floating dock (max-w 46rem, pb-5, leading TEACH|PRACTICE switch)
        .child(div().w_full().pb_5().child(render_dock_shell_and_stats(
            app,
            true,  // is_home
            false, // is_session
            app.home_practice_mode,
            cx,
        )))
}

/// Render the New Session draft screen (`/chat/new` or `/chat/new?mode=practice`).
/// Matches `.scratch/ts-screens/new-teach.png` and `new-practice.png`.
pub fn render_new_session_screen(
    app: &LearnHarnessApp,
    practice: bool,
    cx: &Context<LearnHarnessApp>,
) -> impl IntoElement {
    let lh = LhTheme::global(cx).clone();
    let title = if practice {
        "New practice session"
    } else {
        "New session"
    };
    let description = if practice {
        "Pick nodes from your knowledge graph, describe what you want to practice, or bring your own problem."
    } else {
        "The teacher will open by probing what you already know."
    };

    div()
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .h_full()
        .bg(lh.background)
        // Floating top-left reopen sidebar button when collapsed (no TopBar on draft!)
        .when(!app.sidebar_open, |el| {
            el.child(
                div()
                    .absolute()
                    .top_2()
                    .left_3()
                    .child(render_sidebar_reopen_button(app, cx)),
            )
        })
        // Centered empty state positioned right above the bottom dock (matching new-teach.png)
        .child(
            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .items_center()
                .justify_end()
                .pb(px(110.0))
                .px_6()
                .gap_1p5()
                .font_family(lh.mono_font.clone())
                .child(
                    div()
                        .text_size(px(TEXT_SM))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(lh.text)
                        .child(title),
                )
                .child(
                    div()
                        .max_w(px(640.0))
                        .text_center()
                        .text_size(px(TEXT_SM))
                        .text_color(lh.text_muted)
                        .child(description),
                ),
        )
        // Bottom dock (max-w 46rem, pb-4, no leading mode switch)
        .child(div().w_full().pb_4().child(render_dock_shell_and_stats(
            app, false, // is_home
            false, // is_session
            practice, cx,
        )))
}

// ─── graph UI (GUI2) tests ──────────────────────────────────────────
#[cfg(test)]
mod graph_ui_tests {
    use super::graph_box_size;
    use crate::graph_view::{DEFAULT_GRAPH_HEIGHT, DEFAULT_GRAPH_WIDTH};

    #[test]
    fn graph_box_size_subtracts_padding_and_clamps() {
        // Measured area minus px_4 (32) / py_2 (16) padding.
        assert_eq!(graph_box_size(1032.0, 616.0), (1000.0, 600.0));
        assert_eq!(graph_box_size(300.0, 200.0), (268.0, 184.0));
        // Below the component minimums: clamped, never degenerate.
        assert_eq!(graph_box_size(100.0, 100.0), (240.0, 160.0));
    }

    #[test]
    fn graph_box_size_defaults_before_first_measure() {
        // 0 = measuring canvas has not painted yet; non-finite never
        // reaches geometry.
        assert_eq!(
            graph_box_size(0.0, 0.0),
            (DEFAULT_GRAPH_WIDTH, DEFAULT_GRAPH_HEIGHT)
        );
        assert_eq!(
            graph_box_size(f32::NAN, f32::INFINITY),
            (DEFAULT_GRAPH_WIDTH, DEFAULT_GRAPH_HEIGHT)
        );
    }
}
