//! Scrolling session transcript, 60px top bar, plan popup, and message row renderers.
//!
//! Mirrors `learnharness/components/chat.tsx`, `components/top-bar.tsx`,
//! `components/phase-divider.tsx`, `components/practice-cards.tsx`,
//! and `components/ai-elements/reasoning.tsx`.

use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    h_flex, scroll::ScrollableElement as _, text::TextView, tooltip::Tooltip, v_flex, Icon,
};
use gpui_kit::{prelude::FluentBuilder as _, *};
use lh_core::pan_zoom::Size;
use lh_server::{PlanBlockView, QuestionView, SessionView, ViewItem};

use crate::app_view::{BackendStatus, LearnHarnessApp};
use crate::math_plugin::math_plugins_for_theme;
use crate::mermaid_plugin::mermaid_plugin_for_theme;
// ─── planDAG ─── plan DAG paint plan + popup stage wiring (stage.rs helpers).
use crate::plan_view::{
    inline_paint, plan_canvas_element, popup_paint, popup_plan_inputs, GpuiLabelMeasure,
    PLAN_POPUP_CARD_H, PLAN_POPUP_CARD_W, PLAN_POPUP_HEADER_H,
};
use crate::question_card::{render_answered_question, render_status_badge, render_thinking_block};
use crate::sidebar::render_sidebar_reopen_button;
use crate::stage::{
    bounds_snapshot, scroll_delta_y_line, viewport_focus, StageViewport, STAGE_HINT, STEP_FACTOR,
};
use crate::theme::{
    LhTheme, RADIUS_LG, RADIUS_MD, RADIUS_SM, TEXT_BASE, TEXT_SM, TEXT_XL, TEXT_XS,
};

/// Find the latest unanswered question in a session view, if any.
pub fn latest_unanswered_question(view: &SessionView) -> Option<&QuestionView> {
    view.items.iter().rev().find_map(|item| match item {
        ViewItem::Question(q) if q.answer.is_none() => Some(q),
        _ => None,
    })
}

/// Phase chip label matching `learnharness/components/phase-divider.tsx`.
fn phase_label(phase: &str) -> &'static str {
    match phase {
        "probe" => "PROBING",
        "plan" => "PLANNING",
        _ => "TEACHING",
    }
}

/// Render the 60px session top bar (`learnharness/components/top-bar.tsx` + `chat.tsx`).
pub fn render_session_header(
    app: &LearnHarnessApp,
    view: &SessionView,
    cx: &Context<LearnHarnessApp>,
) -> impl IntoElement {
    let lh = LhTheme::global(cx).clone();
    let hover_bg = lh.hover_surface;
    let fg = lh.text;
    let muted = lh.text_muted;

    let title = if view.title.trim().is_empty() {
        "Untitled session".to_string()
    } else {
        view.title.clone()
    };
    let has_plan = !view.plan_nodes.is_empty();
    let plan_open = app.plan_popup_open;

    h_flex()
        .h(px(60.0))
        .w_full()
        .flex_shrink_0()
        .px_3()
        .gap_3()
        .items_center()
        .border_b_1()
        .border_color(lh.border)
        .bg(lh.background)
        .when(!app.sidebar_open, |el| {
            el.child(render_sidebar_reopen_button(app, cx))
        })
        // Session title in CMU Serif 32px (`font-title text-3xl tracking-tight`)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .font_family(lh.title_font.clone())
                .text_size(px(32.0))
                .line_height(relative(1.25))
                .font_weight(if lh.session_name_serif {
                    FontWeight::BOLD
                } else {
                    FontWeight::BLACK
                })
                .text_color(fg)
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .child(title),
        )
        // Right side: PLAN chip (when plan exists) + coverage ring + phase chip / PRACTICE tag
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_3()
                .pr_1()
                .font_family(lh.mono_font.clone())
                .when(has_plan, |el| {
                    el.child(
                        h_flex()
                            .id("top-bar-plan-chip")
                            .items_center()
                            .gap_1p5()
                            .rounded_full()
                            .border_1()
                            .border_color(lh.border)
                            .when(plan_open, |el| el.bg(hover_bg).text_color(fg))
                            .when(!plan_open, |el| {
                                el.text_color(muted)
                                    .hover(move |s| s.bg(hover_bg).text_color(fg))
                            })
                            .px_2p5()
                            .py_1()
                            .cursor_pointer()
                            .text_size(px(TEXT_XS))
                            .font_weight(FontWeight::MEDIUM)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.plan_popup_open = !this.plan_popup_open;
                                cx.notify();
                            }))
                            .child(Icon::new(LucideIcon::Waypoints).size(px(12.0)))
                            .child("PLAN"),
                    )
                })
                .when(!view.practice, |el| {
                    el.child(
                        // Quiet coverage ring indicator (inert until graph extraction ports)
                        div()
                            .id("top-bar-coverage-ring")
                            .size(px(14.0))
                            .rounded_full()
                            .border_2()
                            .border_color(muted.opacity(0.6))
                            .tooltip(|window, cx| Tooltip::new("Not ported yet").build(window, cx)),
                    )
                    .child(
                        // Flat non-interactive phase label (no pill, no border, no color)
                        div()
                            .text_size(px(TEXT_XS))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted)
                            .child(phase_label(view.phase)),
                    )
                })
                .when(view.practice, |el| {
                    el.child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .text_size(px(TEXT_XS))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted)
                            .child(Icon::new(LucideIcon::Dumbbell).size(px(14.0)))
                            .child("PRACTICE"),
                    )
                }),
        )
}

