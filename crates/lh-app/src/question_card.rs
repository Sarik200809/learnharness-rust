//! Interactive question dock card, answered question summary card,
//! confidence rail, and unified user thinking block.
//!
//! Mirrors `learnharness/components/question-dock.tsx`,
//! `learnharness/components/answered-card.tsx`,
//! `learnharness/components/confidence-rail.tsx`, and
//! `learnharness/components/thinking-block.tsx`.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    h_flex,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    scroll::ScrollableElement as _,
    text::TextView,
    v_flex, Icon,
};
use gpui_kit::{prelude::FluentBuilder as _, *};
use lh_core::question::QuestionAnswer;
use lh_server::QuestionView;

use crate::app_view::LearnHarnessApp;
use crate::assets::{GLYPH_CHECK_PATH, GLYPH_X_PATH};
use crate::format::{
    nearest_confidence_index, option_letter, question_card_label, CONFIDENCE_COLORS,
    CONFIDENCE_STOPS, DEFAULT_CONFIDENCE_INDEX,
};
use crate::math_plugin::math_plugins_for_theme;
use crate::mermaid_plugin::mermaid_plugin_for_theme;
use crate::theme::{LhTheme, RADIUS_LG, RADIUS_MD, RADIUS_SM, TEXT_BASE, TEXT_SM, TEXT_XS};

/// Mutable draft state for the currently active unanswered question.
pub struct QuestionDraft {
    pub tool_call_id: String,
    pub selected: Vec<usize>,
    pub dont_know: bool,
    /// Index into [`CONFIDENCE_STOPS`] (`[0, 30, 50, 70, 90, 100]`), default 2 (50%).
    pub confidence_idx: usize,
    pub other_selected: bool,
    pub other_input: Entity<InputState>,
    pub thinking_input: Entity<TextareaState>,
    pub free_text_input: Entity<TextareaState>,
    pub submitting: bool,
    pub _subscriptions: Vec<Subscription>,
}

impl QuestionDraft {
    /// Create fresh interactive input state for a question tool call.
    pub fn new(
        tool_call_id: String,
        question: &QuestionView,
        window: &mut Window,
        cx: &mut Context<LearnHarnessApp>,
    ) -> Self {
        let thinking_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Why this answer? Whatever comes to mind.")
                .auto_grow(2, 6)
                .submit_on_enter(true)
        });

        let free_text_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Type your answer…")
                .auto_grow(2, 6)
                .submit_on_enter(true)
        });

        let other_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Type your own answer…"));

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe_in(
            &thinking_input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { shift: false, .. } => {
                    this.submit_active_question(window, cx);
                }
                InputEvent::Change => cx.notify(),
                _ => {}
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &free_text_input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { shift: false, .. } => {
                    this.submit_active_question(window, cx);
                }
                InputEvent::Change => cx.notify(),
                _ => {}
            },
        ));
        let multi = question.multi_select;
        subscriptions.push(cx.subscribe_in(
            &other_input,
            window,
            move |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    this.submit_active_question(window, cx);
                }
                InputEvent::Change => {
                    let has_val = !input.read(cx).value().is_empty();
                    if has_val {
                        if let Some(d) = this.question_draft.as_mut() {
                            d.other_selected = true;
                            d.dont_know = false;
                            if !multi {
                                d.selected.clear();
                            }
                        }
                    }
                    cx.notify();
                }
                _ => {}
            },
        ));

        Self {
            tool_call_id,
            selected: Vec::new(),
            dont_know: false,
            confidence_idx: DEFAULT_CONFIDENCE_INDEX,
            other_selected: false,
            other_input,
            thinking_input,
            free_text_input,
            submitting: false,
            _subscriptions: subscriptions,
        }
    }

    pub fn confidence_value(&self) -> u8 {
        CONFIDENCE_STOPS
            .get(self.confidence_idx)
            .copied()
            .unwrap_or(50)
    }

    /// Build the [`QuestionAnswer`] payload from current draft inputs.
    pub fn build_answer(&self, question: &QuestionView, cx: &App) -> QuestionAnswer {
        let thinking_raw = self.thinking_input.read(cx).value().to_string();
        let thinking = non_empty_trimmed(&thinking_raw);

        let text = if question.free_text {
            let raw = self.free_text_input.read(cx).value().to_string();
            non_empty_trimmed(&raw)
        } else if !question.graded && self.other_selected {
            let raw = self.other_input.read(cx).value().to_string();
            non_empty_trimmed(&raw)
        } else {
            None
        };

        let is_graded_choice =
            question.graded && !question.free_text && !question.options.is_empty();
        // TS `buildAnswer`: confidence is always sent on quiz answers unless "I don't know".
        let confidence = if is_graded_choice && !self.dont_know {
            Some(self.confidence_value())
        } else {
            None
        };

        QuestionAnswer {
            selected: if self.dont_know {
                Vec::new()
            } else {
                self.selected.clone()
            },
            text: if self.dont_know { None } else { text },
            thinking,
            confidence,
            dont_know: self.dont_know,
            dismissed: false,
        }
    }

    /// Whether the learner has provided enough input to enable Submit.
    pub fn can_submit(&self, question: &QuestionView, cx: &App) -> bool {
        if self.submitting {
            return false;
        }
        if self.dont_know {
            return true;
        }
        if !self.selected.is_empty() {
            return true;
        }
        if question.free_text {
            return !self.free_text_input.read(cx).value().trim().is_empty();
        }
        if !question.graded && self.other_selected {
            return !self.other_input.read(cx).value().trim().is_empty();
        }
        false
    }
}

