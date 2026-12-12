//! Floating bottom dock overlay: setup pill, persistent `rounded-2xl` composer/question shell,
//! and below-dock StatsBar (context/cost, Dictate bar, model pill, thinking pill).
//!
//! Mirrors `learnharness/components/composer.tsx`, `components/stats-bar.tsx`,
//! `components/model-picker-pill.tsx`, `components/setup-cta.tsx`, and `components/chat.tsx` `DockOverlay`.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{h_flex, input::Textarea, tooltip::Tooltip, v_flex, Icon};
use gpui_kit::{prelude::FluentBuilder as _, *};

use std::sync::Arc;

use gpui_kit::component::scroll::ScrollableElement as _;

use lh_core::dock_state::{
    dock_height_budget, dock_width_px, marginalia_visible, min_content_height, plan_flank_width,
    reveal_pending, DockHeightMeasurements,
};

use crate::app_view::{BackendStatus, LearnHarnessApp};
use crate::format::{format_tokens, format_usd, pretty_model, question_card_label};
use crate::plan_view::{plan_canvas_element, popup_paint, GpuiLabelMeasure};
use crate::question_card::render_active_question_dock;
use crate::question_layout_gpui::{
    solve_active_question_layout, solved_dock_width_input, QGW_ADAPTIVE_DEFAULT_ON,
};
use crate::stage::bounds_snapshot;
use crate::theme::{LhTheme, RADIUS_SM, RADIUS_XL, TEXT_SM, TEXT_XS};
use crate::transcript::latest_unanswered_question;
use lh_core::question_layout::QuestionLayout;

/// ─── dockG11 ─── the dock container width, oracle adaptedW law.
// parity: learnharness/components/chat.tsx:2704-2708 — `adaptedW` is
// set only when a solved `questionLayout` exists (width + chrome >
// 46rem container); otherwise `dockW = min(DOCK_W, blockW)`, where
// DOCK_W is the 46rem container (`questionCardGeometry`,
// question-layout.ts:202-205; the DOCK class `max-w-[46rem] px-4`,
// chat.tsx:143, whose `maxWidth` adaptedW overrides at chat.tsx:2937).
// ─── QGW ─── the solved input now comes from the lh-core solver over
// the GPUI stand-in measure (`solve_active_question_layout`); when no
// layout solves (gated off / unmeasured) `solved_layout_width` stays
// `None` and the faithful branch is `min(46rem, blockW)` — honest
// `None`, never `dockContainerMax` faked as a proxy (the defect that
// collapsed the plan flank, fixed in the VIS wave-10 dock fix below).
// Rem is the GPUI default 16 (oracle `rootRem` default,
// question-layout.ts:193-196).
fn dock_g11_width(
    block_w: f64,
    adaptive: bool,
    expanded: bool,
    reveal_pending: bool,
    solved_layout_width: Option<f64>,
) -> f64 {
    dock_width_px(
        adaptive,
        expanded,
        reveal_pending,
        solved_layout_width,
        block_w,
        16.0,
    )
}

/// ─── QGW ─── the active question's solved layout for this frame, or
/// `None` (adaptation off / folded / reveal-pending / unmeasured block /
/// no matching draft). Oracle: the hook's null-vs-decided split
/// (`use-question-layout.ts:92-93,113-117,129-132`) feeding `adaptedW`
/// (`chat.tsx:2704-2707`). The one solved value drives both the dock
/// width (here) and the card's columns-vs-stacked render
/// (`render_active_question_dock`), exactly as the oracle's single
/// `questionLayout` state does.
fn qgw_solved_for(
    app: &LearnHarnessApp,
    block_w: f64,
    cx: &Context<LearnHarnessApp>,
) -> Option<QuestionLayout> {
    let lh = LhTheme::global(cx);
    let view = app.session_view.as_ref()?;
    let q = latest_unanswered_question(view)?;
    let draft = app
        .question_draft
        .as_ref()
        .filter(|d| d.tool_call_id == q.tool_call_id)?;
    solve_active_question_layout(
        &app.question_layout_cache,
        cx,
        lh,
        &view.chat_id,
        q,
        QGW_ADAPTIVE_DEFAULT_ON,
        !app.dock_folded,
        reveal_pending(draft.requires_reveal, draft.revealed),
        block_w,
    )
}