/// One popup chrome icon button (28px; oracle `size-7` buttons at
/// `plan-block.tsx:789-818`, GPUI precedent `stage.rs` chrome buttons).
/// Mouse-down stops propagation so a press on a button never starts a
/// viewport pan (oracle `closest("button")` guard, `plan-block.tsx:676`).
fn plan_chrome_button(
    lh: &LhTheme,
    id: &'static str,
    icon: LucideIcon,
    tooltip: &'static str,
    on_click: Arc<dyn Fn(&mut App) + Send + Sync>,
) -> impl IntoElement {
    let muted = lh.text_muted;
    let fg = lh.text;
    let hover_bg = lh.hover_surface;
    div()
        .id(id)
        .flex()
        .size(px(28.0))
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .border_1()
        .border_color(lh.border.opacity(0.7))
        .bg(lh.surface.opacity(0.8))
        .text_color(muted)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(fg))
        .tooltip(move |window, cx| Tooltip::new(tooltip).build(window, cx))
        .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
        .on_click(move |_, _, cx| on_click(cx))
        .child(Icon::new(icon).size(px(14.0)))
}

/// Render the plan popup overlay when the top-bar `PLAN` chip is opened:
/// the live plan DAG in a pan/zoom viewport (oracle `PlanPopup`,
/// `plan-block.tsx:592-831` — the fit-floor pan/zoom law shared with
/// the stage: wheel-to-cursor `:652-667`, drag pan locked at the floor
/// `:674-699`, step ×/÷1.25 `:700-708`, fit box padded by `POPUP_PAD`
/// `:624-627`). Shell/handlers kept: backdrop click, X close,
/// click-inside stop-propagation (Esc lives in app_view).
pub fn render_plan_popup(
    app: &LearnHarnessApp,
    view: &SessionView,
    cx: &Context<LearnHarnessApp>,
) -> impl IntoElement {
    let lh = LhTheme::global(cx).clone();
    let hover_bg = lh.hover_surface;
    let fg = lh.text;
    let muted = lh.text_muted;

    // ─── planDAG ─── popup body: DAG stage viewport, or the oracle
    // empty state when the session has no plan at all.
    let inputs = popup_plan_inputs(view);
    let body: AnyElement = if inputs.nodes.is_empty() {
        // parity: learnharness/components/plan-block.tsx:822-826
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .font_family(lh.prose_font.clone())
                    .text_size(px(TEXT_BASE))
                    .text_color(muted)
                    .child("No plan in this session yet."),
            )
            .into_any_element()
    } else {
        let measure = GpuiLabelMeasure::new(cx, &lh.prose_font);
        let paint = Arc::new(popup_paint(view, &measure));
        let box_size = Size {
            w: paint.box_w,
            h: paint.box_h,
        };
        // Viewport snapshot: app_view syncs the live stage before this
        // render (fit / refit / size). The fallback is a fresh unsized
        // stage — never settled, so nothing flashes at zoom 1.
        let (viewport_vp, bounds_slot) = match app.plan_stage.as_ref() {
            Some(stage) => (stage.viewport.clone(), Some(stage.bounds.clone())),
            None => (StageViewport::new(box_size), None),
        };
        let view_vp = viewport_vp.view();
        let at_floor = viewport_vp.at_floor();
        let panning = viewport_vp.is_panning();

        // WeakEntity callbacks over the app-owned stage (the
        // `stage.rs` PZWIRE wiring precedent in app_view).
        let weak = cx.entity().downgrade();
        let wheel_weak = weak.clone();
        let on_wheel: Arc<dyn Fn(f64, f64, f64, bool, &mut App) + Send + Sync> =
            Arc::new(move |fx, fy, dy, line_mode, app| {
                let _ = wheel_weak.update(app, |this, cx| {
                    this.plan_stage_apply_wheel(fx, fy, dy, line_mode, cx);
                });
            });
        let down_weak = weak.clone();
        let on_drag_start: Arc<dyn Fn(f64, f64, &mut App) + Send + Sync> =
            Arc::new(move |x, y, app| {
                let _ = down_weak.update(app, |this, cx| this.plan_stage_drag_start(x, y, cx));
            });
        let move_weak = weak.clone();
        let on_drag_move: Arc<dyn Fn(f64, f64, &mut App) + Send + Sync> =
            Arc::new(move |x, y, app| {
                let _ = move_weak.update(app, |this, cx| this.plan_stage_drag_move(x, y, cx));
            });
        let end_weak = weak.clone();
        let on_drag_end: Arc<dyn Fn(&mut App) + Send + Sync> = Arc::new(move |app| {
            let _ = end_weak.update(app, |this, cx| this.plan_stage_drag_end(cx));
        });
        let end_out_weak = weak.clone();
        let on_drag_end_out: Arc<dyn Fn(&mut App) + Send + Sync> = Arc::new(move |app| {
            let _ = end_out_weak.update(app, |this, cx| this.plan_stage_drag_end(cx));
        });
        let step_in_weak = weak.clone();
        let on_step_in: Arc<dyn Fn(&mut App) + Send + Sync> = Arc::new(move |app| {
            let _ = step_in_weak.update(app, |this, cx| {
                this.plan_stage_apply_step(STEP_FACTOR, cx);
            });
        });
        let step_out_weak = weak.clone();
        let on_step_out: Arc<dyn Fn(&mut App) + Send + Sync> = Arc::new(move |app| {
            let _ = step_out_weak.update(app, |this, cx| {
                this.plan_stage_apply_step(1.0 / STEP_FACTOR, cx);
            });
        });
        let fit_weak = weak.clone();
        let on_fit: Arc<dyn Fn(&mut App) + Send + Sync> = Arc::new(move |app| {
            let _ = fit_weak.update(app, |this, cx| this.plan_stage_apply_fit(cx));
        });

        // Measuring canvas (ResizeObserver equivalent, oracle
        // `plan-block.tsx:609-615`): records viewport bounds into the
        // stage slot on prepaint, fires only on change (stage.rs
        // measuring-canvas idiom, deferred one-frame notify).
        let measure_el = bounds_slot.clone().map(|slot| {
            let changed_weak = weak.clone();
            let on_changed: Arc<dyn Fn(&mut Window, &mut App) + Send + Sync> =
                Arc::new(move |window, _app| {
                    let w2 = changed_weak.clone();
                    window.on_next_frame(move |_, cx| {
                        let _ = w2.update(cx, |_, cx| cx.notify());
                    });
                });
            div()
                .absolute()
                .left(px(0.0))
                .top(px(0.0))
                .right(px(0.0))
                .bottom(px(0.0))
                .child(
                    canvas(
                        move |bounds, window, cx| {
                            let changed = {
                                let mut guard =
                                    slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                                guard.record(
                                    f32::from(bounds.origin.x) as f64,
                                    f32::from(bounds.origin.y) as f64,
                                    f32::from(bounds.size.width) as f64,
                                    f32::from(bounds.size.height) as f64,
                                )
                            };
                            if changed {
                                on_changed(window, cx);
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .w_full()
                    .h_full(),
                )
                .into_any_element()
        });
        let wheel_slot = bounds_slot.clone();

        v_flex()
            .flex_1()
            .min_h_0()
            .p_3()
            .child(
                div()
                    .id("plan-popup-viewport")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .rounded(px(12.0))
                    .border_1()
                    .border_color(lh.border)
                    .when(panning, |el| el.cursor_grabbing())
                    .when(!panning && !at_floor, |el| el.cursor_grab())
                    // Wheel zoom-to-cursor (oracle :655-663; stage.rs law).
                    .on_scroll(move |event, _, cx| {
                        let (dy, line_mode) = scroll_delta_y_line(&event.delta);
                        let bounds = wheel_slot
                            .as_ref()
                            .map(|slot| bounds_snapshot(slot))
                            .unwrap_or_default();
                        let (fx, fy) = viewport_focus(
                            &bounds,
                            f32::from(event.position.x) as f64,
                            f32::from(event.position.y) as f64,
                        );
                        on_wheel(fx, fy, dy, line_mode, cx);
                    })
                    // Drag pan (oracle :674-699): primary button only;
                    // the floor guard lives in StageViewport::drag_start.
                    .on_mouse_down(MouseButton::Left, move |event, _, cx| {
                        on_drag_start(
                            f32::from(event.position.x) as f64,
                            f32::from(event.position.y) as f64,
                            cx,
                        );
                    })
                    .on_mouse_move(move |event, _, cx| {
                        on_drag_move(
                            f32::from(event.position.x) as f64,
                            f32::from(event.position.y) as f64,
                            cx,
                        );
                    })
                    .on_mouse_up(MouseButton::Left, move |_, _, cx| on_drag_end(cx))
                    .on_mouse_up_out(MouseButton::Left, move |_, _, cx| on_drag_end_out(cx))
                    .when_some(measure_el, |el, m| el.child(m))
                    // The diagram at view.x/y sized box × zoom (oracle
                    // transform :760; hidden until first fit :766).
                    .child(
                        div()
                            .absolute()
                            .left(px(view_vp.x as f32))
                            .top(px(view_vp.y as f32))
                            .w(px((box_size.w * view_vp.zoom).max(0.0) as f32))
                            .h(px((box_size.h * view_vp.zoom).max(0.0) as f32))
                            .opacity(if viewport_vp.settled() { 1.0 } else { 0.0 })
                            .child(plan_canvas_element(paint.clone(), lh.clone())),
                    )
                    // Bottom chrome (oracle :785-820): hint left,
                    // zoom-out / fit / zoom-in right. No zoom % readout.
                    .child(
                        div()
                            .absolute()
                            .left(px(0.0))
                            .right(px(0.0))
                            .bottom(px(0.0))
                            .flex()
                            .items_end()
                            .justify_between()
                            .p_2()
                            .child(
                                div()
                                    .font_family(lh.prose_font.clone())
                                    .text_size(px(TEXT_XS))
                                    .text_color(muted.opacity(0.6))
                                    .child(STAGE_HINT),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .child(plan_chrome_button(
                                        &lh,
                                        "plan-popup-zoom-out",
                                        LucideIcon::Minus,
                                        "Zoom out",
                                        on_step_out,
                                    ))
                                    .child(plan_chrome_button(
                                        &lh,
                                        "plan-popup-fit",
                                        LucideIcon::Maximize,
                                        "Fit plan to screen",
                                        on_fit,
                                    ))
                                    .child(plan_chrome_button(
                                        &lh,
                                        "plan-popup-zoom-in",
                                        LucideIcon::Plus,
                                        "Zoom in",
                                        on_step_in,
                                    )),
                            ),
                    ),
            )
            .into_any_element()
    };

    div()
        .id("plan-popup-backdrop")
        // Block hover and clicks from reaching the UI behind the overlay.
        .occlude()
        .absolute()
        .inset_0()
        .bg(lh.background.opacity(0.80))
        .flex()
        .items_center()
        .justify_center()
        .p_6()
        .on_click(cx.listener(|this, _, _, cx| {
            this.plan_popup_open = false;
            cx.notify();
        }))
        .child(
            v_flex()
                .id("plan-popup-card")
                .w(px(PLAN_POPUP_CARD_W))
                .max_w_full()
                // ─── planDAG (VIS3 fix) ─── DEFINITE height, not just a
                // cap: the flex_1 body/viewport below have only
                // absolutely-positioned children, so inside an
                // auto-height card they collapse to h=0 — the
                // measuring canvas then reports zero height, the
                // stage never fits, `settled` stays false and the
                // opacity gate hides the DAG forever (proven by the
                // VIS3 pointer-injection capture: header-only card).
                // `max_h_full` still caps against the backdrop on
                // short windows; flex then shrinks the viewport.
                .h(px(PLAN_POPUP_CARD_H))
                .max_h_full()
                .rounded(px(RADIUS_LG))
                .border_1()
                .border_color(lh.border)
                .bg(lh.surface)
                .overflow_hidden()
                // Clicks inside must not reach the backdrop's close handler:
                // GPUI bubbles mouse events to parents unless stopped.
                .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
                .child(
                    h_flex()
                        .h(px(PLAN_POPUP_HEADER_H))
                        .px_4()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(lh.border)
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .font_family(lh.title_font.clone())
                                        .text_size(px(TEXT_XL))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(fg)
                                        .child("The plan"),
                                )
                                // parity: learnharness/components/plan-block.tsx:731
                                .child(
                                    div()
                                        .font_family(lh.prose_font.clone())
                                        .text_size(px(TEXT_XS))
                                        .text_color(muted)
                                        .child("live — statuses derive from your check outcomes"),
                                ),
                        )
                        .child(
                            div()
                                .id("plan-popup-close")
                                .flex()
                                .size(px(28.0))
                                .items_center()
                                .justify_center()
                                .rounded(px(RADIUS_SM))
                                .text_color(muted)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg).text_color(fg))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.plan_popup_open = false;
                                    cx.notify();
                                }))
                                .child(Icon::new(LucideIcon::X).size(px(14.0))),
                        ),
                )
                // ─── planDAG ─── DAG stage viewport (or empty state)
                // replaces the numbered-list + edges-text body.
                .child(body),
        )
}

