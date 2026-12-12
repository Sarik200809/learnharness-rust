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
use lh_core::dock_state::{question_needs_reveal, reveal_arrival, reveal_pending};
use lh_core::question::QuestionAnswer;
use lh_core::question_layout::QuestionLayout;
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
    /// ─── DICTDOCK ─── the oracle dock's dictation target mode
    /// (`qd.mode`, question-dock.tsx:420-429): `"text"` questions
    /// (explain/recall, and ask with no options) dictate into the
    /// ANSWER field; select modes (quiz/probe, ask with options)
    /// dictate into THINKING — never focus, never the Other row
    /// (question-dock.tsx:487-513). Captured at draft birth from the
    /// view (`dictation_text_mode_for`); the destination is then
    /// fixed at dictation start (dictation.tsx:249-250).
    pub text_mode: bool,
    /// ─── C5 reveal (C5R) ─── teach-phase check law
    /// (`questionNeedsReveal`, `src/core/question-core.ts:233-236`):
    /// while true the dock starts collapsed behind the reveal invitation
    /// and the reading-thinking field mounts above it.
    pub requires_reveal: bool,
    /// False until the learner opens the check (chat.tsx:2538
    /// `revealed`); arrival-after-question starts revealed
    /// (`revealArrival`, chat.tsx:2367-2369 via lh-core `dock_state`).
    pub revealed: bool,
    /// The "Thinking while reading" field (`reading-thinking.tsx`):
    /// thinking while reading the teaching prose, a SEPARATE channel
    /// from `thinking_input`, riding the check answer as
    /// `readingThinking` (see `reading_thinking_for`).
    pub reading_input: Entity<TextareaState>,
    pub submitting: bool,
    pub _subscriptions: Vec<Subscription>,
}