/// Render the centered dock (`max-w 46rem` = 736px) used across Home, New Session, and Session views.
pub fn render_dock_shell_and_stats(
    app: &LearnHarnessApp,
    is_home: bool,
    is_session: bool,
    practice_mode: bool,
    cx: &Context<LearnHarnessApp>,
) -> impl IntoElement {
    let lh = LhTheme::global(cx).clone();
    let fg = lh.text;
    let muted = lh.text_muted;
    let hover_bg = lh.hover_surface;

    let session_view = is_session.then_some(app.session_view.as_ref()).flatten();
    let is_running = session_view.map(|v| v.running).unwrap_or(false);
    let practice_pause = session_view.map(|v| v.practice_pause).unwrap_or(false);
    let phase = session_view.map(|v| v.phase).unwrap_or("probe");

    let active_question =
        session_view.and_then(|v| latest_unanswered_question(v).map(|q| (v.chat_id.clone(), q)));
    let has_pending_question = active_question.is_some();

    // ─── dockG11 ─── fold/width/budget inputs (pure law lh-core
    // `dock_state`; state evaluated in app_view). Reveal-pending
    // keeps the C5 question-card invitation; the scroll-folded bar
    // replaces the form only when not reveal-pending.
    let dock_reveal_pending = active_question.as_ref().is_some_and(|(_, q)| {
        app.question_draft
            .as_ref()
            .filter(|d| d.tool_call_id == q.tool_call_id)
            .is_some_and(|d| reveal_pending(d.requires_reveal, d.revealed))
    });
    let dock_folded_bar = has_pending_question && app.dock_folded && !dock_reveal_pending;
    let dock_block_slot = bounds_snapshot(&app.dock_block_bounds);
    let dock_column_slot = bounds_snapshot(&app.dock_column_bounds);
    let dock_block_w = if dock_block_slot.w > 0.0 {
        dock_block_slot.w
    } else if dock_column_slot.w > 0.0 {
        dock_column_slot.w
    } else {
        f64::from(app.transcript_scroll.bounds().size.width)
    };
    // ─── QGW ─── solved layout for the active question (same value the
    // card renders columns from); `None` keeps the fixed 46rem branch.
    let qgw_solved = qgw_solved_for(app, dock_block_w, cx);
    let dock_max_w = dock_g11_width(
        dock_block_w,
        QGW_ADAPTIVE_DEFAULT_ON,
        !app.dock_folded,
        dock_reveal_pending,
        solved_dock_width_input(qgw_solved.as_ref()),
    );
    let dock_column_h = {
        let h = f64::from(app.transcript_scroll.bounds().size.height);
        if h > 0.0 {
            h
        } else {
            dock_column_slot.h
        }
    };
    // Height budget (dock-height.ts:33-52). Estimates are the GPUI
    // structure's: outside = stats row + pb-5 (56px); question region
    // = the question body's own 460px scroll cap (question_card),
    // chrome = its px-4 pt-3 pb-2 (20px). Pre-measure (column or
    // block unmeasured) the budget stays off and the body's own cap
    // stands in for the 55dvh fallback (dock_state::
    // fallback_question_cap_px); the measured cap cannot reach
    // inside question_card without editing it (seam, reported).
    let dock_budget = if has_pending_question
        && !app.dock_folded
        && !dock_reveal_pending
        && dock_column_h > 0.0
        && dock_block_slot.h > 0.0
    {
        Some(dock_height_budget(&DockHeightMeasurements {
            column_height: dock_column_h,
            outside_height: 56.0,
            before_shell_height: 0.0,
            shell_border_height: 2.0,
            content_height: (dock_block_slot.h - 56.0).max(0.0),
            question_height: Some(460.0),
            question_padding_height: 20.0,
            question_min_content_height: Some(min_content_height(0.0, f64::from(lh.prose_size))),
            question_natural_height: None,
        }))
    } else {
        None
    };
    let dock_scroll_whole = dock_budget.is_some_and(|b| b.scroll_whole_content);
    let dock_viewport_max = dock_budget.map(|b| b.viewport_max_height).unwrap_or(0.0);
    // Collapsed bar copy (question-dock.tsx:361-380): kind chip +
    // one-line preview + "Answer". Preview here is whitespace-
    // collapsed (the parser-prefix law lives in question_card,
    // read-only here); GPUI truncates to one line at render.
    let dock_bar_chip = active_question
        .as_ref()
        .map(|(_, q)| question_card_label(&q.tool, q.question_type.as_deref()).to_string());
    let dock_bar_preview = active_question
        .as_ref()
        .map(|(_, q)| q.question.split_whitespace().collect::<Vec<_>>().join(" "));
    // ─── /dockG11 ───

    let backend_ready = matches!(app.backend_status, BackendStatus::Ready);
    let composer_has_text = !app.composer_input.read(cx).value().trim().is_empty();
    let can_send = backend_ready && composer_has_text && !has_pending_question;
    let show_next_problem = is_session && practice_pause && !is_running && !can_send;

    // Show "Add a provider key" pill once backend is ready and zero provider keys exist
    let show_zero_keys_pill = backend_ready && app.settings.keys_present.is_empty();
    let show_pick_nodes_pill = !is_session && practice_mode;

    // Effective model + thinking level for the stats bar pills
    let effective_slot = session_view
        .and_then(|v| v.session_model.as_ref())
        .or(app.settings.strong.as_ref());
    let model_pill_label = effective_slot
        .map(|(_, id, _)| pretty_model(id))
        .unwrap_or_else(|| "—".to_string());
    let thinking_pill_label = effective_slot
        .and_then(|(_, _, lvl)| lvl.clone())
        .unwrap_or_else(|| "—".to_string());

    // Left stats summary (session views only)
    let stats_left: Option<String> = session_view.and_then(|v| {
        if v.context_tokens.is_none() && v.total_cost.is_none() {
            return None;
        }
        let ctx_str = v
            .context_tokens
            .map(format_tokens)
            .unwrap_or_else(|| "?".to_string());
        let cost_str = v
            .total_cost
            .map(format_usd)
            .unwrap_or_else(|| "—".to_string());
        Some(format!("{ctx_str} · {cost_str}"))
    });

    let dock_shadow = vec![BoxShadow {
        color: rgba(0x00000055).into(),
        offset: point(px(0.0), px(10.0)),
        blur_radius: px(25.0),
        spread_radius: px(-5.0),
        inset: false,
    }];

    v_flex()
        .w_full()
        // ─── dockG11 ─── container width from the adaptedW law
        // (─── QGW ─── solved input when a layout solved; else 46rem).
        .max_w(px(dock_max_w as f32))
        .mx_auto()
        .px_4()
        // Above-dock action pills: "Pick nodes" (practice draft/home) + "Add a provider key"
        // TS `composer-actions.tsx`: picker leads left; setup centers only when sole action.
        .when(show_zero_keys_pill || show_pick_nodes_pill, |el| {
            el.child(
                h_flex()
                    .w_full()
                    .mb_2()
                    .items_center()
                    .when(show_pick_nodes_pill, |el| el.justify_start())
                    .when(!show_pick_nodes_pill, |el| el.justify_center())
                    .gap_2()
                    .font_family(lh.mono_font.clone())
                    .when(show_pick_nodes_pill, |el| {
                        el.child(
                            h_flex()
                                .id("pick-nodes-pill")
                                .items_center()
                                .gap_1p5()
                                .rounded_full()
                                .border_1()
                                .border_dashed()
                                .border_color(lh.border.opacity(0.8))
                                .px_3()
                                .py_1p5()
                                .text_size(px(TEXT_XS))
                                .text_color(muted)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg).text_color(fg))
                                .tooltip(|window, cx| {
                                    Tooltip::new("Not ported yet").build(window, cx)
                                })
                                .child(Icon::new(LucideIcon::Dumbbell).size(px(14.0)))
                                .child("Pick nodes"),
                        )
                    })
                    .when(show_zero_keys_pill, |el| {
                        el.child(
                            div()
                                .id("add-provider-key-pill")
                                .rounded(px(RADIUS_SM))
                                .border_1()
                                .border_color(lh.border)
                                .bg(lh.surface)
                                .px_3()
                                .py_1p5()
                                .text_size(px(TEXT_XS))
                                .text_color(fg)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_settings_section(
                                        crate::settings::SettingsSection::Providers,
                                        window,
                                        cx,
                                    );
                                }))
                                .child("Add a provider key"),
                        )
                    }),
            )
        })
        // Transient action error line above dock (if any)
        .when_some(app.action_error.as_ref(), |el, err| {
            el.child(
                h_flex()
                    .mb_2()
                    .w_full()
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
                            .id("dismiss-action-err")
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.action_error = None;
                                cx.notify();
                            }))
                            .child(Icon::new(LucideIcon::X).size(px(14.0))),
                    ),
            )
        })
        // Persistent dock shell: rounded-2xl border bg-card shadow-lg
        .child(
            div()
                .w_full()
                .rounded(px(RADIUS_XL))
                .border_1()
                .border_color(lh.border)
                .bg(lh.surface)
                .overflow_hidden()
                .shadow(dock_shadow)
                .child(if let Some((chat_id, q)) = active_question {
                    if dock_folded_bar {
                        // ─── dockG11 ─── scroll-collapsed bar
                        // (QuestionDockBar "collapsed",
                        // question-dock.tsx:361-380): kind chip +
                        // one-line preview + "Answer ↓" (ChevronDown
                        // stands in for ArrowDown in this icon set).
                        // Click = expandAndReveal (intent + scroll).
                        let bar_hover = lh.hover_surface;
                        h_flex()
                            .id("question-dock-bar")
                            .w_full()
                            .items_center()
                            .gap(px(10.0))
                            .px_4()
                            .py_2()
                            .cursor_pointer()
                            .hover(move |s| s.bg(bar_hover.opacity(0.4)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.dock_g11_expand_on_click(cx);
                            }))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(lh.mono_font.clone())
                                    .text_size(px(TEXT_XS))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(muted)
                                    .child(dock_bar_chip.clone().unwrap_or_default()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_overflow(TextOverflow::Truncate("...".into()))
                                    .font_family(lh.prose_font.clone())
                                    .text_size(px(TEXT_SM))
                                    .text_color(muted)
                                    .child(dock_bar_preview.clone().unwrap_or_default()),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_1()
                                    .text_size(px(TEXT_XS))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(fg)
                                    .child("Answer")
                                    .child(Icon::new(LucideIcon::ChevronDown).size(px(14.0))),
                            )
                            .into_any_element()
                    } else if let Some(draft) = app
                        .question_draft
                        .as_ref()
                        .filter(|d| d.tool_call_id == q.tool_call_id)
                    {
                        let dock_el = render_active_question_dock(
                            &chat_id,
                            q,
                            draft,
                            phase,
                            qgw_solved.as_ref(),
                            cx,
                        )
                        .into_any_element();
                        if dock_scroll_whole {
                            // ─── dockG11 ─── whole-content scrolls
                            // (dock-height.ts:141,144): the viewport
                            // scrolls, stats stay outside it. Instant
                            // (no height morph).
                            v_flex()
                                .w_full()
                                .max_h(px(dock_viewport_max as f32))
                                .overflow_y_scrollbar()
                                .child(dock_el)
                                .into_any_element()
                        } else {
                            dock_el
                        }
                    } else {
                        div().into_any_element()
                    }
                } else {
                    // Composer row (`flex items-end gap-1.5 p-1.5`)
                    h_flex()
                        .w_full()
                        .items_end()
                        .gap_1p5()
                        .p_1p5()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .min_h(px(40.0))
                                .px_1p5()
                                .py_1()
                                .font_family(lh.prose_font.clone())
                                .text_size(px(lh.prose_size))
                                .child(
                                    Textarea::new(&app.composer_input)
                                        .appearance(false)
                                        .h(px(36.0)),
                                ),
                        )
                        // Inert paperclip attach button
                        .child(
                            div()
                                .id("composer-attach-btn")
                                .flex()
                                .size(px(36.0))
                                .flex_shrink_0()
                                .mb(px(2.0))
                                .items_center()
                                .justify_center()
                                .rounded(px(8.0))
                                .text_color(muted)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg).text_color(fg))
                                .tooltip(|window, cx| {
                                    Tooltip::new("Not ported yet").build(window, cx)
                                })
                                .child(Icon::new(LucideIcon::Paperclip).size(px(16.0))),
                        )
                        // Right action button: green NEXT PROBLEM, Stop square, or 40px Send (↵)
                        .child(if show_next_problem {
                            h_flex()
                                .id("next-problem-btn")
                                .h(px(40.0))
                                .flex_shrink_0()
                                .items_center()
                                .justify_center()
                                .gap_1p5()
                                .rounded(px(10.0))
                                .bg(lh.lh_success)
                                .px_4()
                                .font_family(lh.mono_font.clone())
                                .text_size(px(TEXT_XS))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(lh.background)
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.85))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.send_next_problem(window, cx);
                                }))
                                .child("NEXT PROBLEM")
                                .child(Icon::new(LucideIcon::ArrowRight).size(px(15.0)))
                                .into_any_element()
                        } else if is_running && !can_send {
                            div()
                                .id("stop-turn-btn")
                                .flex()
                                .size(px(40.0))
                                .flex_shrink_0()
                                .items_center()
                                .justify_center()
                                .rounded(px(10.0))
                                .bg(lh.hover_surface)
                                .text_color(fg)
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.85))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.abort_active_chat(cx);
                                }))
                                .child(Icon::new(LucideIcon::Square).size(px(16.0)))
                                .into_any_element()
                        } else {
                            div()
                                .id("send-turn-btn")
                                .flex()
                                .size(px(40.0))
                                .flex_shrink_0()
                                .items_center()
                                .justify_center()
                                .rounded(px(10.0))
                                .bg(fg)
                                .text_color(lh.background)
                                .when(!can_send, |el| el.opacity(0.40))
                                .when(can_send, |el| {
                                    el.cursor_pointer().hover(|s| s.opacity(0.90))
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if can_send {
                                        this.submit_composer(window, cx);
                                    }
                                }))
                                .child(Icon::new(LucideIcon::CornerDownLeft).size(px(18.0)))
                                .into_any_element()
                        })
                        .into_any_element()
                }),
        )
        // Below-shell StatsBar (`px-3 pt-2 text-xs text-muted-foreground`)
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_3()
                .px_3()
                .pt_2()
                .font_family(lh.mono_font.clone())
                .text_size(px(TEXT_XS))
                .text_color(muted)
                // Leading slot on Home: TEACH | PRACTICE segmented switch
                .when(is_home, |el| {
                    el.child(
                        h_flex()
                            .items_center()
                            .gap(px(2.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(lh.border.opacity(0.6))
                            .bg(lh.background)
                            .p(px(2.0))
                            .child(
                                div()
                                    .id("home-mode-teach")
                                    .flex()
                                    .items_center()
                                    .rounded(px(RADIUS_SM))
                                    .px_2()
                                    .py(px(2.0))
                                    .cursor_pointer()
                                    .when(!app.home_practice_mode, |el| {
                                        el.bg(hover_bg).text_color(fg)
                                    })
                                    .when(app.home_practice_mode, |el| {
                                        el.text_color(muted).hover(move |s| s.text_color(fg))
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.set_home_practice_mode(false, window, cx);
                                    }))
                                    .child("TEACH"),
                            )
                            .child(
                                h_flex()
                                    .id("home-mode-practice")
                                    .items_center()
                                    .gap_1()
                                    .rounded(px(RADIUS_SM))
                                    .px_2()
                                    .py(px(2.0))
                                    .cursor_pointer()
                                    .when(app.home_practice_mode, |el| {
                                        el.bg(hover_bg).text_color(fg)
                                    })
                                    .when(!app.home_practice_mode, |el| {
                                        el.text_color(muted).hover(move |s| s.text_color(fg))
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.set_home_practice_mode(true, window, cx);
                                    }))
                                    .child(Icon::new(LucideIcon::Dumbbell).size(px(12.0)))
                                    .child("PRACTICE"),
                            ),
                    )
                })
                // Left slot on Session: `{context} · {cost}`
                .when_some(stats_left, |el, summary| {
                    el.child(div().flex_shrink_0().text_color(muted).child(summary))
                })
                // Middle slot: DictationBar (STT3c). Idle: quiet pill whose
                // label is the error when one is showing; a keyless/setup
                // error clicks through to Settings Providers (oracle rows
                // "keys"/"dictation", dictation.tsx:356-359 — GPUI's closest
                // surface is Providers). Active: destructive Stop pill +
                // pulsing dot + 48-cell meter strip (dictation.tsx:365-376).
                // parity: learnharness/components/dictation.tsx:332-377 — spec 06 §2.10
                .child({
                    let phase = app.dictation.phase();
                    let error = app.dictation.error().map(str::to_string);
                    if phase == lh_core::dictation::RecorderPhase::Idle {
                        let deep_link = app.dictation.error_is_setup()
                            || error.as_deref() == Some(crate::dictation::ERR_KEYLESS_DEEPGRAM);
                        let label = error.clone().unwrap_or_else(|| "Dictate".into());
                        let tooltip = label.clone();
                        h_flex()
                            .id("stats-dictate-bar")
                            .flex_1()
                            .min_w_0()
                            .h(px(28.0))
                            .items_center()
                            .justify_center()
                            .gap_1p5()
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(lh.border.opacity(0.5))
                            .bg(lh.surface.opacity(0.5))
                            .text_color(muted)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg.opacity(0.6)).text_color(fg))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if deep_link {
                                    this.dictation.clear_error();
                                    this.open_settings_section(
                                        crate::settings::SettingsSection::Providers,
                                        window,
                                        cx,
                                    );
                                } else {
                                    this.toggle_dictation(window, cx);
                                }
                            }))
                            .tooltip(move |window, cx| {
                                Tooltip::new(tooltip.clone()).build(window, cx)
                            })
                            .child(Icon::new(LucideIcon::Mic).size(px(13.0)))
                            .child(label)
                            .into_any_element()
                    } else {
                        let stopping = phase == lh_core::dictation::RecorderPhase::Stopping;
                        let stop_hover = lh.lh_error.opacity(0.2);
                        let levels: Vec<f32> = app.dictation.meter_levels().to_vec();
                        h_flex()
                            .id("stats-dictate-bar")
                            .flex_1()
                            .min_w_0()
                            .h(px(28.0))
                            .items_center()
                            .gap_2()
                            .child(
                                h_flex()
                                    .id("stats-dictate-stop")
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_1p5()
                                    .h(px(28.0))
                                    .px_2()
                                    .rounded(px(6.0))
                                    .bg(lh.lh_error.opacity(0.1))
                                    .text_color(lh.lh_error)
                                    .when(stopping, |el| el.opacity(0.6))
                                    .when(!stopping, |el| {
                                        el.cursor_pointer()
                                            .hover(move |s| s.bg(stop_hover))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.toggle_dictation(window, cx);
                                            }))
                                    })
                                    .tooltip(|window, cx| {
                                        Tooltip::new("Stop dictation (Esc)").build(window, cx)
                                    })
                                    .child(
                                        Icon::new(if stopping {
                                            LucideIcon::LoaderCircle
                                        } else {
                                            LucideIcon::Mic
                                        })
                                        .size(px(13.0)),
                                    )
                                    .child("Stop"),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(6.0))
                                    .rounded_full()
                                    .bg(lh.lh_error),
                            )
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .h(px(16.0))
                                    .items_center()
                                    .gap(px(2.0))
                                    .children(levels.into_iter().map(|v| {
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .rounded_full()
                                            .bg(fg.opacity(0.4))
                                            .h(px(crate::dictation::meter_cell_height_px(v)))
                                            .into_any_element()
                                    })),
                            )
                            .into_any_element()
                    }
                })
                // Right slot: model pill + thinking pill
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1p5()
                        .child(
                            h_flex()
                                .id("stats-model-pill")
                                .items_center()
                                .gap_1p5()
                                .rounded_full()
                                .border_1()
                                .border_color(lh.border)
                                .bg(lh.surface.opacity(0.85))
                                .px_2p5()
                                .py_1()
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_settings_section(
                                        crate::settings::SettingsSection::Agent,
                                        window,
                                        cx,
                                    );
                                }))
                                .child(div().text_color(fg).child(model_pill_label))
                                .child(div().text_color(muted).child("▾")),
                        )
                        .child(
                            h_flex()
                                .id("stats-thinking-pill")
                                .items_center()
                                .gap_1p5()
                                .rounded_full()
                                .border_1()
                                .border_color(lh.border)
                                .bg(lh.surface.opacity(0.85))
                                .px_2p5()
                                .py_1()
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.cycle_thinking_level(cx);
                                }))
                                .child(div().text_color(fg).child(thinking_pill_label))
                                .child(div().text_color(muted).child("▾")),
                        ),
                ),
        )
}