/// Render the scrollable transcript body (`learnharness/components/chat.tsx`).
pub fn render_transcript(
    app: &LearnHarnessApp,
    view: &SessionView,
    cx: &Context<LearnHarnessApp>,
) -> impl IntoElement {
    let lh = LhTheme::global(cx).clone();
    let active_q = latest_unanswered_question(view);
    // ─── dockG11 ─── reserve law (chat.tsx:2714-2726 via lh-core
    // `dock_state::next_reserve`, evaluated in app_view): the offered
    // reserve (measured block + 96, sticky while a question owns the
    // dock) once measured; legacy fixed fallback only pre-measurement.
    let dock_reserve_px = if app.dock_reserve_px > 0.0 {
        app.dock_reserve_px
    } else {
        match active_q {
            Some(q) if q.free_text => 440.0,
            Some(_) => 640.0,
            None => 210.0,
        }
    };

    let mut content = v_flex()
        .w_full()
        .when_some(lh.transcript_max_rem, |el, max_rem| {
            el.max_w(px((max_rem + 1.0) * 16.0)).mx_auto()
        })
        .px_6()
        .pt_4()
        .pb(px(dock_reserve_px as f32))
        .gap_4();

    if let BackendStatus::Failed(err) = &app.backend_status {
        content = content.child(render_error_banner(
            &format!("Backend failed to start: {err}"),
            false,
            cx,
        ));
    }

    if view.items.is_empty() && !view.running {
        content = content.child(
            v_flex()
                .w_full()
                .py_16()
                .items_center()
                .gap_1p5()
                .font_family(lh.mono_font.clone())
                .child(
                    div()
                        .text_size(px(TEXT_SM))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(lh.text)
                        .child("New session"),
                )
                .child(
                    div()
                        .text_size(px(TEXT_SM))
                        .text_color(lh.text_muted)
                        .child("The teacher will open by probing what you already know."),
                ),
        );
    }

    for (idx, item) in view.items.iter().enumerate() {
        match item {
            ViewItem::User { id: _, text } => {
                content = content.child(render_user_row(text, cx));
            }
            ViewItem::Assistant {
                id,
                markdown,
                thinking,
            } => {
                content = content.child(render_assistant_message(
                    &view.chat_id,
                    id,
                    idx,
                    markdown,
                    thinking.as_deref(),
                    app,
                    cx,
                ));
            }
            ViewItem::Question(q) => {
                if q.answer.is_some() {
                    content = content.child(render_answered_question(&view.chat_id, q, app, cx));
                }
                // Pending question is owned by the bottom dock (TS hides it inline).
            }
            ViewItem::Problem { statement } => {
                content = content.child(render_problem_card(&view.chat_id, idx, statement, cx));
            }
            ViewItem::Conclude {
                outcome,
                verdict,
                model_solution,
            } => {
                content = content.child(render_conclude_card(
                    &view.chat_id,
                    idx,
                    outcome,
                    verdict,
                    model_solution,
                    cx,
                ));
            }
            ViewItem::UserThinking { text } => {
                content = content.child(render_thinking_block(
                    format!("practice-think-{}-{idx}", view.chat_id),
                    text,
                    false,
                    app,
                    cx,
                ));
            }
            ViewItem::PhaseDivider { phase, node_count } => {
                content = content.child(render_phase_divider(phase, *node_count, cx));
            }
            ViewItem::Plan { block } => {
                content = content.child(render_inline_plan_card(block, cx));
            }
            ViewItem::Tool {
                tool_call_id: _,
                name,
                summary,
                is_error,
            } => {
                if let Some(el) = render_tool_row(name, summary, *is_error, cx) {
                    content = content.child(el);
                }
            }
            ViewItem::Notice { text } => {
                content = content.child(render_notice_row(text, cx));
            }
            // TS cut/moment dividers carry {content, details} (click opens
            // the summary); full interaction lands with Batch C polish.
            ViewItem::CompactionCut { .. } => {
                content = content.child(render_notice_row(
                    "Context compacted — earlier history summarized",
                    cx,
                ));
            }
            ViewItem::CompactionMoment { .. } => {
                content = content.child(render_notice_row("Context compacted", cx));
            }
        }
    }

    // Live streaming partial message or quiet THINKING… placeholder
    if view.running {
        if let Some(partial) = view.streaming.as_ref().filter(|s| !s.is_empty()) {
            let (math_inline, math_block) = math_plugins_for_theme(&lh);
            let mermaid = mermaid_plugin_for_theme(&lh)
                .with_stage_open(LearnHarnessApp::stage_open_callback(cx)) // PZWIRE
                .with_retry(
                    LearnHarnessApp::mermaid_retry_callback(cx),
                    LearnHarnessApp::mermaid_retry_attempts_snapshot(cx),
                ) // polishD105
                .with_source_toggle(
                    LearnHarnessApp::mermaid_source_toggle_callback(cx),
                    LearnHarnessApp::mermaid_expanded_sources_snapshot(cx),
                ); // polishD105
            content = content.child(
                div()
                    .w_full()
                    .font_family(lh.prose_font.clone())
                    .text_size(px(lh.prose_size))
                    .line_height(relative(1.5))
                    .text_color(lh.text)
                    .child(
                        TextView::markdown(
                            ElementId::Name(format!("stream-{}", view.chat_id).into()),
                            partial.clone(),
                        )
                        .selectable(true)
                        .w_full()
                        .plugin(math_inline)
                        .plugin(math_block)
                        .plugin(mermaid),
                    ),
            );
        } else {
            content = content.child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .py_1()
                    .font_family(lh.mono_font.clone())
                    .text_size(px(TEXT_XS))
                    .text_color(lh.text_muted)
                    .child("⠋")
                    .child("THINKING…"),
            );
        }
    }

    // Turn failure error banner with Retry (`Something went wrong: …`)
    if let Some(err) = view.error.as_deref() {
        content = content.child(render_error_banner(
            &format!("Something went wrong: {err}"),
            !view.running,
            cx,
        ));
    }

    div()
        .relative()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(
            div()
                .id("transcript-scroll-area")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&app.transcript_scroll)
                .child(content),
        )
        .vertical_scrollbar(&app.transcript_scroll)
}