impl QuestionDraft {
    /// Create fresh interactive input state for a question tool call.
    ///
    /// ─── C5 reveal (C5R) ─── `phase` is the session's current phase
    /// (the pending question's phase — chat.tsx:647-650) and
    /// `was_question` whether a previous question draft existed when
    /// this one replaced it (the arrival law, chat.tsx:2564-2570):
    /// a teach check following another question arrives open+revealed,
    /// a fresh-mount teach check arrives collapsed behind the reveal.
    pub fn new(
        tool_call_id: String,
        question: &QuestionView,
        phase: &str,
        was_question: bool,
        window: &mut Window,
        cx: &mut Context<LearnHarnessApp>,
    ) -> Self {
        let requires_reveal = requires_reveal_for(question, phase);
        let revealed = initial_revealed(requires_reveal, was_question);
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

        // C5R: reading-thinking field. Placeholder from
        // `reading-thinking.tsx:115`. While the check waits unrevealed,
        // plain Enter OPENS it with no newline (chat.tsx:2958-2966
        // `onOpen`), so `submit_on_enter` starts on exactly then; the
        // reveal paths flip it off (plain Enter = newline afterwards,
        // the dock dumping convention, reading-thinking.tsx:107-113).
        let reading_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Whatever comes to mind as you read.")
                .auto_grow(1, 8)
                .submit_on_enter(requires_reveal && !revealed)
        });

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
        // C5R/DICTREAD: Enter in the reading field opens the waiting check
        // (`onOpen`, chat.tsx:2958-2966). The oracle finishes live
        // dictation FIRST (the flush lands in this field, its live
        // claim); `request_reveal_after_dictation` gates on a
        // reading-targeted run and reveals immediately when idle.
        subscriptions.push(cx.subscribe_in(
            &reading_input,
            window,
            |this, _, event: &InputEvent, _window, cx| match event {
                InputEvent::PressEnter { shift: false, .. } => {
                    this.request_reveal_after_dictation(cx);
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
            text_mode: dictation_text_mode_for(question),
            requires_reveal,
            revealed,
            reading_input,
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

    /// ─── C5 reveal (C5R) ─── whether the check still waits behind
    /// its invitation. TS: `requiresReveal && !revealed`
    /// (chat.tsx:2539), via lh-core `dock_state::reveal_pending`.
    pub fn reveal_pending(&self) -> bool {
        reveal_pending(self.requires_reveal, self.revealed)
    }

    /// ─── C5R ─── open the waiting check (`expandAndReveal`,
    /// chat.tsx:2961-2963): mark revealed and hand the reading field
    /// its dumping convention (Enter = newline from now on).
    pub fn reveal(&mut self, cx: &mut Context<LearnHarnessApp>) {
        if self.reveal_pending() {
            self.revealed = true;
            self.reading_input
                .update(cx, |state, cx| state.set_submit_on_enter(false, cx));
        }
    }

    /// ─── C5R ─── the reading-thinking value that rides the check
    /// answer: present only while `requires_reveal`, trimmed, absent
    /// when empty (chat.tsx:759,2180-2183; `buildAnswer`
    /// question-core.ts:757). Carried end-to-end on
    /// `lh_core::QuestionAnswer::reading_thinking` by `build_answer`.
    pub fn reading_thinking(&self, cx: &App) -> Option<String> {
        reading_thinking_for(
            self.requires_reveal,
            &self.reading_input.read(cx).value().to_string(),
        )
    }

    /// Build the [`QuestionAnswer`] payload from current draft inputs.
    ///
    /// C5R: the reading channel (`self.reading_thinking(cx)`, gated
    /// on `requires_reveal` exactly as chat.tsx:752/759) rides as
    /// `reading_thinking` — the carrier TS added to `buildAnswer`
    /// (question-core.ts:757) and `AnswerRequest` (:496); the field
    /// value itself is preserved in the draft across the reveal toggle.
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
            reading_thinking: self.reading_thinking(cx),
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

/// ─── C5 reveal (C5R) ─── the reveal law for a native pending
/// question, over the view's already-extracted fields: tool name and
/// the raw quiz `type` (`QuestionView::question_type`, lh-server
/// view.rs:75-81 — TS reads `(rawInput)?.type`,
/// question-core.ts:235). parity: learnharness/components/chat.tsx:650
/// — spec 06 §2.10.
pub fn requires_reveal_for(q: &QuestionView, phase: &str) -> bool {
    question_needs_reveal(&q.tool, q.question_type.as_deref(), phase)
}

/// ─── C5R ─── mount/arrival `revealed` for a fresh draft: unrevealed
/// for a teach check arriving after the composer, revealed when it
/// queues behind another question (`revealArrival(wasQuestion)`,
/// chat.tsx:2367-2369,2564-2570); non-reveal questions are never
/// reveal-pending, so `revealed` is inert-true there
/// (chat.tsx:2538-2539). parity: learnharness/components/chat.tsx:2533
/// — spec 06 §2.10.
pub fn initial_revealed(requires_reveal: bool, was_question: bool) -> bool {
    !requires_reveal || reveal_arrival(was_question).revealed
}

/// ─── DICTDOCK ─── whether the oracle dock is in `"text"` mode for
/// this question (`question-dock.tsx:420-429`): quiz (probe folded
/// onto it, `pending.ts:64-66`) is always select; explain (recall
/// folded, same) is always text; ask is select WITH options and
/// text without (`askInputSchema` options optional,
/// question-core.ts:366-383). The dictation append target follows
/// the mode, not focus: text → the answer field, select → the
/// thinking field (question-dock.tsx:498-506) — the Other row never
/// receives dictation. Over Rust view fields: `free_text` is true
/// exactly for explain/recall (lh-server project.rs:748), and ask
/// is the ungraded tool (`graded == false`).
/// parity: learnharness/components/question-dock.tsx:420-429 — spec 06 §2.10
pub fn dictation_text_mode_for(q: &QuestionView) -> bool {
    q.free_text || (!q.graded && q.options.is_empty())
}

/// ─── C5R ─── the pure reading-thinking gate: the value rides ONLY
/// a teach-check answer, trimmed, absent when empty
/// (chat.tsx:2180 `trim() || undefined`, :759 `requiresReveal &&
/// prepared.readingThinking.text`, question-core.ts:757).
/// parity: learnharness/components/chat.tsx:759 — spec 06 §2.10.
#[allow(dead_code)] // only caller is `reading_thinking` above
pub fn reading_thinking_for(requires_reveal: bool, raw: &str) -> Option<String> {
    if requires_reveal {
        non_empty_trimmed(raw)
    } else {
        None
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

/// ─── C5 reveal (C5R) ─── the reading-thinking field
/// (`learnharness/components/reading-thinking.tsx:63-118`): quiet card,
/// "Thinking while reading" label, placeholder "Whatever comes to mind
/// as you read." Mounted above the dock shell while `requiresReveal`
/// (chat.tsx:2951) — here at the top of the shell interior, since the
/// composer owns the shell (composer.rs, another wave's file); the
/// above-shell mount is a recorded deviation candidate. Its value
/// lives in the draft, so it survives the reveal toggle untouched.
/// Dictation claim while reveal-pending (`claim={revealPending}`,
/// chat.tsx:2967) is wired DICTREAD-side: the executor captures the
/// reading destination at toggle time (`destination_for_reveal_pending`)
/// and settles join-appends into this field (dictation.rs).
fn render_reading_thinking_field(draft: &QuestionDraft, lh: &LhTheme) -> impl IntoElement {
    v_flex()
        .mx_2()
        .mt_2()
        .mb_2()
        .rounded(px(RADIUS_LG))
        .border_1()
        .border_color(lh.border)
        .bg(lh.surface.opacity(0.6))
        .px_3()
        .py_2()
        .child(
            div()
                .pb_1()
                .font_family(lh.mono_font.clone())
                .text_size(px(TEXT_XS))
                .font_weight(FontWeight::MEDIUM)
                .text_color(lh.text_muted)
                .child("THINKING WHILE READING"),
        )
        .child(
            div()
                .w_full()
                .py_0p5()
                .font_family(lh.prose_font.clone())
                .text_size(px(lh.prose_size))
                .child(
                    Textarea::new(&draft.reading_input)
                        .appearance(false)
                        .h(px(56.0))
                        .into_any_element(),
                ),
        )
}

/// parity: learnharness/components/question-preview.tsx:25-86
/// (`remarkQuestionPreviewPrefix`) — the invitation preview's text law,
/// ported at source level (no AST here): text whitespace collapses
/// (:39), inline code keeps its content verbatim (:41-42), emphasis /
/// strong / delete markers drop (:48-51), links keep only the label
/// (:53-60), images keep alt text (:61-64), breaks become a space
/// (:65-66), HTML is dropped (:68-70), and a fenced code block or block
/// math stops the prefix (:34-37) — the oracle then marks the line cut
/// (:83) and appends "..." even when the prefix fits (:136-138,184),
/// reproduced here by appending "..." whenever the scan stopped early.
/// Inline math spans stay as source text (the oracle renders KaTeX
/// glyphs instead, question-preview.tsx:180-182; glyph preview pending).
fn question_preview_text(source: &str) -> String {
    let chars: Vec<char> = source.chars().collect();
    let (text, cut) = preview_prefix_scan(&chars);
    let mut text = text.trim().to_string();
    if cut {
        text.push_str("...");
    }
    text
}

/// Source-level scan behind [`question_preview_text`]; returns the
/// prefix text and whether it stopped at a code block / block math.
/// Approximations vs the oracle AST walk: the first closing marker run
/// wins (no flanking/nesting rules beyond the `_` word-boundary check),
/// and a stop inside emphasis/link content does not halt the outer scan.
fn preview_prefix_scan(chars: &[char]) -> (String, bool) {
    fn run_len(chars: &[char], mut i: usize, ch: char) -> usize {
        let mut n = 0;
        while i < chars.len() && chars[i] == ch {
            n += 1;
            i += 1;
        }
        n
    }
    fn find_closing_run(
        chars: &[char],
        from: usize,
        ch: char,
        min_len: usize,
    ) -> Option<(usize, usize)> {
        let mut i = from;
        while i < chars.len() {
            if chars[i] == ch {
                let n = run_len(chars, i, ch);
                if n >= min_len {
                    return Some((i, n));
                }
                i += n;
            } else {
                i += 1;
            }
        }
        None
    }
    fn find_seq(chars: &[char], from: usize, seq: &[char]) -> Option<usize> {
        if seq.is_empty() || chars.len() < seq.len() {
            return None;
        }
        (from..=chars.len() - seq.len()).find(|&s| &chars[s..s + seq.len()] == seq)
    }
    fn push_space(out: &mut String) {
        if !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
        }
    }

    let mut out = String::new();
    let mut cut = false;
    let mut i = 0usize;
    let mut bol = true; // only whitespace so far on this line
    while i < chars.len() {
        let c = chars[i];
        if bol {
            // Fenced code block / block math stop the prefix
            // (question-preview.tsx:34-37 `code`/`math` nodes).
            if (c == '`' || c == '~') && run_len(chars, i, c) >= 3 {
                cut = true;
                break;
            }
            if c == '$'
                && chars.get(i + 1) == Some(&'$')
                && find_seq(chars, i + 2, &['$', '$']).is_some()
            {
                cut = true;
                break;
            }
            if c == '\\'
                && chars.get(i + 1) == Some(&'[')
                && find_seq(chars, i + 2, &['\\', ']']).is_some()
            {
                cut = true;
                break;
            }
            // Heading / blockquote / list markers: the oracle recurses
            // into the container's children (:71-75); dropping the marker
            // leaves the container's text, and newline collapsing below
            // supplies the separating space.
            if c == '#' {
                let n = run_len(chars, i, '#');
                if (1..=6).contains(&n) && chars.get(i + n) == Some(&' ') {
                    i += n;
                    bol = false;
                    continue;
                }
            }
            if c == '>' {
                i += 1;
                continue;
            }
            if (c == '-' || c == '+' || c == '*') && chars.get(i + 1) == Some(&' ') {
                i += 1;
                bol = false;
                continue;
            }
            if c.is_ascii_digit() {
                let mut j = i;
                while j < chars.len() && chars[j].is_ascii_digit() {
                    j += 1;
                }
                if matches!(chars.get(j), Some('.') | Some(')')) && chars.get(j + 1) == Some(&' ') {
                    i = j + 1;
                    bol = false;
                    continue;
                }
            }
            if c == '|' {
                // GFM table separator row: no text nodes, skip the line.
                let mut j = i;
                let mut sep = true;
                while j < chars.len() && chars[j] != '\n' {
                    if !matches!(chars[j], '|' | '-' | ':' | ' ' | '\t') {
                        sep = false;
                        break;
                    }
                    j += 1;
                }
                if sep {
                    i = j;
                    continue;
                }
            }
        }
        match c {
            '\\' => match chars.get(i + 1) {
                Some('(') => match find_seq(chars, i + 2, &['\\', ')']) {
                    Some(end) => {
                        out.extend(&chars[i..end + 2]);
                        i = end + 2;
                    }
                    None => {
                        out.push('\\');
                        i += 1;
                    }
                },
                // Mid-line `\[` is literal text here (the block case was
                // handled at bol); emit both chars so `[` cannot open a link.
                Some('[') => {
                    out.extend(['\\', '[']);
                    i += 2;
                }
                Some('\n') => {
                    push_space(&mut out);
                    i += 2;
                    bol = true;
                    continue;
                }
                Some(&n) if n.is_ascii_punctuation() => {
                    out.push(n);
                    i += 2;
                }
                _ => {
                    out.push('\\');
                    i += 1;
                }
            },
            '`' => {
                let n = run_len(chars, i, '`');
                let mut j = i + n;
                let mut closed = None;
                while j < chars.len() {
                    if chars[j] == '`' {
                        let m = run_len(chars, j, '`');
                        if m == n {
                            closed = Some(j);
                            break;
                        }
                        j += m;
                    } else {
                        j += 1;
                    }
                }
                match closed {
                    Some(s) => {
                        out.extend(&chars[i + n..s]);
                        i = s + n;
                    }
                    None => {
                        for _ in 0..n {
                            out.push('`');
                        }
                        i += n;
                    }
                }
            }
            '$' => {
                if chars.get(i + 1) == Some(&'$') {
                    match find_seq(chars, i + 2, &['$', '$']) {
                        Some(end) => {
                            out.extend(&chars[i..end + 2]);
                            i = end + 2;
                        }
                        None => {
                            out.push_str("$$");
                            i += 2;
                        }
                    }
                } else {
                    let mut j = i + 1;
                    let mut closed = None;
                    while j < chars.len() {
                        if chars[j] == '\\' {
                            j += 2;
                            continue;
                        }
                        if chars[j] == '$' {
                            closed = Some(j);
                            break;
                        }
                        j += 1;
                    }
                    let opener_ok = matches!(chars.get(i + 1), Some(n) if !n.is_whitespace());
                    let closer_ok =
                        matches!(closed, Some(e) if !chars[e - 1].is_whitespace() && e > i + 1);
                    match (closed, opener_ok, closer_ok) {
                        (Some(end), true, true) => {
                            out.extend(&chars[i..=end]);
                            i = end + 1;
                        }
                        _ => {
                            out.push('$');
                            i += 1;
                        }
                    }
                }
            }
            '!' | '[' => {
                let is_img = c == '!' && chars.get(i + 1) == Some(&'[');
                let parsed = if c == '[' || is_img {
                    let lb = if is_img { i + 1 } else { i };
                    let mut j = lb + 1;
                    let mut rb = None;
                    while j < chars.len() {
                        if chars[j] == '\\' {
                            j += 2;
                            continue;
                        }
                        if chars[j] == ']' {
                            rb = Some(j);
                            break;
                        }
                        if chars[j] == '[' {
                            break;
                        }
                        j += 1;
                    }
                    rb.and_then(|e| match chars.get(e + 1) {
                        Some('(') => {
                            let mut k = e + 2;
                            while k < chars.len() && chars[k] != ')' {
                                k += 1;
                            }
                            if k < chars.len() {
                                Some((lb + 1, e, k + 1))
                            } else {
                                None
                            }
                        }
                        Some('[') => {
                            let mut k = e + 2;
                            while k < chars.len() && chars[k] != ']' {
                                k += 1;
                            }
                            if k < chars.len() {
                                Some((lb + 1, e, k + 1))
                            } else {
                                None
                            }
                        }
                        _ => None,
                    })
                } else {
                    None
                };
                match parsed {
                    Some((s, e, next)) => {
                        let (inner, _) = preview_prefix_scan(&chars[s..e]);
                        out.push_str(inner.trim_end());
                        i = next;
                    }
                    None => {
                        out.push(c);
                        i += 1;
                    }
                }
            }
            '<' => {
                if chars[i..].starts_with(&['<', '!', '-', '-']) {
                    match find_seq(chars, i + 4, &['-', '-', '>']) {
                        Some(e) => {
                            i = e + 3;
                        }
                        None => {
                            i = chars.len();
                        }
                    }
                } else {
                    let mut j = i + 1;
                    while j < chars.len() && chars[j] != '>' && !chars[j].is_whitespace() {
                        j += 1;
                    }
                    let inner: String = chars[i + 1..j].iter().collect();
                    if j < chars.len()
                        && chars[j] == '>'
                        && j > i + 1
                        && (inner.contains(':') || inner.contains('@'))
                    {
                        // Autolink: the oracle keeps the link label (:53-60).
                        out.push_str(&inner);
                        i = j + 1;
                    } else if j < chars.len()
                        && chars[j] == '>'
                        && chars.get(i + 1).is_some_and(|n| {
                            n.is_alphabetic() || *n == '/' || *n == '!' || *n == '?'
                        })
                    {
                        i = j + 1;
                    } else if chars
                        .get(i + 1)
                        .is_some_and(|n| n.is_alphabetic() || *n == '/' || *n == '!' || *n == '?')
                    {
                        // Tag with attributes: drop through '>' (:68-70).
                        let mut k = i + 1;
                        while k < chars.len() && chars[k] != '>' {
                            k += 1;
                        }
                        i = if k < chars.len() { k + 1 } else { chars.len() };
                    } else {
                        out.push('<');
                        i += 1;
                    }
                }
            }
            '*' | '_' | '~' => {
                let n = run_len(chars, i, c);
                let min_len = if c == '~' { 2 } else { 1 };
                // `_` intraword is literal in markdown (snake_case).
                let boundary_ok = c != '_' || i == 0 || !chars[i - 1].is_alphanumeric();
                let mut handled = false;
                if n >= min_len && boundary_ok {
                    let need = if c == '*' { n.min(2) } else { min_len };
                    if let Some((cs, cn)) = find_closing_run(chars, i + n, c, need) {
                        let after_ok =
                            c != '_' || chars.get(cs + cn).is_none_or(|nc| !nc.is_alphanumeric());
                        if after_ok {
                            let (inner, _) = preview_prefix_scan(&chars[i + n..cs]);
                            out.push_str(inner.trim_end());
                            i = cs + cn;
                            handled = true;
                        }
                    }
                }
                if !handled {
                    for _ in 0..n {
                        out.push(c);
                    }
                    i += n;
                }
            }
            _ if c.is_whitespace() => {
                if c == '\n' {
                    bol = true;
                }
                push_space(&mut out);
                i += 1;
                continue;
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
        bol = false;
    }
    (out, cut)
}

/// ─── C5R ─── the collapsed teach-check invitation
/// (`QuestionDockBar` reveal variant, question-dock.tsx:338-359):
/// play disc, "Check your understanding", one-line question preview,
/// "Open" + chevron. Click expands+reveals (oracle finishes dictation
/// first, DICTREAD gate — question-dock.tsx:274-276). The preview text
/// follows `question-preview.tsx`'s prefix law ([`question_preview_text`]);
/// its one-line fit is measured at render by gpui-pre's native text
/// truncation (`TextOverflow::Truncate`, priced with real font advances
/// at the definite available width and re-measured on resize -
/// gpui-pre-0.3.15 `elements/text.rs` measure + `text_system/
/// line_wrapper.rs::truncate_line`), with the oracle's "..." affix
/// (question-preview.tsx:184) instead of gpui's default "…".
fn render_reveal_invitation(
    q: &QuestionView,
    lh: &LhTheme,
    cx: &Context<LearnHarnessApp>,
) -> impl IntoElement {
    let preview = question_preview_text(&q.question);
    let hover_bg = lh.hover_surface;
    h_flex()
        .id(ElementId::Name(
            format!("q-reveal-{}", q.tool_call_id).into(),
        ))
        .w_full()
        .items_center()
        .gap_3()
        .px_4()
        .py_3()
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg.opacity(0.4)))
        .on_click(cx.listener(|this, _, _, cx| {
            // DICTREAD: finish a reading-targeted dictation run first,
            // then reveal (question-dock.tsx:274-276); idle reveals now.
            this.request_reveal_after_dictation(cx);
        }))
        .child(
            div()
                .flex()
                .size(px(28.0))
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(lh.text.opacity(0.15))
                .text_color(lh.text)
                .child(Icon::new(LucideIcon::Play).size(px(14.0))),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .font_family(lh.prose_font.clone())
                        .text_size(px(TEXT_SM))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(lh.text)
                        .child("Check your understanding"),
                )
                .child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_overflow(TextOverflow::Truncate("...".into()))
                        .font_family(lh.prose_font.clone())
                        .text_size(px(TEXT_XS))
                        .text_color(lh.text_muted)
                        .child(preview),
                ),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_1()
                .text_size(px(TEXT_XS))
                .font_weight(FontWeight::MEDIUM)
                .text_color(lh.text)
                .child("Open")
                .child(Icon::new(LucideIcon::ChevronRight).size(px(14.0))),
        )
}

/// Render the active pending question INSIDE the dock's `rounded-2xl border bg-card` shell.
/// Mirrors `learnharness/components/question-dock.tsx` and `.scratch/ts-screens/pending-*.png`.
pub fn render_active_question_dock(
    chat_id: &str,
    q: &QuestionView,
    draft: &QuestionDraft,
    phase: &str,
    // ─── QGW ─── the composer's solved layout for this question
    // (`None` = adaptation gated off → stacked). `Columns` renders the
    // oracle two-column arrangement; `Stacked`/`None` render the stacked
    // form byte-identically to before.
    // parity: learnharness/components/question-dock.tsx:777,1095-1112 — spec 06 §adaptive layout
    layout: Option<&QuestionLayout>,
    cx: &Context<LearnHarnessApp>,
) -> impl IntoElement {
    let lh = LhTheme::global(cx).clone();
    let is_quiz = q.graded && !q.free_text && !q.options.is_empty();
    let is_ask = !q.graded && !q.free_text && !q.options.is_empty();
    let can_submit = draft.can_submit(q, cx);

    // ─── C5 reveal (C5R) ─── per-render law (chat.tsx:650,2539):
    // recomputed from the view + phase, like the oracle; `revealed`
    // is the draft's stored half.
    let requires_reveal = requires_reveal_for(q, phase);
    let pending_reveal = reveal_pending(requires_reveal, draft.revealed);

    let mut kind_label = question_card_label(&q.tool, q.question_type.as_deref()).to_string();
    if q.multi_select && !q.free_text {
        kind_label.push_str(" · SELECT ALL THAT APPLY");
    }

    let q_md_id = ElementId::Name(format!("active-q-{chat_id}-{}", q.tool_call_id).into());
    let det_md_id = ElementId::Name(format!("active-q-det-{chat_id}-{}", q.tool_call_id).into());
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

    // The open dock form (unchanged below); the C5R assembly after it
    // swaps in the reveal invitation while `pending_reveal` — the
    // oracle keeps the form mounted-but-hidden so a half-made
    // selection survives (question-dock.tsx:170-171,288); here the
    // answers live in the draft, so unmounting the form view loses
    // nothing (deviation candidate, fold morphs are separate).
    //
    // ─── QGW ─── two-column arrangement (oracle
    // question-dock.tsx:1090-1113): question column left
    // (`QUESTION_COLUMN_PAD` pl-4 pr-3 pt-3 pb-2, own scroller),
    // answer column right at the solved answer width
    // (`ANSWER_COLUMN_FRAME` flex-col justify-center wrapping
    // `ANSWER_OPTIONS_PAD` pl-3 pr-4 pt-3 with options + confidence),
    // thinking field full width below, no divider. The question track
    // is flexible (oracle `minmax(0, 1fr)` → flex_1/min_w_0); the
    // answer track is the solved px width. Column caps keep the
    // render's existing 460px stand-in for the measured --dock-max-h
    // (composer budget seam, dockG11). Stacked (or no solved layout)
    // keeps today's single scroll area exactly.
    // parity: learnharness/components/question-dock.tsx:1095-1112 — spec 06 §adaptive layout
    let columns_answer_w = match layout {
        Some(QuestionLayout::Columns { answer, .. }) => Some(*answer),
        _ => None,
    };

    // Kind label
    let kind_label_el = div()
        .mb_1()
        .font_family(lh.mono_font.clone())
        .text_size(px(TEXT_XS))
        .font_weight(FontWeight::MEDIUM)
        .text_color(muted)
        .child(kind_label);

    // Question prompt
    let question_el = div()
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
        );

    // Details / instructions line
    let details_el = q
        .details
        .as_ref()
        .filter(|d| !d.trim().is_empty())
        .map(|details| {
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
                )
        });

    // Confidence slider row (quiz only); bottom pad follows the
    // arrangement (`CONFIDENCE_ROW_PAD` pb-3.5 in columns,
    // question-layout.ts:182; the stacked row keeps pb-2).
    let confidence_el = {
        let row = h_flex()
            .w_full()
            .items_center()
            .gap_3()
            .pt_1p5()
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
            );
        if columns_answer_w.is_some() {
            row.pb_3p5()
        } else {
            row.pb_2()
        }
    };

    // Bottom composer-twin field ("YOUR THINKING" or "YOUR ANSWER") + Submit answer
    let thinking_field = div()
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
        );

    let dock_body = if let Some(answer_w) = columns_answer_w {
        v_flex()
            .w_full()
            .child(
                h_flex()
                    .w_full()
                    .items_stretch()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .max_h(px(460.0))
                            .overflow_y_scrollbar()
                            .pl_4()
                            .pr_3()
                            .pt_3()
                            .pb_2()
                            .child(kind_label_el)
                            .child(question_el)
                            .when_some(details_el, |el, d| el.child(d)),
                    )
                    .child(
                        v_flex()
                            .w(px(answer_w as f32))
                            .flex_shrink_0()
                            .min_w_0()
                            .max_h(px(460.0))
                            .justify_center()
                            .child(
                                v_flex()
                                    .w_full()
                                    .min_h_0()
                                    .max_h(px(460.0))
                                    .overflow_y_scrollbar()
                                    .pl_3()
                                    .pr_4()
                                    .pt_3()
                                    .child(options_col)
                                    .when(is_quiz, |el| el.child(confidence_el)),
                            ),
                    ),
            )
            .child(thinking_field)
    } else {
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
                    .child(kind_label_el)
                    .child(question_el)
                    .when_some(details_el, |el, d| el.child(d))
                    // Options + trailing row
                    .when(!q.free_text && !q.options.is_empty(), |el| {
                        el.child(options_col)
                    })
                    // Confidence slider row (quiz only)
                    .when(is_quiz, |el| el.child(confidence_el)),
            )
            .child(thinking_field)
    };

    // ─── C5R assembly ─── reading field above the dock while
    // `requiresReveal` (chat.tsx:2951 — mounted even after reveal;
    // only the dictation claim ends then), invitation while
    // reveal-pending, else the open form.
    let mut root = v_flex().w_full();
    if requires_reveal {
        root = root.child(render_reading_thinking_field(draft, &lh));
    }
    if pending_reveal {
        root = root.child(render_reveal_invitation(q, &lh, cx));
    } else {
        root = root.child(dock_body);
    }
    root
}