pub fn non_empty_trimmed(s: &str) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Small 15%-tinted status badge matching `learnharness/components/ui/status-badge.tsx`.
pub fn render_status_badge(label: &str, color: Option<Hsla>, lh: &LhTheme) -> impl IntoElement {
    let fg = color.unwrap_or(lh.text_muted);
    let bg = color
        .map(|c| c.opacity(0.15))
        .unwrap_or_else(|| lh.hover_surface);
    div()
        .px(px(6.0))
        .py(px(1.5))
        .rounded(px(RADIUS_SM))
        .bg(bg)
        .font_family(lh.mono_font.clone())
        .text_size(px(TEXT_XS))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .child(label.to_uppercase())
}

/// Unified user-thinking disclosure row (`learnharness/components/thinking-block.tsx`).
/// Full-width card band (or rail-only when `in_card = true`), 50% italic prose body.
pub fn render_thinking_block(
    key: String,
    text: &str,
    in_card: bool,
    app: &LearnHarnessApp,
    cx: &Context<LearnHarnessApp>,
) -> impl IntoElement {
    let lh = LhTheme::global(cx).clone();
    let open = lh.expand_user_thinking ^ app.toggled_user_thinking.contains(&key);
    let toggle_key = key.clone();
    let fg = lh.text;
    let muted = lh.text_muted;

    v_flex()
        .w_full()
        .when(!in_card, |el| el.my_2().bg(lh.surface))
        .when(in_card, |el| el.mt_2p5())
        .border_l(px(4.0))
        .border_color(muted.opacity(0.30))
        .py_1()
        .pl(px(14.0))
        .pr_4()
        .child(
            h_flex()
                .id(ElementId::Name(format!("user-think-{key}").into()))
                .w_full()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .font_family(lh.mono_font.clone())
                .text_size(px(TEXT_XS))
                .font_weight(FontWeight::MEDIUM)
                .text_color(muted)
                .hover(move |s| s.text_color(fg))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.toggled_user_thinking.remove(&toggle_key) {
                        this.toggled_user_thinking.insert(toggle_key.clone());
                    }
                    cx.notify();
                }))
                .child("YOUR THINKING")
                .child(
                    Icon::new(if open {
                        LucideIcon::ChevronUp
                    } else {
                        LucideIcon::ChevronDown
                    })
                    .size(px(14.0)),
                ),
        )
        .when(open && !text.trim().is_empty(), |el| {
            el.child(
                div()
                    .mt_1p5()
                    .font_family(lh.prose_font.clone())
                    .text_size(px(15.0))
                    .line_height(relative(1.5))
                    .italic()
                    .text_color(fg.opacity(0.50))
                    .child(text.trim().to_string()),
            )
        })
}

/// Static confidence rail for answered quiz cards (`learnharness/components/confidence-rail.tsx`).
pub fn render_static_confidence_rail(value: u8, lh: &LhTheme) -> impl IntoElement {
    let idx = nearest_confidence_index(value);
    let fill_color: Hsla = rgb(CONFIDENCE_COLORS[idx]).into();
    let frac = (value.min(100) as f32) / 100.0;
    let tick_color = lh.text.opacity(0.35);

    div()
        .relative()
        .flex_1()
        .min_w_0()
        .h(px(6.0))
        .rounded_full()
        .border_1()
        .border_color(lh.border)
        .bg(lh.background)
        .overflow_hidden()
        // Stop ticks at 30%, 50%, 70%, 90% under the fill
        .children([0.30_f32, 0.50, 0.70, 0.90].into_iter().map(|pos| {
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(pos))
                .w(px(1.0))
                .bg(tick_color)
        }))
        // Colored fill bar
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .w(relative(frac))
                .rounded_l_full()
                .bg(fill_color),
        )
}