/// Full-width document-style learner row with left rail and `YOU` label (no bubbles!).
/// Mirrors `learnharness/components/chat.tsx` user row and `.scratch/ts-screens/teach-up00.png`.
fn render_user_row(text: &str, cx: &Context<LearnHarnessApp>) -> impl IntoElement {
    let lh = LhTheme::global(cx);
    v_flex()
        .w_full()
        .bg(lh.surface)
        .border_l(px(4.0))
        .border_color(lh.text_muted.opacity(0.30))
        .py_1()
        .pl(px(14.0))
        .pr_4()
        .gap(px(2.0))
        .child(
            div()
                .font_family(lh.mono_font.clone())
                .text_size(px(TEXT_XS))
                .font_weight(FontWeight::MEDIUM)
                .text_color(lh.text_muted)
                .child("YOU"),
        )
        .child(
            div()
                .font_family(lh.prose_font.clone())
                .text_size(px(lh.prose_size))
                .line_height(relative(1.5))
                .text_color(lh.text)
                .child(text.to_string()),
        )
}

/// Assistant message: optional collapsed `AGENT’S THINKING` disclosure + reading-font Markdown.
fn render_assistant_message(
    chat_id: &str,
    msg_id: &str,
    idx: usize,
    markdown: &str,
    thinking: Option<&str>,
    app: &LearnHarnessApp,
    cx: &Context<LearnHarnessApp>,
) -> impl IntoElement {
    let lh = LhTheme::global(cx).clone();
    let md_id = ElementId::Name(format!("asst-{chat_id}-{msg_id}-{idx}").into());
    let fg = lh.text;
    let muted = lh.text_muted;
    let (math_inline, math_block) = math_plugins_for_theme(&lh);
    let mermaid = mermaid_plugin_for_theme(&lh)
        .with_stage_open(LearnHarnessApp::stage_open_callback(cx)) // PZWIRE
        .with_retry(
            LearnHarnessApp::mermaid_retry_callback(cx),
            LearnHarnessApp::mermaid_retry_attempts_snapshot(cx),
        ) // polishD105
        .with_source_toggle(
            LearnHarnessApp::mermaid_source_toggle_callback(cx),
            LearnHarnessApp::mermaid_expanded_sources_snapshot(cx),
        ); // polishD105

    v_flex()
        .w_full()
        .gap_2()
        .when_some(thinking.filter(|t| !t.trim().is_empty()), |el, t| {
            let key = format!("{chat_id}/{msg_id}/{idx}");
            let open = lh.expand_agent_thinking ^ app.toggled_agent_thinking.contains(&key);
            let toggle_key = key.clone();
            el.child(
                v_flex()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .id(ElementId::Name(format!("agent-think-{key}").into()))
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .font_family(lh.mono_font.clone())
                            .text_size(px(TEXT_XS))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted)
                            .hover(move |s| s.text_color(fg))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.toggled_agent_thinking.remove(&toggle_key) {
                                    this.toggled_agent_thinking.insert(toggle_key.clone());
                                }
                                cx.notify();
                            }))
                            .child("AGENT’S THINKING")
                            .child(
                                Icon::new(if open {
                                    LucideIcon::ChevronUp
                                } else {
                                    LucideIcon::ChevronDown
                                })
                                .size(px(14.0)),
                            ),
                    )
                    .when(open, |el| {
                        el.child(
                            div()
                                .font_family(lh.prose_font.clone())
                                .text_size(px(TEXT_BASE))
                                .line_height(relative(1.5))
                                .text_color(muted)
                                .child(t.trim().to_string()),
                        )
                    }),
            )
        })
        .when(!markdown.trim().is_empty(), |el| {
            el.child(
                div()
                    .w_full()
                    .font_family(lh.prose_font.clone())
                    .text_size(px(lh.prose_size))
                    .line_height(relative(1.5))
                    .text_color(fg)
                    .child(
                        TextView::markdown(md_id, markdown.to_string())
                            .selectable(true)
                            .w_full()
                            .plugin(math_inline.clone())
                            .plugin(math_block.clone())
                            .plugin(mermaid.clone()),
                    ),
            )
        })
}