#[cfg(test)]
mod tests {
    use super::{
        dictation_text_mode_for, initial_revealed, non_empty_trimmed, question_preview_text,
        reading_thinking_for, requires_reveal_for,
    };
    use lh_core::dock_state::reveal_pending;
    use lh_server::{OptionView, QuestionView};

    fn q(tool: &str, question_type: Option<&str>) -> QuestionView {
        QuestionView {
            tool_call_id: "call_1".to_string(),
            tool: tool.to_string(),
            question_type: question_type.map(str::to_string),
            free_text: false,
            graded: true,
            question: "Q?".to_string(),
            details: None,
            options: Vec::new(),
            multi_select: false,
            answer: None,
        }
    }

    #[test]
    fn non_empty_trimmed_strips_whitespace() {
        assert_eq!(non_empty_trimmed("   \n\t "), None);
        assert_eq!(non_empty_trimmed("  hello  "), Some("hello".to_string()));
    }

    // parity: learnharness/components/question-dock.tsx:420-429 — spec 06 §2.10
    // (mode law; the dictation target follows it at :498-506).
    #[test]
    fn dictation_text_mode_matrix_over_view_fields() {
        fn qv(tool: &str, free_text: bool, graded: bool, n_options: usize) -> QuestionView {
            let mut v = q(tool, None);
            v.free_text = free_text;
            v.graded = graded;
            v.options = (1..=n_options)
                .map(|index| OptionView {
                    index,
                    label: format!("opt{index}"),
                    description: None,
                })
                .collect();
            v
        }
        // Quiz/probe fold onto quiz: always select → thinking field.
        assert!(!dictation_text_mode_for(&qv("quiz", false, true, 2)));
        assert!(!dictation_text_mode_for(&qv("probe", false, true, 2)));
        // Explain/recall fold onto explain: always text → answer field.
        assert!(dictation_text_mode_for(&qv("explain", true, true, 0)));
        assert!(dictation_text_mode_for(&qv("recall", true, true, 0)));
        // Ask: select WITH options, text without (options optional,
        // question-core.ts:366-383).
        assert!(!dictation_text_mode_for(&qv(
            "ask_user_question",
            false,
            false,
            2
        )));
        assert!(dictation_text_mode_for(&qv(
            "ask_user_question",
            false,
            false,
            0
        )));
    }