/// Interactive 6-stop confidence slider matching `learnharness/components/question-dock.tsx:830-888`.
fn render_interactive_confidence_slider(
    draft: &QuestionDraft,
    lh: &LhTheme,
    cx: &Context<LearnHarnessApp>,
) -> impl IntoElement {
    let idx = draft.confidence_idx.min(CONFIDENCE_STOPS.len() - 1);
    let value = CONFIDENCE_STOPS[idx];
    let fill_color: Hsla = rgb(CONFIDENCE_COLORS[idx]).into();
    let frac = (value as f32) / 100.0;
    let tick_color = lh.text.opacity(0.35);
    let disabled = draft.dont_know || draft.submitting;

    // 6 clickable stop zones overlaid over the painted 6px rail + 16px circular thumb.
    div()
        .relative()
        .flex_1()
        .min_w_0()
        .h(px(16.0))
        .flex()
        .items_center()
        // Rail inset 8px on both ends so 0% and 100% thumb centers sit flush at the rail ends
        .child(
            div()
                .relative()
                .w_full()
                .mx(px(8.0))
                .h(px(6.0))
                .rounded_full()
                .border_1()
                .border_color(lh.border)
                .bg(lh.background)
                .overflow_hidden()
                .children([0.30_f32, 0.50, 0.70, 0.90].into_iter().map(|pos| {
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(relative(pos))
                        .w(px(1.0))
                        .bg(tick_color)
                }))
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left_0()
                        .w(relative(frac))
                        .bg(fill_color),
                ),
        )
        // 16px colored circular thumb positioned at `frac` along the inset track
        .child(
            div()
                .absolute()
                .left(px(8.0))
                .right(px(8.0))
                .top_0()
                .bottom_0()
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left(relative(frac))
                        .ml(px(-8.0))
                        .size(px(16.0))
                        .rounded_full()
                        .bg(fill_color),
                ),
        )
        // Invisible stop click targets across the track for instant snapping
        .when(!disabled, |el| {
            el.child(h_flex().absolute().inset_0().children(
                CONFIDENCE_STOPS.iter().enumerate().map(|(stop_idx, _)| {
                    div()
                        .id(ElementId::Name(format!("conf-stop-{stop_idx}").into()))
                        .flex_1()
                        .h_full()
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(d) = this.question_draft.as_mut() {
                                d.confidence_idx = stop_idx;
                                cx.notify();
                            }
                        }))
                }),
            ))
        })
}