/// Practice `PROBLEM` card (`learnharness/components/practice-cards.tsx:ProblemCard`).
fn render_problem_card(
    chat_id: &str,
    idx: usize,
    statement: &str,
    cx: &Context<LearnHarnessApp>,
) -> impl IntoElement {
    let lh = LhTheme::global(cx);
    let md_id = ElementId::Name(format!("problem-{chat_id}-{idx}").into());
    let (math_inline, math_block) = math_plugins_for_theme(lh);
    let mermaid = mermaid_plugin_for_theme(lh)
        .with_stage_open(LearnHarnessApp::stage_open_callback(cx)) // PZWIRE
        .with_retry(
            LearnHarnessApp::mermaid_retry_callback(cx),
            LearnHarnessApp::mermaid_retry_attempts_snapshot(cx),
        ) // polishD105
        .with_source_toggle(
            LearnHarnessApp::mermaid_source_toggle_callback(cx),
            LearnHarnessApp::mermaid_expanded_sources_snapshot(cx),
        ); // polishD105
    v_flex()
        .w_full()
        .my_1()
        .rounded(px(RADIUS_LG))
        .border_1()
        .border_color(lh.border)
        .bg(lh.surface)
        .p_4()
        .gap_1()
        .child(
            div()
                .font_family(lh.mono_font.clone())
                .text_size(px(TEXT_XS))
                .font_weight(FontWeight::MEDIUM)
                .text_color(lh.text_muted)
                .child("PROBLEM"),
        )
        .child(
            div()
                .font_family(lh.prose_font.clone())
                .text_size(px(15.0))
                .line_height(relative(1.5))
                .text_color(lh.text)
                .child(
                    TextView::markdown(md_id, statement.to_string())
                        .selectable(true)
                        .w_full()
                        .plugin(math_inline)
                        .plugin(math_block)
                        .plugin(mermaid),
                ),
        )
}