    // parity: learnharness/components/chat.tsx:650 — spec 06 §2.10
    // (law: src/core/question-core.ts:233-236, tested in lh-core
    // dock_state; here the view-field mapping is pinned).
    #[test]
    fn needs_reveal_matrix_over_view_fields() {
        // Teach checks collapse behind the reveal (both quizzing tools).
        assert!(requires_reveal_for(&q("quiz", Some("check")), "teach"));
        assert!(requires_reveal_for(&q("explain", Some("check")), "teach"));
        // Pre-type records render check-style.
        assert!(requires_reveal_for(&q("quiz", None), "teach"));
        assert!(requires_reveal_for(&q("explain", None), "teach"));
        // Predictions always arrive OPEN.
        assert!(!requires_reveal_for(&q("quiz", Some("predict")), "teach"));
        assert!(!requires_reveal_for(
            &q("explain", Some("predict")),
            "teach"
        ));
        // Probe phase never reveals, whatever the type.
        assert!(!requires_reveal_for(&q("quiz", Some("check")), "probe"));
        assert!(!requires_reveal_for(&q("quiz", Some("predict")), "probe"));
        assert!(!requires_reveal_for(&q("probe", Some("check")), "probe"));
        assert!(!requires_reveal_for(&q("probe", Some("check")), "teach"));
        // Ask never reveals.
        assert!(!requires_reveal_for(
            &q("ask_user_question", Some("check")),
            "teach"
        ));
    }