/// Render the session floating bottom overlay (96px fade gradient + dock + stats bar).
/// Mirrors `learnharness/components/chat.tsx` `DockOverlay`.
pub fn render_session_dock_overlay(
    app: &LearnHarnessApp,
    cx: &Context<LearnHarnessApp>,
) -> impl IntoElement {
    let lh = LhTheme::global(cx).clone();
    let practice = app
        .session_view
        .as_ref()
        .map(|v| v.practice)
        .unwrap_or(false);

    // ─── dockG11 ─── plan marginalia inputs: bare live diagram
    // (plan_view popup paint over plan_nodes/edges) in the dock
    // band's right flank while a question owns the band
    // (chat.tsx:3061-3087, plan-window.tsx:46-73). plan_view API
    // exists in-tree, so the mount is built (contract 5).
    let dock_has_question = app
        .session_view
        .as_ref()
        .is_some_and(|v| latest_unanswered_question(v).is_some());
    let dock_has_plan = app
        .session_view
        .as_ref()
        .is_some_and(|v| !v.plan_nodes.is_empty());
    let dock_block_slot = bounds_snapshot(&app.dock_block_bounds);
    let dock_column_slot = bounds_snapshot(&app.dock_column_bounds);
    let dock_block_w = if dock_block_slot.w > 0.0 {
        dock_block_slot.w
    } else if dock_column_slot.w > 0.0 {
        dock_column_slot.w
    } else {
        f64::from(app.transcript_scroll.bounds().size.width)
    };
    // ─── QGW ─── same solved input as the shell (cache hit after the
    // shell's solve in the same frame; the flank follows adaptedW).
    let dock_overlay_reveal_pending = app
        .session_view
        .as_ref()
        .and_then(latest_unanswered_question)
        .and_then(|q| {
            app.question_draft
                .as_ref()
                .filter(|d| d.tool_call_id == q.tool_call_id)
        })
        .is_some_and(|d| reveal_pending(d.requires_reveal, d.revealed));
    let dock_w = dock_g11_width(
        dock_block_w,
        QGW_ADAPTIVE_DEFAULT_ON,
        !app.dock_folded,
        dock_overlay_reveal_pending,
        solved_dock_width_input(qgw_solved_for(app, dock_block_w, cx).as_ref()),
    );
    let dock_flank = plan_flank_width(dock_block_w, dock_w);
    let dock_marginalia_on = marginalia_visible(!app.dock_folded, dock_flank);
    let dock_marginalia_paint = if dock_has_question && dock_has_plan && dock_block_w > 0.0 {
        app.session_view.as_ref().map(|view| {
            Arc::new(popup_paint(
                view,
                &GpuiLabelMeasure::new(cx, &lh.prose_font),
            ))
        })
    } else {
        None
    };
    // Measuring canvas (stage idiom): the solid block's bounds feed
    // the reserve offer + width stamps in app_view (change-only
    // notify via StageBounds::record).
    let dock_measure_slot = app.dock_block_bounds.clone();
    let dock_measure_weak = cx.entity().downgrade();
    let dock_measure_el = div()
        .absolute()
        .left(px(0.0))
        .top(px(0.0))
        .right(px(0.0))
        .bottom(px(0.0))
        .child(
            canvas(
                move |bounds, window, _cx| {
                    let changed = {
                        let mut guard = dock_measure_slot.lock().unwrap_or_else(|p| p.into_inner());
                        guard.record(
                            f32::from(bounds.origin.x) as f64,
                            f32::from(bounds.origin.y) as f64,
                            f32::from(bounds.size.width) as f64,
                            f32::from(bounds.size.height) as f64,
                        )
                    };
                    if changed {
                        let weak = dock_measure_weak.clone();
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
    // ─── /dockG11 ───

    v_flex()
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .w_full()
        // 96px top gradient fade from transparent to page background
        .child(div().w_full().h(px(96.0)).bg(linear_gradient(
            180.0,
            linear_color_stop(lh.background.opacity(0.0), 0.0),
            linear_color_stop(lh.background, 1.0),
        )))
        .child(
            div()
                .relative()
                .w_full()
                .bg(lh.background)
                .pb_5()
                .child(render_dock_shell_and_stats(
                    app, false, // is_home
                    true,  // is_session
                    practice, cx,
                ))
                // ─── dockG11 ─── passive block measure + plan
                // marginalia flank (left 50% + dockW/2 + 16,
                // bottom-5 top-0 right-4; faded instantly when
                // folded or flank < 220, click opens the popup).
                .child(dock_measure_el)
                .when_some(dock_marginalia_paint, |el: Div, paint| {
                    let left = dock_block_w / 2.0 + dock_w / 2.0 + 16.0;
                    // Both branches end as AnyElement (the click
                    // branch is Stateful<Div> via .id()).
                    let flank_el: AnyElement = if dock_marginalia_on {
                        div()
                            .id("plan-marginalia")
                            .absolute()
                            .top_0()
                            .bottom(px(20.0))
                            .left(px(left as f32))
                            .right(px(16.0))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.plan_popup_open = true;
                                cx.notify();
                            }))
                            .child(plan_canvas_element(paint, lh.clone()))
                            .into_any_element()
                    } else {
                        div()
                            .absolute()
                            .top_0()
                            .bottom(px(20.0))
                            .left(px(left as f32))
                            .right(px(16.0))
                            .opacity(0.0)
                            .child(plan_canvas_element(paint, lh.clone()))
                            .into_any_element()
                    };
                    el.child(flank_el)
                }),
        )
}