/// Practice `CONCLUDED` + `MODEL SOLUTION` card (`practice-cards.tsx:ConcludeCard`).
fn render_conclude_card(
    chat_id: &str,
    idx: usize,
    outcome: &str,
    verdict: &str,
    model_solution: &str,
    cx: &Context<LearnHarnessApp>,
) -> AnyElement {
    let lh = LhTheme::global(cx).clone();
    if outcome == "dismissed" {
        return div()
            .my_1()
            .px_1()
            .font_family(lh.mono_font.clone())
            .text_size(px(TEXT_SM))
            .text_color(lh.text_muted.opacity(0.7))
            .child("Problem dismissed.")
            .into_any_element();
    }

    let (badge_label, badge_color) = match outcome {
        "solved" => (Some("Solved"), Some(lh.lh_success)),
        "solvedWithHints" => (Some("Solved with hints"), Some(lh.lh_warning)),
        "surrendered" => (Some("Surrendered"), Some(lh.lh_error)),
        "movedOn" => (Some("Moved on"), None),
        _ => (None, None),
    };

    let verdict_id = ElementId::Name(format!("conc-verd-{chat_id}-{idx}").into());
    let sol_id = ElementId::Name(format!("conc-sol-{chat_id}-{idx}").into());
    let (math_inline, math_block) = math_plugins_for_theme(&lh);
    let mermaid = mermaid_plugin_for_theme(&lh)
        .with_stage_open(LearnHarnessApp::stage_open_callback(cx)) // PZWIRE
        .with_retry(
            LearnHarnessApp::mermaid_retry_callback(cx),
            LearnHarnessApp::mermaid_retry_attempts_snapshot(cx),
        ) // polishD105
        .with_source_toggle(
            LearnHarnessApp::mermaid_source_toggle_callback(cx),
            LearnHarnessApp::mermaid_expanded_sources_snapshot(cx),
        ); // polishD105

    v_flex()
        .w_full()
        .my_1()
        .rounded(px(RADIUS_LG))
        .border_1()
        .border_color(lh.border)
        .bg(lh.surface)
        .p_4()
        .child(
            h_flex()
                .mb_1()
                .items_center()
                .gap_2()
                .font_family(lh.mono_font.clone())
                .text_size(px(TEXT_XS))
                .font_weight(FontWeight::MEDIUM)
                .text_color(lh.text_muted)
                .child("CONCLUDED")
                .when_some(badge_label, |el, label| {
                    el.child(render_status_badge(label, badge_color, &lh))
                }),
        )
        .when(!verdict.trim().is_empty(), |el| {
            el.child(
                div()
                    .font_family(lh.prose_font.clone())
                    .text_size(px(TEXT_BASE))
                    .line_height(relative(1.5))
                    .text_color(lh.text.opacity(0.55))
                    .child(
                        TextView::markdown(verdict_id, verdict.to_string())
                            .selectable(true)
                            .w_full()
                            .plugin(math_inline.clone())
                            .plugin(math_block.clone())
                            .plugin(mermaid.clone()),
                    ),
            )
        })
        .when(!model_solution.trim().is_empty(), |el| {
            el.child(
                v_flex()
                    .mt_3()
                    .pt_3()
                    .border_t_1()
                    .border_color(lh.border)
                    .gap_1()
                    .child(
                        div()
                            .font_family(lh.mono_font.clone())
                            .text_size(px(TEXT_XS))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(lh.text_muted)
                            .child("MODEL SOLUTION"),
                    )
                    .child(
                        div()
                            .font_family(lh.prose_font.clone())
                            .text_size(px(15.0))
                            .line_height(relative(1.5))
                            .text_color(lh.text)
                            .child(
                                TextView::markdown(sol_id, model_solution.to_string())
                                    .selectable(true)
                                    .w_full()
                                    .plugin(math_inline.clone())
                                    .plugin(math_block.clone())
                                    .plugin(mermaid.clone()),
                            ),
                    ),
            )
        })
        .into_any_element()
}