    // parity: learnharness/components/chat.tsx:2538-2539,2564-2570 —
    // spec 06 §2.10. Invitation shows iff reveal-pending.
    #[test]
    fn invitation_shown_iff_reveal_pending() {
        // Fresh teach check after the composer: unrevealed → invitation.
        let fresh = initial_revealed(true, false);
        assert!(reveal_pending(true, fresh));
        // Queued behind another question: arrived revealed → no invitation.
        let follow = initial_revealed(true, true);
        assert!(!reveal_pending(true, follow));
        // Non-reveal questions never show the invitation.
        assert!(!reveal_pending(false, initial_revealed(false, false)));
        assert!(!reveal_pending(false, initial_revealed(false, true)));
        // Learner clicks: revealed flips, invitation gone.
        assert!(!reveal_pending(true, true));
    }

    // parity: learnharness/components/chat.tsx:2533,2538 — spec 06 §2.10.
    #[test]
    fn revealed_default_per_mount_law() {
        assert!(
            !initial_revealed(true, false),
            "teach check mounts collapsed"
        );
        assert!(
            initial_revealed(true, true),
            "follow-question arrives revealed"
        );
        assert!(initial_revealed(false, false));
        assert!(initial_revealed(false, true));
    }

    // parity: learnharness/components/chat.tsx:759,2180-2183 — spec 06
    // §2.10 (trim + requiresReveal gate; buildAnswer
    // question-core.ts:757). The carrier field on
    // `lh_core::QuestionAnswer` is `reading_thinking` (see build_answer).
    #[test]
    fn reading_thinking_included_iff_requires_reveal() {
        assert_eq!(
            reading_thinking_for(true, "  while reading\n"),
            Some("while reading".to_string())
        );
        assert_eq!(reading_thinking_for(true, "   "), None);
        assert_eq!(reading_thinking_for(true, ""), None);
        assert_eq!(reading_thinking_for(false, "while reading"), None);
        assert_eq!(reading_thinking_for(false, ""), None);
    }

