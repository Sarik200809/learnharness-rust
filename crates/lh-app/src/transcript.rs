//! Scrolling session transcript, 60px top bar, plan popup, and message row renderers.
//!
//! Mirrors `learnharness/components/chat.tsx`, `components/top-bar.tsx`,
//! `components/phase-divider.tsx`, `components/practice-cards.tsx`,
//! and `components/ai-elements/reasoning.tsx`.

use std::collections::HashMap;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    h_flex, scroll::ScrollableElement as _, text::TextView, tooltip::Tooltip, v_flex, Icon,
};
use gpui_kit::{prelude::FluentBuilder as _, *};
use lh_server::{QuestionView, SessionView, ViewItem};

use crate::app_view::{BackendStatus, LearnHarnessApp};
use crate::math_plugin::math_plugins_for_theme;
use crate::mermaid_plugin::mermaid_plugin_for_theme;
use crate::question_card::{render_answered_question, render_status_badge, render_thinking_block};
use crate::sidebar::render_sidebar_reopen_button;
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

/// Render the plan popup overlay when the top-bar `PLAN` chip is opened.
pub fn render_plan_popup(view: &SessionView, cx: &Context<LearnHarnessApp>) -> impl IntoElement {
    let lh = LhTheme::global(cx).clone();
    let hover_bg = lh.hover_surface;
    let fg = lh.text;
    let muted = lh.text_muted;

    let labels: HashMap<&str, &str> = view
        .plan_nodes
        .iter()
        .map(|(id, label)| (id.as_str(), label.as_str()))
        .collect();

    let mut nodes_col = v_flex().gap_2();
    for (i, (id, label)) in view.plan_nodes.iter().enumerate() {
        nodes_col = nodes_col.child(
            h_flex()
                .items_center()
                .gap_2p5()
                .rounded(px(RADIUS_MD))
                .border_1()
                .border_color(lh.border)
                .bg(lh.background)
                .px_3()
                .py_2()
                .child(
                    div()
                        .font_family(lh.mono_font.clone())
                        .text_size(px(TEXT_XS))
                        .text_color(muted)
                        .child(format!("{:02}", i + 1)),
                )
                .child(
                    div()
                        .flex_1()
                        .font_family(lh.prose_font.clone())
                        .text_size(px(TEXT_BASE))
                        .text_color(fg)
                        .child(label.clone()),
                )
                .child(
                    div()
                        .font_family(lh.mono_font.clone())
                        .text_size(px(TEXT_XS))
                        .text_color(muted.opacity(0.7))
                        .child(id.clone()),
                ),
        );
    }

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
                .w(px(640.0))
                .max_w_full()
                .max_h(px(560.0))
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
                        .h(px(52.0))
                        .px_4()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(lh.border)
                        .child(
                            v_flex().child(
                                div()
                                    .font_family(lh.title_font.clone())
                                    .text_size(px(TEXT_XL))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(fg)
                                    .child("The plan"),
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
                .child(
                    v_flex()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .p_4()
                        .gap_3()
                        .child(nodes_col)
                        .when(!view.plan_edges.is_empty(), |el| {
                            let mut edges_col =
                                v_flex().gap_1().pt_2().border_t_1().border_color(lh.border);
                            for (from, to) in &view.plan_edges {
                                let fl =
                                    labels.get(from.as_str()).copied().unwrap_or(from.as_str());
                                let tl = labels.get(to.as_str()).copied().unwrap_or(to.as_str());
                                edges_col = edges_col.child(
                                    div()
                                        .font_family(lh.mono_font.clone())
                                        .text_size(px(TEXT_XS))
                                        .text_color(muted)
                                        .child(format!("{fl} → {tl}")),
                                );
                            }
                            el.child(edges_col)
                        }),
                ),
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
    // Reserve space at bottom so the last transcript row clears the floating dock overlay.
    let dock_reserve_px = match active_q {
        Some(q) if q.free_text => 440.0,
        Some(_) => 640.0,
        None => 210.0,
    };

    let mut content = v_flex()
        .w_full()
        .when_some(lh.transcript_max_rem, |el, max_rem| {
            el.max_w(px((max_rem + 1.0) * 16.0)).mx_auto()
        })
        .px_6()
        .pt_4()
        .pb(px(dock_reserve_px))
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
                // Minimal adaptation (compile-unverified): the inline
                // card keeps its (id, title) tuple signature this wave;
                // statuses/`current` ride the block for the DAG wave.
                let nodes: Vec<(String, String)> = block
                    .nodes
                    .iter()
                    .map(|n| (n.id.clone(), n.title.clone()))
                    .collect();
                content = content.child(render_inline_plan_card(&nodes, &block.edges, cx));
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
                .with_stage_open(LearnHarnessApp::stage_open_callback(cx)); // PZWIRE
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
    let mermaid =
        mermaid_plugin_for_theme(&lh).with_stage_open(LearnHarnessApp::stage_open_callback(cx)); // PZWIRE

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
    let mermaid =
        mermaid_plugin_for_theme(lh).with_stage_open(LearnHarnessApp::stage_open_callback(cx)); // PZWIRE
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
    let mermaid =
        mermaid_plugin_for_theme(&lh).with_stage_open(LearnHarnessApp::stage_open_callback(cx)); // PZWIRE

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
fn render_inline_plan_card(
    nodes: &[(String, String)],
    _edges: &[(String, String)],
    cx: &Context<LearnHarnessApp>,
) -> impl IntoElement {
    let lh = LhTheme::global(cx);
    let hover_bg = lh.hover_surface;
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
                        .child(format!("LESSON PLAN · {} NODES", nodes.len())),
                )
                .child("Open ›"),
        )
        .child(
            h_flex()
                .flex_wrap()
                .gap_1p5()
                .children(nodes.iter().map(|(_, title)| {
                    div()
                        .rounded(px(RADIUS_SM))
                        .border_1()
                        .border_color(lh.lh_line_strong.opacity(0.55))
                        .bg(lh.background)
                        .px_2()
                        .py_1()
                        .font_family(lh.prose_font.clone())
                        .text_size(px(TEXT_SM))
                        .text_color(lh.text)
                        .child(title.clone())
                })),
        )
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