/// Phase transition boundary rule (`learnharness/components/phase-divider.tsx`).
fn render_phase_divider(
    phase: &str,
    node_count: Option<usize>,
    cx: &Context<LearnHarnessApp>,
) -> impl IntoElement {
    let lh = LhTheme::global(cx);
    let label = match (phase, node_count) {
        ("plan", Some(n)) => format!("PLAN · {n} NODE{}", if n == 1 { "" } else { "S" }),
        _ => phase_label(phase).to_string(),
    };
    h_flex()
        .my_4()
        .w_full()
        .items_center()
        .gap_3()
        .child(
            div()
                .flex_1()
                .h(px(1.0))
                .border_t_1()
                .border_dashed()
                .border_color(lh.border.opacity(0.5)),
        )
        .child(
            div()
                .rounded_full()
                .border_1()
                .border_color(lh.border.opacity(0.8))
                .px_2p5()
                .py_0p5()
                .font_family(lh.mono_font.clone())
                .text_size(px(TEXT_XS))
                .font_weight(FontWeight::MEDIUM)
                .text_color(lh.text_muted)
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .h(px(1.0))
                .border_t_1()
                .border_dashed()
                .border_color(lh.border.opacity(0.5)),
        )
}

/// Quiet monochrome inline plan block (click opens full plan popup).
/// Oracle `PlanBlock` (`plan-block.tsx:515-547`): borderless DAG,
/// `monochrome`, pad `GRAPH_PAD`, labels capped at the prose size
/// (`textCap` :540). The GPUI shell (card chrome + header row) is the
/// pre-existing local shell, kept per the wave contract; only the
/// body changed from title chips to the DAG canvas.
fn render_inline_plan_card(
    block: &PlanBlockView,
    cx: &Context<LearnHarnessApp>,
) -> impl IntoElement {
    let lh = LhTheme::global(cx);
    let hover_bg = lh.hover_surface;
    // ─── planDAG ─── real-font measure + monochrome paint plan.
    let measure = GpuiLabelMeasure::new(cx, &lh.prose_font);
    let paint = Arc::new(inline_paint(block, &measure));
    v_flex()
        .id("inline-plan-card")
        .w_full()
        .gap_2()
        .rounded(px(RADIUS_LG))
        .border_1()
        .border_color(lh.border)
        .bg(lh.surface)
        .p_4()
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg.opacity(0.6)))
        .on_click(cx.listener(|this, _, _, cx| {
            this.plan_popup_open = true;
            cx.notify();
        }))
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .font_family(lh.mono_font.clone())
                .text_size(px(TEXT_XS))
                .text_color(lh.text_muted)
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(Icon::new(LucideIcon::Waypoints).size(px(12.0)))
                        .child(format!("LESSON PLAN · {} NODES", block.nodes.len())),
                )
                .child("Open ›"),
        )
        // ─── planDAG ─── the DAG canvas fit to the card width (oracle
        // svg `w-full` + `textCap` maxWidth, `plan-block.tsx:365-371`);
        // an empty block keeps the header-only card (oracle draws an
        // empty 1×1 viewBox there — visually identical, no canvas).
        .when(!block.nodes.is_empty(), |el| match paint.aspect() {
            // Explicit px height at the capped width (not
            // `aspect_ratio`): the canvas child's percentage height
            // must resolve against a definite size on the first
            // frame, or `prepare_ops` sees zero bounds and paints
            // nothing (VIS wave-9 blank inline DAG; stage/popup
            // wrappers size explicitly the same way). Width still
            // fills the column up to the oracle `textCap` cap, and
            // `HolderTransform` letterboxes inside the holder.
            Some(_) => el.child(
                div()
                    .w_full()
                    .max_w(px(paint.inline_cap_px(lh.prose_size)))
                    .h(px(paint.inline_holder_height_px(lh.prose_size)))
                    .mx_auto()
                    .child(plan_canvas_element(paint.clone(), lh.clone())),
            ),
            None => el,
        })
}