    // parity: learnharness/components/question-preview.tsx:25-86,136-138,184
    // — D112. Text law only; the one-line measured fit (and its "..."
    // affix on overflow) is gpui-pre's native truncation at render.
    #[test]
    fn preview_text_fits_unchanged_no_dots() {
        assert_eq!(question_preview_text("What is 2 + 2?"), "What is 2 + 2?");
        assert_eq!(question_preview_text(""), "");
        assert_eq!(question_preview_text("  \n\t "), "");
        // Long plain text passes through whole; the dots appear only when
        // the measured render truncates (or the scan cut, below).
        let long = "word ".repeat(40);
        let expected = long.trim().to_string();
        assert_eq!(question_preview_text(&long), expected);
        assert!(!question_preview_text(&long).ends_with("..."));
    }

    #[test]
    fn preview_text_collapses_whitespace_and_strips_markers() {
        assert_eq!(question_preview_text("a\n\n  b\tc"), "a b c");
        assert_eq!(
            question_preview_text("What is **bold** and *ital* and ~~gone~~?"),
            "What is bold and ital and gone?"
        );
        assert_eq!(
            question_preview_text("snake_case stays"),
            "snake_case stays"
        );
        assert_eq!(
            question_preview_text("see [the docs](https://x.test/p) now"),
            "see the docs now"
        );
        assert_eq!(
            question_preview_text("pic ![a cat](cat.png) here"),
            "pic a cat here"
        );
        assert_eq!(question_preview_text("a <b>bold</b> <br> b"), "a bold b");
        assert_eq!(question_preview_text("# Heading\n\nbody"), "Heading body");
        assert_eq!(question_preview_text("- one\n- two"), "one two");
    }

