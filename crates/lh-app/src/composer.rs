//! Floating bottom dock overlay: setup pill, persistent `rounded-2xl` composer/question shell,
//! and below-dock StatsBar (context/cost, Dictate bar, model pill, thinking pill).
//!
//! Mirrors `learnharness/components/composer.tsx`, `components/stats-bar.tsx`,
//! `components/model-picker-pill.tsx`, `components/setup-cta.tsx`, and `components/chat.tsx` `DockOverlay`.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, h_flex, input::Textarea, tooltip::Tooltip, v_flex};
use gpui_kit::{prelude::FluentBuilder as _, *};

use crate::app_view::{BackendStatus, LearnHarnessApp};
use crate::format::{format_tokens, format_usd, pretty_model};
use crate::question_card::render_active_question_dock;
use crate::theme::{LhTheme, RADIUS_SM, RADIUS_XL, TEXT_XS};
use crate::transcript::latest_unanswered_question;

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

    let active_question = session_view
        .and_then(|v| latest_unanswered_question(v).map(|q| (v.chat_id.clone(), q)));
    let has_pending_question = active_question.is_some();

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
        .max_w(px(736.0))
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
                    if let Some(draft) = app
                        .question_draft
                        .as_ref()
                        .filter(|d| d.tool_call_id == q.tool_call_id)
                    {
                        render_active_question_dock(&chat_id, q, draft, phase, cx)
                            .into_any_element()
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
                    el.child(
                        div()
                            .flex_shrink_0()
                            .text_color(muted)
                            .child(summary),
                    )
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
                            || error.as_deref()
                                == Some(crate::dictation::ERR_KEYLESS_DEEPGRAM);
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
                        let stopping =
                            phase == lh_core::dictation::RecorderPhase::Stopping;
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
                                    .child(Icon::new(if stopping {
                                        LucideIcon::LoaderCircle
                                    } else {
                                        LucideIcon::Mic
                                    }).size(px(13.0)))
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
    let practice = app.session_view.as_ref().map(|v| v.practice).unwrap_or(false);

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
                .w_full()
                .bg(lh.background)
                .pb_5()
                .child(render_dock_shell_and_stats(
                    app,
                    false, // is_home
                    true,  // is_session
                    practice,
                    cx,
                )),
        )
}