/// Quiet artifact card or one-liner for tool calls (omits unregistered internal tools).
/// Matches `.scratch/ts-screens/teach-up32.png` (`LIST_PROPOSITIONS chat_... ›`).
fn render_tool_row(
    name: &str,
    summary: &str,
    is_error: bool,
    cx: &Context<LearnHarnessApp>,
) -> Option<AnyElement> {
    let lh = LhTheme::global(cx);

    // Dispatch background agents: quiet bordered card (`FIGURE AGENT / Dispatched…`)
    let dispatch_label = match name {
        "research" => Some("RESEARCH AGENT"),
        "demo" => Some("DEMO AGENT"),
        "visual" => Some("FIGURE AGENT"),
        "pdf" => Some("PDF READER"),
        _ => None,
    };

    if let Some(label) = dispatch_label {
        return Some(
            h_flex()
                .w_full()
                .items_center()
                .gap_2()
                .rounded(px(RADIUS_MD))
                .border_1()
                .border_color(if is_error {
                    lh.lh_error.opacity(0.4)
                } else {
                    lh.border
                })
                .bg(lh.surface)
                .px_3()
                .py_2()
                .font_family(lh.mono_font.clone())
                .text_size(px(TEXT_XS))
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if is_error { lh.lh_error } else { lh.text_muted })
                        .child(label),
                )
                .child(
                    div()
                        .text_color(lh.text_muted.opacity(0.75))
                        .child(if summary.is_empty() {
                            "Dispatched".to_string()
                        } else {
                            summary.to_string()
                        }),
                )
                .into_any_element(),
        );
    }

    match name {
        "read" | "ls" | "find" | "grep" | "list_sessions" | "list_propositions" => Some(
            h_flex()
                .items_center()
                .gap_2()
                .py_0p5()
                .font_family(lh.mono_font.clone())
                .text_size(px(TEXT_XS))
                .text_color(if is_error { lh.lh_error } else { lh.text_muted })
                .child(name.to_uppercase())
                .when(!summary.is_empty(), |el| {
                    el.child(
                        div()
                            .text_color(lh.text_muted.opacity(0.75))
                            .child(summary.to_string()),
                    )
                })
                .child(div().text_color(lh.text_muted.opacity(0.5)).child("›"))
                .into_any_element(),
        ),
        "probe_done" => Some(
            h_flex()
                .items_center()
                .gap_1p5()
                .py_0p5()
                .font_family(lh.mono_font.clone())
                .text_size(px(TEXT_XS))
                .text_color(lh.text_muted.opacity(0.8))
                .child("PROBE ASSESSMENT")
                .child("›")
                .into_any_element(),
        ),
        _ if is_error => Some(
            div()
                .w_full()
                .text_center()
                .py_1()
                .font_family(lh.mono_font.clone())
                .text_size(px(TEXT_XS))
                .text_color(lh.text_muted)
                .child("Retrying…")
                .into_any_element(),
        ),
        // Unregistered non-error tools render nothing inline (TS artifact registry law).
        _ => None,
    }
}

/// Centered muted mono system notice (`Context compacted`, `→ Next problem`).
fn render_notice_row(text: &str, cx: &Context<LearnHarnessApp>) -> impl IntoElement {
    let lh = LhTheme::global(cx);
    div()
        .w_full()
        .py_2()
        .text_center()
        .font_family(lh.mono_font.clone())
        .text_size(px(TEXT_XS))
        .text_color(lh.text_muted)
        .child(text.to_string())
}

/// Bordered destructive error box ("Something went wrong: …" + Retry).
fn render_error_banner(
    message: &str,
    can_retry: bool,
    cx: &Context<LearnHarnessApp>,
) -> impl IntoElement {
    let lh = LhTheme::global(cx);
    let hover_bg = lh.hover_surface;
    h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap_3()
        .rounded(px(RADIUS_MD))
        .border_1()
        .border_color(lh.lh_error.opacity(0.5))
        .bg(lh.lh_error.opacity(0.10))
        .px_3p5()
        .py_2p5()
        .font_family(lh.mono_font.clone())
        .text_size(px(TEXT_SM))
        .text_color(lh.lh_error)
        .child(div().flex_1().child(message.to_string()))
        .when(can_retry, |el| {
            el.child(
                div()
                    .id("retry-failed-turn-btn")
                    .flex_shrink_0()
                    .rounded(px(RADIUS_SM))
                    .border_1()
                    .border_color(lh.border)
                    .bg(lh.surface)
                    .px_2p5()
                    .py_1()
                    .text_size(px(TEXT_XS))
                    .text_color(lh.text)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.retry_active_chat(cx);
                    }))
                    .child("Retry"),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::latest_unanswered_question;
    use lh_server::{AnswerView, QuestionView, SessionView, ViewItem};

    fn sample_question(id: &str, answered: bool) -> QuestionView {
        QuestionView {
            tool_call_id: id.into(),
            tool: "quiz".into(),
            question_type: None,
            free_text: false,
            graded: true,
            question: "What is 2+2?".into(),
            details: None,
            options: vec![],
            multi_select: false,
            answer: if answered {
                Some(AnswerView {
                    summary: "4".into(),
                    correct: Some(true),
                    explanation: None,
                    selected_indices: vec![],
                    correct_indices: vec![],
                    dont_know: false,
                    dismissed: false,
                    confidence: None,
                    thinking: None,
                    reading_thinking: None,
                    committed: None,
                    text: None,
                    other: None,
                })
            } else {
                None
            },
        }
    }

    #[test]
    fn latest_unanswered_question_picks_last_open_one() {
        let view = SessionView {
            chat_id: "c1".into(),
            title: "Math".into(),
            practice: false,
            items: vec![
                ViewItem::Question(sample_question("q1", true)),
                ViewItem::Question(sample_question("q2", false)),
                ViewItem::Question(sample_question("q3", false)),
            ],
            running: false,
            streaming: None,
            error: None,
            phase: "teach",
            plan_nodes: vec![],
            plan_edges: vec![],
            context_tokens: None,
            total_cost: None,
            session_model: None,
            practice_pause: false,
        };
        assert_eq!(
            latest_unanswered_question(&view).map(|q| q.tool_call_id.as_str()),
            Some("q3")
        );
    }
}