    #[test]
    fn preview_text_inline_code_verbatim_spaces() {
        // question-preview.tsx:41-42 — inlineCode content is not collapsed.
        assert_eq!(
            question_preview_text("run `make  test` now"),
            "run make  test now"
        );
    }

    #[test]
    fn preview_text_stops_at_code_block_and_block_math() {
        // Oracle cut marker (:83) appends "..." even when the prefix fits
        // (:136-138 truncated check, :184 ellipsis span).
        assert_eq!(
            question_preview_text("Intro\n```\ncode\n```\nrest"),
            "Intro..."
        );
        assert_eq!(question_preview_text("```\ncode"), "...");
        assert_eq!(
            question_preview_text("Intro\n$$\nx^2\n$$\nrest"),
            "Intro..."
        );
        assert_eq!(question_preview_text("Intro\n\\[x\\]\nrest"), "Intro...");
    }

    #[test]
    fn preview_text_inline_math_kept_as_source() {
        // Interim: the oracle renders KaTeX glyphs
        // (question-preview.tsx:180-182); the text layer keeps the span.
        assert_eq!(
            question_preview_text("If \\(p_1 = 0.70\\) holds, pick"),
            "If \\(p_1 = 0.70\\) holds, pick"
        );
        assert_eq!(
            question_preview_text("cost is $5 today"),
            "cost is $5 today"
        );
    }
}