/// Render an answered question summary card inside the transcript.
/// Mirrors `learnharness/components/answered-card.tsx` and `.scratch/ts-screens/teach-up29.png`.
pub fn render_answered_question(
    chat_id: &str,
    q: &QuestionView,
    app: &LearnHarnessApp,
    cx: &Context<LearnHarnessApp>,
) -> impl IntoElement {
    let lh = LhTheme::global(cx).clone();
    let Some(ans) = q.answer.as_ref() else {
        return v_flex().into_any_element();
    };

    if ans.dismissed {
        return div()
            .w_full()
            .rounded(px(RADIUS_LG))
            .border_1()
            .border_color(lh.border)
            .bg(lh.surface)
            .p_4()
            .font_family(lh.prose_font.clone())
            .text_size(px(TEXT_BASE))
            .text_color(lh.text_muted)
            .child(format!("{} — skipped", q.question))
            .into_any_element();
    }

    let is_quiz = q.graded && !q.free_text;
    let is_explain = q.free_text;
    let label = question_card_label(&q.tool, q.question_type.as_deref());

    let q_md_id = ElementId::Name(format!("ans-q-{chat_id}-{}", q.tool_call_id).into());
    let det_md_id = ElementId::Name(format!("ans-det-{chat_id}-{}", q.tool_call_id).into());
    let exp_md_id = ElementId::Name(format!("ans-exp-{chat_id}-{}", q.tool_call_id).into());
    let comm_md_id = ElementId::Name(format!("ans-comm-{chat_id}-{}", q.tool_call_id).into());
    let (math_inline, math_block) = math_plugins_for_theme(&lh);
    let mermaid = mermaid_plugin_for_theme(&lh);

    let why_key = format!("{chat_id}/{}", q.tool_call_id);
    let why_open = app.open_why.contains(&why_key);
    let why_toggle_key = why_key.clone();

    let mut outer = v_flex().w_full().gap_2();

    // Lifted reading-thinking block above the card when present
    if let Some(rt) = ans.reading_thinking.as_deref().filter(|s| !s.is_empty()) {
        outer = outer.child(render_thinking_block(
            format!("read-{chat_id}-{}", q.tool_call_id),
            rt,
            false,
            app,
            cx,
        ));
    }

    let mut card = v_flex()
        .w_full()
        .rounded(px(RADIUS_LG))
        .border_1()
        .border_color(lh.border)
        .bg(lh.surface)
        .p_4()
        .text_color(lh.text)
        // Eyebrow + status badge
        .child(
            h_flex()
                .mb_1()
                .items_center()
                .gap_2()
                .font_family(lh.mono_font.clone())
                .text_size(px(TEXT_XS))
                .font_weight(FontWeight::MEDIUM)
                .text_color(lh.text_muted)
                .child(label)
                .when(is_quiz, |el| {
                    if ans.dont_know {
                        el.child(render_status_badge("didn't know", None, &lh))
                    } else if ans.correct == Some(true) {
                        el.child(render_status_badge("correct", Some(lh.lh_success), &lh))
                    } else if ans.correct == Some(false) {
                        el.child(render_status_badge("incorrect", Some(lh.lh_error), &lh))
                    } else {
                        el
                    }
                }),
        )
        // Question prompt
        .child(
            div()
                .mb_3()
                .font_family(lh.prose_font.clone())
                .text_size(px(lh.prose_size))
                .font_weight(FontWeight::MEDIUM)
                .line_height(relative(1.45))
                .text_color(lh.text)
                .child(
                    TextView::markdown(q_md_id, q.question.clone())
                        .selectable(true)
                        .w_full()
                        .plugin(math_inline.clone())
                        .plugin(math_block.clone())
                        .plugin(mermaid.clone()),
                ),
        )
        // Optional details
        .when_some(
            q.details.as_ref().filter(|d| !d.trim().is_empty()),
            |el, details| {
                el.child(
                    div()
                        .mb_3()
                        .font_family(lh.prose_font.clone())
                        .text_size(px(TEXT_BASE))
                        .text_color(lh.text_muted)
                        .child(
                            TextView::markdown(det_md_id, details.clone())
                                .selectable(true)
                                .w_full()
                                .plugin(math_inline.clone())
                                .plugin(math_block.clone())
                                .plugin(mermaid.clone()),
                        ),
                )
            },
        );

    // Options list (choice questions)
    if !q.options.is_empty() || ans.other.is_some() {
        let mut opts_col = v_flex().w_full().gap_1p5();
        for (pos, opt) in q.options.iter().enumerate() {
            let sel = ans.selected_indices.contains(&opt.index);
            let is_correct = is_quiz && ans.correct_indices.contains(&opt.index);
            let letter = option_letter(pos);

            let (row_border, row_bg) = if sel && is_correct {
                (lh.lh_success.opacity(0.60), lh.lh_success.opacity(0.10))
            } else if sel && !is_correct && is_quiz {
                (lh.lh_error.opacity(0.60), lh.lh_error.opacity(0.10))
            } else if sel && !is_quiz {
                (lh.text, lh.hover_surface)
            } else if !sel && is_correct {
                (lh.lh_success.opacity(0.40), gpui_kit::transparent_black())
            } else {
                (lh.border, gpui_kit::transparent_black())
            };

            let mark_color = if is_correct {
                lh.lh_success
            } else {
                lh.lh_error
            };
            let text_color = if sel { lh.text } else { lh.text_muted };

            opts_col = opts_col.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .rounded(px(RADIUS_MD))
                    .border_1()
                    .border_color(row_border)
                    .bg(row_bg)
                    .px_3()
                    .py_1p5()
                    .child(
                        div()
                            .w(px(12.0))
                            .flex_shrink_0()
                            .text_center()
                            .font_family(lh.mono_font.clone())
                            .text_size(px(TEXT_XS))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(lh.text_muted.opacity(0.7))
                            .child(letter),
                    )
                    .when(is_quiz && (is_correct || sel), |el| {
                        el.child(
                            svg()
                                .path(if is_correct {
                                    GLYPH_CHECK_PATH
                                } else {
                                    GLYPH_X_PATH
                                })
                                .size(px(14.0))
                                .flex_shrink_0()
                                .text_color(mark_color),
                        )
                    })
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .font_family(lh.prose_font.clone())
                                    .text_size(px(15.0))
                                    .line_height(relative(1.4))
                                    .text_color(text_color)
                                    // Math plugins registered; the oracle
                                    // `calc(100%+0.4em)` label cap is not
                                    // computable inside render_inline (no
                                    // container width) — interim is atomic
                                    // wrap, see math_plugin module docs.
                                    .child(
                                        TextView::markdown(
                                            ElementId::Name(
                                                format!(
                                                    "ans-opt-{chat_id}-{}-{}",
                                                    q.tool_call_id, opt.index
                                                )
                                                .into(),
                                            ),
                                            opt.label.clone(),
                                        )
                                        .selectable(false)
                                        .w_full()
                                        .plugin(math_inline.clone())
                                        .plugin(math_block.clone())
                                        .plugin(mermaid.clone()),
                                    ),
                            )
                            .when_some(
                                (!is_quiz).then_some(opt.description.as_ref()).flatten(),
                                |el, desc| {
                                    el.child(
                                        div()
                                            .font_family(lh.prose_font.clone())
                                            .text_size(px(TEXT_SM))
                                            .text_color(lh.text_muted)
                                            .child(desc.clone()),
                                    )
                                },
                            ),
                    ),
            );
        }

        if let Some(other) = ans.other.as_ref() {
            opts_col = opts_col.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .rounded(px(RADIUS_MD))
                    .border_1()
                    .border_color(lh.text)
                    .bg(lh.hover_surface)
                    .px_3()
                    .py_1p5()
                    .font_family(lh.prose_font.clone())
                    .text_size(px(15.0))
                    .text_color(lh.text)
                    .child(format!("“{other}”")),
            );
        }

        card = card.child(opts_col);
    }

    // Learner free-text answer (recall/explain)
    if let Some(text) = ans.text.as_ref().filter(|t| !t.is_empty()) {
        card = card.child(
            div()
                .mt_1()
                .font_family(lh.prose_font.clone())
                .text_size(px(lh.prose_size))
                .line_height(relative(1.5))
                .text_color(lh.text)
                .child(format!("“{text}”")),
        );
    }

    // Static confidence rail (quiz with recorded confidence)
    if is_quiz {
        if let Some(conf) = ans.confidence {
            card = card.child(
                h_flex()
                    .mt_3()
                    .w_full()
                    .items_center()
                    .gap_3()
                    .child(render_static_confidence_rail(conf, &lh))
                    .child(
                        div()
                            .w(px(36.0))
                            .flex_shrink_0()
                            .text_center()
                            .font_family(lh.mono_font.clone())
                            .text_size(px(TEXT_SM))
                            .text_color(lh.text_muted)
                            .child(format!("{conf}%")),
                    ),
            );
        }
        if ans.dont_know {
            card = card.child(
                div()
                    .mt_2()
                    .font_family(lh.prose_font.clone())
                    .text_size(px(TEXT_BASE))
                    .text_color(lh.text_muted)
                    .child("Answered “I don't know”."),
            );
        }
    }

    // In-card learner thinking disclosure
    if let Some(thinking) = ans.thinking.as_deref().filter(|s| !s.is_empty()) {
        card = card.child(render_thinking_block(
            format!("ans-think-{chat_id}-{}", q.tool_call_id),
            thinking,
            true,
            app,
            cx,
        ));
    }

    // Quiz tucked "Why" explanation disclosure
    if is_quiz {
        if let Some(explanation) = ans.explanation.as_ref().filter(|e| !e.trim().is_empty()) {
            let fg = lh.text;
            let muted = lh.text_muted;
            card = card.child(
                v_flex()
                    .mt_2()
                    .child(
                        div()
                            .id(ElementId::Name(format!("why-btn-{why_key}").into()))
                            .cursor_pointer()
                            .font_family(lh.mono_font.clone())
                            .text_size(px(TEXT_XS))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted)
                            .hover(move |s| s.text_color(fg))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.open_why.remove(&why_toggle_key) {
                                    this.open_why.insert(why_toggle_key.clone());
                                }
                                cx.notify();
                            }))
                            .child(if why_open { "Hide why" } else { "Why" }),
                    )
                    .when(why_open, |el| {
                        el.child(
                            v_flex()
                                .mt_1p5()
                                .py_1p5()
                                .gap_1()
                                .font_family(lh.prose_font.clone())
                                .text_size(px(TEXT_BASE))
                                .text_color(fg.opacity(0.60))
                                .child(
                                    TextView::markdown(
                                        exp_md_id,
                                        format!("**Why:** {explanation}"),
                                    )
                                    .selectable(true)
                                    .w_full()
                                    .plugin(math_inline.clone())
                                    .plugin(math_block.clone())
                                    .plugin(mermaid.clone()),
                                ),
                        )
                    }),
            );
        }
    }

    // Explain / Recall committed answer reveal
    if is_explain {
        if let Some(committed) = ans.committed.as_ref().filter(|c| !c.trim().is_empty()) {
            card = card.child(
                div()
                    .mt_3()
                    .pt_2()
                    .font_family(lh.prose_font.clone())
                    .text_size(px(15.0))
                    .line_height(relative(1.5))
                    .text_color(lh.text_muted)
                    .child(
                        TextView::markdown(comm_md_id, format!("**The answer:** {committed}"))
                            .selectable(true)
                            .w_full()
                            .plugin(math_inline.clone())
                            .plugin(math_block.clone())
                            .plugin(mermaid.clone()),
                    ),
            );
        }
    }

    outer.child(card).into_any_element()
}

/// Render the active pending question INSIDE the dock's `rounded-2xl border bg-card` shell.
/// Mirrors `learnharness/components/question-dock.tsx` and `.scratch/ts-screens/pending-*.png`.
pub fn render_active_question_dock(
    chat_id: &str,
    q: &QuestionView,
    draft: &QuestionDraft,
    phase: &str,
    cx: &Context<LearnHarnessApp>,
) -> impl IntoElement {
    let lh = LhTheme::global(cx).clone();
    let is_quiz = q.graded && !q.free_text && !q.options.is_empty();
    let is_ask = !q.graded && !q.free_text && !q.options.is_empty();
    let can_submit = draft.can_submit(q, cx);

    let mut kind_label = question_card_label(&q.tool, q.question_type.as_deref()).to_string();
    if q.multi_select && !q.free_text {
        kind_label.push_str(" · SELECT ALL THAT APPLY");
    }

    let q_md_id = ElementId::Name(format!("active-q-{chat_id}-{}", q.tool_call_id).into());
    let det_md_id = ElementId::Name(format!("active-q-det-{chat_id}-{}", q.tool_call_id).into());
    let (math_inline, math_block) = math_plugins_for_theme(&lh);
    let mermaid = mermaid_plugin_for_theme(&lh);

    let hover_bg = lh.hover_surface;
    let fg = lh.text;
    let muted = lh.text_muted;

    let mut options_col = v_flex().w_full().gap_2().pb_2();
    for (pos, opt) in q.options.iter().enumerate() {
        let opt_index = opt.index;
        let is_sel = !draft.dont_know && draft.selected.contains(&opt_index);
        let multi = q.multi_select;
        let letter = option_letter(pos);

        options_col = options_col.child(
            h_flex()
                .id(ElementId::Name(
                    format!("q-opt-{}-{opt_index}", q.tool_call_id).into(),
                ))
                .w_full()
                .items_center()
                .gap_3()
                .rounded(px(RADIUS_MD))
                .border_1()
                .border_color(if is_sel { lh.text } else { lh.border })
                .bg(if is_sel {
                    lh.hover_surface
                } else {
                    gpui_kit::transparent_black()
                })
                .px_3()
                .py_2()
                .cursor_pointer()
                .when(!is_sel, |el| el.hover(move |s| s.bg(hover_bg.opacity(0.5))))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_question_option(opt_index, multi, cx);
                }))
                // 16px letter circle / square mark
                .child(
                    div()
                        .flex()
                        .size(px(16.0))
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .border_1()
                        .when(multi, |el| el.rounded(px(RADIUS_SM)))
                        .when(!multi, |el| el.rounded_full())
                        .border_color(if is_sel { lh.text } else { muted.opacity(0.4) })
                        .when(is_sel, |el| el.bg(lh.text).text_color(lh.background))
                        .when(!is_sel, |el| el.text_color(muted.opacity(0.7)))
                        .font_family(lh.mono_font.clone())
                        .text_size(px(10.0))
                        .font_weight(FontWeight::MEDIUM)
                        .child(letter),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .font_family(lh.prose_font.clone())
                                .text_size(px(15.0))
                                .line_height(relative(1.4))
                                .text_color(fg)
                                // Math plugins registered; oracle label cap
                                // interim is atomic wrap (see math_plugin).
                                .child(
                                    TextView::markdown(
                                        ElementId::Name(
                                            format!("active-opt-{}-{opt_index}", q.tool_call_id)
                                                .into(),
                                        ),
                                        opt.label.clone(),
                                    )
                                    .selectable(false)
                                    .w_full()
                                    .plugin(math_inline.clone())
                                    .plugin(math_block.clone())
                                    .plugin(mermaid.clone()),
                                ),
                        )
                        .when_some(
                            is_ask.then_some(opt.description.as_ref()).flatten(),
                            |el, desc| {
                                el.child(
                                    div()
                                        .font_family(lh.prose_font.clone())
                                        .text_size(px(TEXT_SM))
                                        .text_color(muted)
                                        .child(desc.clone()),
                                )
                            },
                        ),
                ),
        );
    }

    // Quiz: dashed "I don't know" row
    if is_quiz {
        let idk = draft.dont_know;
        options_col = options_col.child(
            h_flex()
                .id(ElementId::Name(format!("q-idk-{}", q.tool_call_id).into()))
                .w_full()
                .items_center()
                .gap_3()
                .rounded(px(RADIUS_MD))
                .border_1()
                .border_dashed()
                .border_color(if idk { lh.text } else { lh.border })
                .px_3()
                .py_2()
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg.opacity(0.4)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle_question_dont_know(cx);
                }))
                .child(
                    div()
                        .flex()
                        .size(px(16.0))
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .border_1()
                        .border_color(if idk { lh.text } else { muted.opacity(0.4) })
                        .when(idk, |el| el.bg(lh.text))
                        .when(idk, |el| {
                            el.child(div().size(px(6.0)).rounded_full().bg(lh.background))
                        }),
                )
                .child(
                    div()
                        .font_family(lh.mono_font.clone())
                        .text_size(px(TEXT_SM))
                        .text_color(if idk { fg } else { muted })
                        .child("I don't know"),
                ),
        );
    }

    // Ask: dashed "Type your own answer…" row
    if is_ask {
        let other_sel = draft.other_selected;
        let multi = q.multi_select;
        options_col = options_col.child(
            h_flex()
                .id(ElementId::Name(
                    format!("q-other-{}", q.tool_call_id).into(),
                ))
                .w_full()
                .items_center()
                .gap_3()
                .rounded(px(RADIUS_MD))
                .border_1()
                .when(!other_sel, |el| el.border_dashed())
                .border_color(if other_sel { lh.text } else { lh.border })
                .when(other_sel, |el| el.bg(lh.hover_surface))
                .px_3()
                .py_2()
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(d) = this.question_draft.as_mut() {
                        d.other_selected = true;
                        d.dont_know = false;
                        if !multi {
                            d.selected.clear();
                        }
                        d.other_input.focus_handle(cx).focus(window, cx);
                        cx.notify();
                    }
                }))
                .child(
                    div()
                        .flex()
                        .size(px(16.0))
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .border_1()
                        .when(multi, |el| el.rounded(px(RADIUS_SM)))
                        .when(!multi, |el| el.rounded_full())
                        .border_color(if other_sel {
                            lh.text
                        } else {
                            muted.opacity(0.4)
                        })
                        .when(other_sel, |el| el.bg(lh.text))
                        .when(other_sel && !multi, |el| {
                            el.child(div().size(px(6.0)).rounded_full().bg(lh.background))
                        }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h(px(22.0))
                        .flex()
                        .items_center()
                        .font_family(lh.prose_font.clone())
                        .text_size(px(15.0))
                        .child(Input::new(&draft.other_input).appearance(false)),
                ),
        );
    }

    let conf_text = if draft.dont_know {
        "—".to_string()
    } else {
        format!("{}%", draft.confidence_value())
    };
    let thinking_min_h = if phase == "teach" && !q.free_text {
        72.0
    } else {
        44.0
    };

    v_flex()
        .w_full()
        // Scrollable top question + options + confidence body
        .child(
            v_flex()
                .w_full()
                .max_h(px(460.0))
                .overflow_y_scrollbar()
                .px_4()
                .pt_3()
                .pb_2()
                // Kind label
                .child(
                    div()
                        .mb_1()
                        .font_family(lh.mono_font.clone())
                        .text_size(px(TEXT_XS))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(muted)
                        .child(kind_label),
                )
                // Question prompt
                .child(
                    div()
                        .mb_2p5()
                        .font_family(lh.prose_font.clone())
                        .text_size(px(lh.prose_size))
                        .font_weight(FontWeight::MEDIUM)
                        .line_height(relative(1.45))
                        .text_color(fg)
                        .child(
                            TextView::markdown(q_md_id, q.question.clone())
                                .selectable(true)
                                .w_full()
                                .plugin(math_inline.clone())
                                .plugin(math_block.clone())
                                .plugin(mermaid.clone()),
                        ),
                )
                // Details / instructions line
                .when_some(
                    q.details.as_ref().filter(|d| !d.trim().is_empty()),
                    |el, details| {
                        el.child(
                            div()
                                .mb_3()
                                .font_family(lh.prose_font.clone())
                                .text_size(px(TEXT_BASE))
                                .line_height(relative(1.45))
                                .text_color(muted)
                                .child(
                                    TextView::markdown(det_md_id, details.clone())
                                        .selectable(true)
                                        .w_full()
                                        .plugin(math_inline.clone())
                                        .plugin(math_block.clone())
                                        .plugin(mermaid.clone()),
                                ),
                        )
                    },
                )
                // Options + trailing row
                .when(!q.free_text && !q.options.is_empty(), |el| {
                    el.child(options_col)
                })
                // Confidence slider row (quiz only)
                .when(is_quiz, |el| {
                    el.child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap_3()
                            .pt_1p5()
                            .pb_2()
                            .when(draft.dont_know, |el| el.opacity(0.40))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(lh.mono_font.clone())
                                    .text_size(px(TEXT_XS))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(muted)
                                    .child("CONFIDENCE"),
                            )
                            .child(render_interactive_confidence_slider(draft, &lh, cx))
                            .child(
                                div()
                                    .w(px(36.0))
                                    .flex_shrink_0()
                                    .text_center()
                                    .font_family(lh.mono_font.clone())
                                    .text_size(px(TEXT_SM))
                                    .text_color(if draft.dont_know {
                                        muted.opacity(0.5)
                                    } else {
                                        fg
                                    })
                                    .child(conf_text),
                            ),
                    )
                }),
        )
        // Bottom composer-twin field ("YOUR THINKING" or "YOUR ANSWER") + Submit answer
        .child(
            div()
                .w_full()
                .border_t_1()
                .border_color(lh.border.opacity(0.6))
                .p_1p5()
                .child(
                    v_flex()
                        .w_full()
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(lh.border.opacity(0.7))
                        .bg(lh.background.opacity(0.6))
                        .child(
                            div()
                                .px_2p5()
                                .pt_2()
                                .font_family(lh.mono_font.clone())
                                .text_size(px(TEXT_XS))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(muted)
                                .child(if q.free_text {
                                    "YOUR ANSWER"
                                } else {
                                    "YOUR THINKING"
                                }),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_h(px(thinking_min_h))
                                .px_1p5()
                                .py_1()
                                .font_family(lh.prose_font.clone())
                                .text_size(px(lh.prose_size))
                                .child(if q.free_text {
                                    Textarea::new(&draft.free_text_input)
                                        .appearance(false)
                                        .h(px(64.0))
                                        .into_any_element()
                                } else {
                                    Textarea::new(&draft.thinking_input)
                                        .appearance(false)
                                        .h(px(thinking_min_h))
                                        .into_any_element()
                                }),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .p_1()
                                .child(
                                    div()
                                        .pl_1p5()
                                        .font_family(lh.mono_font.clone())
                                        .text_size(px(TEXT_XS))
                                        .text_color(muted)
                                        .child("↵ submits · ⇧↵ newline"),
                                )
                                .child(
                                    div()
                                        .id("q-submit-btn")
                                        .flex()
                                        .h(px(36.0))
                                        .items_center()
                                        .justify_center()
                                        .px_3p5()
                                        .rounded(px(6.0))
                                        .bg(lh.text)
                                        .text_color(lh.background)
                                        .font_family(lh.mono_font.clone())
                                        .text_size(px(TEXT_SM))
                                        .font_weight(FontWeight::MEDIUM)
                                        .when(!can_submit, |el| el.opacity(0.45))
                                        .when(can_submit, |el| {
                                            el.cursor_pointer().hover(|s| s.opacity(0.9))
                                        })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            if can_submit {
                                                this.submit_active_question(window, cx);
                                            }
                                        }))
                                        .child(if draft.submitting {
                                            "Submitting…"
                                        } else {
                                            "Submit answer"
                                        }),
                                ),
                        ),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::non_empty_trimmed;

    #[test]
    fn non_empty_trimmed_strips_whitespace() {
        assert_eq!(non_empty_trimmed("   \n\t "), None);
        assert_eq!(non_empty_trimmed("  hello  "), Some("hello".to_string()));
    }
}
