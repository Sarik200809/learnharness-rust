//! ─── QGW ─── GPUI consumption of the lh-core question-layout solver.
//!
//! Stand-in measurement of the active question (the GPUI analog of the
//! oracle's off-screen DOM probe, `components/question-layout.ts:278-444`):
//! greedy word wrap over `TextSystem::shape_line` widths in the live prose
//! font (`plan_view::GpuiLabelMeasure` idiom) produces a
//! [`QuestionMeasure`] (lh-core numbers only); the decision itself is the
//! lh-core solver's (`solve_measured_opt`, oracle `useQuestionLayout`
//! DECIDE branch, `components/use-question-layout.ts:129-132`).
//!
//! Measurement is cached per (chat, toolCallId, font key) and reused only
//! for the same content fingerprint (oracle cache law,
//! `use-question-layout.ts:118,129`; fingerprint reuse law
//! `question-layout.ts:597-598`). `70ch` mirrors the probe box
//! (`question-layout.ts:271,340-343,414`): a `70ch` div in `.lh-prose`, i.e.
//! the advance of 70 `0` glyphs at the prose size/regular weight, shaped
//! here directly.
//!
//! Stand-in deviations from the DOM probe (recorded, spec 06 §adaptive):
//! text is the raw markdown source (the oracle wraps rendered rich text);
//! heights are line-count × the render's own line-heights plus the render's
//! margins/paddings, not measured boxes; media natural widths are 0 (no
//! diagram sizing seam in the dock cards); the fingerprint counts are
//! content-derived proxies for the DOM counts (`question-layout.ts:601-610`)
//! — question byte length stands in for descendant-element count (like
//! the oracle's counts, length-changing edits bust the cache); font
//! epoch is 0 (bundled fonts are static).
//! parity: learnharness/components/question-layout.ts:531-549 — spec 06 §adaptive layout

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use gpui_kit::*;
use lh_core::question_layout::{
    column_bounds, curve_widths, dock_container_max, height_curve, layout_font_key, layout_width,
    question_card_geometry, question_content_fingerprint, solve_measured_opt, two_column_triggered,
    ContentFingerprintInput, LayoutFontInput, MeasuredColumn, MeasuredColumns, QuestionLayout,
    QuestionMeasure,
};
use lh_server::QuestionView;

use crate::theme::{LhTheme, TEXT_BASE, TEXT_SM, TEXT_XS};

/// Oracle `MEASURED_MAX` (`use-question-layout.ts:56`): the measure cache
/// holds at most this many entries, evicting the oldest.
pub const QGW_CACHE_MAX: usize = 256;

/// The dock container rem (oracle `rootRem` default 16,
/// `question-layout.ts:193-196`); the same constant the dock law uses.
pub const QGW_REM: f64 = 16.0;

/// `adaptiveQuestions` default ON (spec 01 settings table, default true;
/// `chat.tsx:2690` reads `appearance.adaptiveQuestions`). SEAM: the
/// resolved [`lh_server::Appearance`] does not expose the flag yet, so the
/// default stands in here; the folding below takes it as a parameter and
/// `dock_width_px` re-gates on it, so wiring the real setting later is a
/// one-line change at the composer call sites.
pub const QGW_ADAPTIVE_DEFAULT_ON: bool = true;

/// Text roles whose shaped widths the stand-in measure needs. Sizes and
/// weights mirror the dock render (`question_card.rs`): the question
/// prompt at prose size/medium/1.45, details at `TEXT_BASE`/1.45, option
/// labels at 15px/1.4, option descriptions at `TEXT_SM`, the kind label in
/// the mono font at `TEXT_XS`/medium.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextRole {
    Question,
    Body,
    Option,
    OptionDesc,
    Label,
}

/// The dock spacing the probe box models actually carries, in px (the
/// render's own classes): question column `pl-4 pr-3 pt-3 pb-2`
/// (`QUESTION_COLUMN_PAD`, `question-layout.ts:177`), answer column
/// `pl-3 pr-4 pt-3` (`ANSWER_OPTIONS_PAD`, :184), stacked `px-4 pt-3`
/// (`STACKED_AREA_PAD`, :180), confidence `pt-1.5 pb-3.5` columns /
/// `pb-2` stacked (`CONFIDENCE_ROW_PAD`, :182; the Rust stacked row).
const QUESTION_COL_CHROME: f64 = 28.0; // 16 + 12
const ANSWER_COL_CHROME: f64 = 28.0; // 12 + 16
const QUESTION_COL_PAD_V: f64 = 20.0; // pt-3 (12) + pb-2 (8)
const ANSWER_COL_PAD_TOP: f64 = 12.0; // pt-3
const STACKED_PAD_X: f64 = 32.0; // px-4 both sides
const OPTION_ROW_INSET: f64 = 52.0; // px-3*2 (24) + 16px mark + gap-3 (12)
const OPTION_ROW_PAD_V: f64 = 18.0; // py-2 (16) + 1px borders ×2
const OPTION_ROW_MARK: f64 = 16.0;
const OPTIONS_GAP: f64 = 8.0; // gap-2 between option rows
const OPTIONS_PAD_B: f64 = 8.0; // pb-2 on the options column
const LABEL_H: f64 = 15.4; // TEXT_XS line (11 × 1.4, stand-in)
const LABEL_MB: f64 = 4.0; // mb-1
const QUESTION_MB: f64 = 10.0; // mb-2.5
const DETAILS_MB: f64 = 12.0; // mb-3
const CONFIDENCE_H: f64 = 16.0; // slider rail height (question_card)
const CONFIDENCE_PAD_TOP: f64 = 6.0; // pt-1.5
const CONFIDENCE_PAD_B_COLS: f64 = 14.0; // pb-3.5
const CONFIDENCE_PAD_B_STACKED: f64 = 8.0; // pb-2 (Rust stacked row)
const OPTION_LABEL_SIZE: f64 = 15.0;
const OPTION_LABEL_LH: f64 = 21.0; // 15 × 1.4
const OPTION_DESC_LH: f64 = 17.5; // TEXT_SM (12.5) × 1.4, stand-in

/// One option's text for measurement (label + optional description).
#[derive(Debug, Clone, PartialEq)]
pub struct OptionText {
    pub label: String,
    pub description: Option<String>,
}

/// The question's measurable text, extracted from the view. `quiz` adds
/// the confidence row to the answer part; `ask_other` adds the dashed
/// "Type your own answer…" row (oracle option list contents,
/// `question-dock.tsx` optionList / confidenceRow).
#[derive(Debug, Clone, PartialEq)]
pub struct QuestionTexts {
    pub question: String,
    pub details: Option<String>,
    pub options: Vec<OptionText>,
    pub quiz: bool,
    pub ask_other: bool,
}

/// Extract [`QuestionTexts`] from a pending question view. Columns exist
/// only for questions with options (the probe's answer box is absent
/// otherwise, `question-layout.ts:537`); text-answer questions measure
/// stacked-only.
pub fn texts_for(q: &QuestionView) -> QuestionTexts {
    let quiz = q.graded && !q.free_text && !q.options.is_empty();
    let ask_other = !q.graded && !q.free_text && !q.options.is_empty();
    QuestionTexts {
        question: q.question.clone(),
        details: q.details.clone().filter(|d| !d.trim().is_empty()),
        options: q
            .options
            .iter()
            .map(|o| OptionText {
                label: o.label.clone(),
                description: o.description.clone().filter(|d| !d.trim().is_empty()),
            })
            .collect(),
        quiz,
        ask_other,
    }
}

/// Rich-content marker count (stand-in for the probe's
/// `.katex, svg, img, code, table` selector count,
/// `question-layout.ts:606`).
fn rich_marker_count(text: &str) -> usize {
    text.matches("$$").count()
        + text.matches("```").count()
        + text.matches("![").count()
        + text.matches("<svg").count()
        + text.matches("<img").count()
        + text.matches("$").count()
}

/// The GPUI stand-in for TS `questionContentFingerprint`
/// (`question-layout.ts:601-610`), joined by the lh-core pure join.
/// Mapping (documented stand-in): question byte length (question +
/// details) for the descendant count, rich-marker count over question and
/// options (draft fields excluded — the Other row's typed text never
/// enters `options`, and `dont_know`'s marker text is the constant
/// "I don't know" the oracle counts as option text), option label +
/// description length (+ the IDK label on quizzes) for option text
/// length, font epoch 0.
pub fn question_fingerprint(q: &QuestionView) -> String {
    let texts = texts_for(q);
    let details = texts.details.as_deref().unwrap_or("");
    let mut rich = rich_marker_count(&texts.question) + rich_marker_count(details);
    let mut option_text_len = 0usize;
    for o in &texts.options {
        rich += rich_marker_count(&o.label);
        option_text_len += o.label.len();
        if let Some(d) = &o.description {
            rich += rich_marker_count(d);
            option_text_len += d.len();
        }
    }
    if texts.quiz {
        option_text_len += "I don't know".len();
    }
    question_content_fingerprint(&ContentFingerprintInput {
        question_elements: texts.question.len() + details.len(),
        rich_elements: rich,
        option_text_len,
        font_epoch: 0,
    })
}

/// Enabled folding for the hook-level solve: the oracle request is null
/// (stacked at the default, no widening) when adaptation is off, the
/// block is unmeasured, or no live card is present
/// (`chat.tsx:2690,2698-2702`; `use-question-layout.ts:92-93,113-117`),
/// and the dock law additionally requires expanded && !reveal-pending
/// (`chat.tsx:2704`). The caller folds all into `enabled` for
/// `solve_measured_opt` (lh-core module docs).
pub fn qgw_enabled(
    adaptive: bool,
    expanded: bool,
    reveal_pending: bool,
    block_w: f64,
    live_card: bool,
) -> bool {
    adaptive && expanded && !reveal_pending && live_card && block_w > 0.0 && block_w.is_finite()
}

/// Greedy word-wrap line count at a content width (words never split,
/// the `GpuiLabelMeasure::lines` idiom). Empty text is 0 lines.
fn wrapped_lines<F: Fn(TextRole, &str) -> f64>(
    role: TextRole,
    text: &str,
    width: f64,
    w: &F,
) -> usize {
    let mut lines = 0usize;
    let mut current = String::new();
    for word in text.split_whitespace() {
        if current.is_empty() {
            current = word.to_string();
        } else if w(role, &format!("{current} {word}")) <= width {
            current = format!("{current} {word}");
        } else {
            lines += 1;
            current = word.to_string();
        }
    }
    if !current.is_empty() {
        lines += 1;
    }
    lines
}

/// Widest unbreakable word width for a role.
fn widest_word<F: Fn(TextRole, &str) -> f64>(role: TextRole, text: &str, w: &F) -> f64 {
    text.split_whitespace()
        .map(|word| w(role, word))
        .fold(0.0, f64::max)
}

/// Dimensions the pure measure needs besides the text and the width fn.
#[derive(Debug, Clone, Copy)]
pub struct MeasureDims {
    /// Column floor px (23rem at the caller's rem).
    pub floor: f64,
    /// Default card inner width px (46rem container less chrome).
    pub base: f64,
    /// Measured 70ch box width px (see module docs).
    pub ch_px: f64,
    /// Prose size px (question prompt size / line height base).
    pub prose_size: f64,
}

/// Build the content-only [`QuestionMeasure`] from shaped widths — the
/// pure core of TS `measureQuestionContent` (`question-layout.ts:531-549`):
/// stacked need + trigger heights at the default width, then both
/// columns' bounds (`column_bounds`, the probe's `column` arithmetic at
/// :433-441) and, only when triggered, their height curves (:542-546).
/// Media natural width is 0 (stand-in deviation, module docs).
pub fn build_measure<F: Fn(TextRole, &str) -> f64>(
    texts: &QuestionTexts,
    dims: &MeasureDims,
    width_of: &F,
) -> QuestionMeasure {
    let question_line_h = dims.prose_size * 1.45;
    let details_line_h = f64::from(TEXT_BASE) * 1.45;

    // Question part height at a content width (label + prompt + details,
    // with their margins; the stacked trigger reads this at base−32).
    let question_height = |cw: f64| -> f64 {
        let mut h = LABEL_H + LABEL_MB;
        if !texts.question.trim().is_empty() {
            h += wrapped_lines(TextRole::Question, &texts.question, cw, width_of) as f64
                * question_line_h
                + QUESTION_MB;
        }
        if let Some(details) = &texts.details {
            h += wrapped_lines(TextRole::Body, details, cw, width_of) as f64 * details_line_h
                + DETAILS_MB;
        }
        h
    };

    // One fixed-height trailing row (IDK / Other), never wraps at floors.
    let trailing_row_h = |ask_other: bool| -> f64 {
        if ask_other {
            40.0 // h-22 input + py-2 + borders (render stand-in)
        } else {
            f64::from(TEXT_SM) * 1.4 + OPTION_ROW_PAD_V // "I don't know"
        }
    };

    // Answer part height at a row-text width, confidence pad variant.
    let answer_height = |text_w: f64, confidence_pad_b: f64| -> f64 {
        let mut h = 0.0;
        let mut rows = 0usize;
        for opt in &texts.options {
            let label_lines = wrapped_lines(TextRole::Option, &opt.label, text_w, width_of) as f64;
            let desc_lines = opt
                .description
                .as_deref()
                .map(|d| wrapped_lines(TextRole::OptionDesc, d, text_w, width_of) as f64)
                .unwrap_or(0.0);
            let text_h = label_lines * OPTION_LABEL_LH + desc_lines * OPTION_DESC_LH;
            h += text_h.max(OPTION_ROW_MARK) + OPTION_ROW_PAD_V;
            rows += 1;
        }
        if texts.quiz || texts.ask_other {
            h += trailing_row_h(texts.ask_other);
            rows += 1;
        }
        if rows > 1 {
            h += OPTIONS_GAP * (rows - 1) as f64;
        }
        if rows > 0 {
            h += OPTIONS_PAD_B;
        }
        if texts.quiz {
            h += CONFIDENCE_PAD_TOP + CONFIDENCE_H + confidence_pad_b;
        }
        h
    };

    // Stacked need: widest unbreakable content in the stacked card
    // (probe `unbreakable(stacked, base)`, at least base).
    let mut widest = widest_word(TextRole::Question, &texts.question, width_of);
    if let Some(details) = &texts.details {
        widest = widest.max(widest_word(TextRole::Body, details, width_of));
    }
    let mut widest_option = 0.0f64;
    for opt in &texts.options {
        widest_option = widest_option.max(widest_word(TextRole::Option, &opt.label, width_of));
        if let Some(d) = &opt.description {
            widest_option = widest_option.max(widest_word(TextRole::OptionDesc, d, width_of));
        }
    }
    let stacked_need = dims
        .base
        .max((widest + STACKED_PAD_X).max(widest_option + OPTION_ROW_INSET + STACKED_PAD_X));

    if texts.options.is_empty() {
        return QuestionMeasure {
            stacked_need,
            columns: None,
        };
    }

    // Trigger: both parts at the default stacked width (content width
    // base − stacked side padding), answer includes confidence.
    let stacked_cw = (dims.base - STACKED_PAD_X).max(1.0);
    let triggered = two_column_triggered(
        question_height(stacked_cw),
        answer_height(
            (stacked_cw - OPTION_ROW_INSET).max(1.0),
            CONFIDENCE_PAD_B_STACKED,
        ),
    );

    // Column bounds (probe.column at :433-441 with media = 0).
    let q_unbreakable = widest + QUESTION_COL_CHROME;
    let a_unbreakable = widest_option + OPTION_ROW_INSET + ANSWER_COL_CHROME;
    let qb = column_bounds(
        dims.floor,
        q_unbreakable,
        0.0,
        dims.ch_px,
        QUESTION_COL_CHROME,
    );
    let ab = column_bounds(
        dims.floor,
        a_unbreakable,
        0.0,
        dims.ch_px,
        ANSWER_COL_CHROME,
    );

    // Column box heights (padding included, as the probe reads boxes):
    // question pt-3+pb-2; answer pt-3 plus its confidence pb-3.5.
    let column = |min: f64, preferred_min: f64, max: f64, height: &dyn Fn(f64) -> f64| {
        if triggered {
            let widths = curve_widths(min, preferred_min, max);
            let heights = height_curve(&widths, |w| height(w));
            MeasuredColumn {
                min,
                preferred_min,
                max,
                widths,
                heights,
            }
        } else {
            // Not triggered: curves never needed (TS :544-545).
            MeasuredColumn {
                min,
                preferred_min,
                max,
                widths: vec![min],
                heights: vec![0.0],
            }
        }
    };

    let question_col = column(qb.min, qb.preferred_min, qb.max, &|w: f64| {
        question_height((w - QUESTION_COL_CHROME).max(1.0)) + QUESTION_COL_PAD_V
    });
    let answer_col = column(ab.min, ab.preferred_min, ab.max, &|w: f64| {
        answer_height(
            (w - ANSWER_COL_CHROME - OPTION_ROW_INSET).max(1.0),
            CONFIDENCE_PAD_B_COLS,
        ) + ANSWER_COL_PAD_TOP
    });

    QuestionMeasure {
        stacked_need,
        columns: Some(MeasuredColumns {
            triggered,
            question: question_col,
            answer: answer_col,
        }),
    }
}

/// The per-question measure cache (oracle `measured` map,
/// `use-question-layout.ts:54-61`): keyed by cacheId|base|floor|fontKey,
/// entry reused only for the same content fingerprint (:129).
#[derive(Debug, Default)]
pub struct QgwCache {
    entries: HashMap<String, (String, QuestionMeasure)>,
    order: VecDeque<String>,
}

impl QgwCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Cache key exactly as the oracle builds it (:118).
    pub fn cache_key(cache_id: &str, base: f64, floor: f64, font_key: &str) -> String {
        format!("{cache_id}|{base}|{floor}|{font_key}")
    }

    /// The cached measure for `key` iff its content fingerprint matches.
    pub fn get(&self, key: &str, content: &str) -> Option<QuestionMeasure> {
        self.entries
            .get(key)
            .filter(|(c, _)| c == content)
            .map(|(_, m)| m.clone())
    }

    /// Store a measure, evicting oldest-first past [`QGW_CACHE_MAX`]
    /// (oracle `remember`, :57-61).
    pub fn put(&mut self, key: String, content: String, measure: QuestionMeasure) {
        if self.entries.contains_key(&key) {
            self.order.retain(|k| k != &key);
        }
        self.entries.insert(key.clone(), (content, measure));
        self.order.push_back(key);
        while self.entries.len() > QGW_CACHE_MAX {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// GPUI shaping stand-in measure (the `GpuiLabelMeasure` idiom over
/// `WindowTextSystem::shape_line`): widths per [`TextRole`] in the live
/// prose/mono fonts at the render's sizes and weights.
pub struct GpuiQuestionMeasure {
    system: WindowTextSystem,
    prose_font: String,
    mono_font: String,
    prose_size: f64,
}

impl GpuiQuestionMeasure {
    pub fn new(cx: &App, lh: &LhTheme) -> Self {
        Self {
            system: WindowTextSystem::new(cx.text_system().clone()),
            prose_font: lh.prose_font.to_string(),
            mono_font: lh.mono_font.to_string(),
            prose_size: f64::from(lh.prose_size),
        }
    }

    fn shaped_width(&self, family: &str, size: f64, weight: FontWeight, text: &str) -> f64 {
        if text.is_empty() {
            return 0.0;
        }
        // shape_line panics on newlines in debug builds (plan_view idiom).
        let clean: String = text
            .chars()
            .map(|c| if c == '\n' { ' ' } else { c })
            .collect();
        let mut fnt = font(family.to_string());
        fnt.weight = weight;
        let run = TextRun {
            len: clean.len(),
            font: fnt,
            color: transparent_black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = self
            .system
            .shape_line(clean.into(), px(size as f32), &[run], None);
        f64::from(f32::from(shaped.width()))
    }

    /// Width of one line of `text` in `role`'s font.
    pub fn width(&self, role: TextRole, text: &str) -> f64 {
        let (family, size, weight): (&str, f64, FontWeight) = match role {
            TextRole::Question => (&self.prose_font, self.prose_size, FontWeight::MEDIUM),
            TextRole::Body => (&self.prose_font, f64::from(TEXT_BASE), FontWeight::NORMAL),
            TextRole::Option => (&self.prose_font, OPTION_LABEL_SIZE, FontWeight::NORMAL),
            TextRole::OptionDesc => (&self.prose_font, f64::from(TEXT_SM), FontWeight::NORMAL),
            TextRole::Label => (&self.mono_font, f64::from(TEXT_XS), FontWeight::MEDIUM),
        };
        self.shaped_width(family, size, weight, text)
    }

    /// The 70ch measure: 70 `0` advances in the prose font at prose size,
    /// regular weight (the probe's `.lh-prose` box, `question-layout.ts:340-343`).
    /// Falls back to a half-em average if shaping yields nothing.
    pub fn ch_px(&self) -> f64 {
        let zeros = "0".repeat(70);
        let w = self.shaped_width(
            &self.prose_font,
            self.prose_size,
            FontWeight::NORMAL,
            &zeros,
        );
        if w > 0.0 && w.is_finite() {
            w
        } else {
            self.prose_size * 35.0
        }
    }
}

/// Solve the active question's layout for this frame: oracle DECIDE over
/// the (possibly cached) measure, or `None` when adaptation is gated off
/// (`solve_measured_opt` enabled folding; `use-question-layout.ts:92-93,113-117,129-132`).
/// `available` is the dock-container cap less chrome
/// (`chat.tsx:2693,2699` over `dock_container_max`).
/// parity: learnharness/components/use-question-layout.ts:92-132 — spec 06 §adaptive layout
#[allow(clippy::too_many_arguments)]
pub fn solve_active_question_layout(
    cache: &Arc<Mutex<QgwCache>>,
    cx: &App,
    lh: &LhTheme,
    chat_id: &str,
    q: &QuestionView,
    adaptive: bool,
    expanded: bool,
    reveal_pending: bool,
    block_w: f64,
) -> Option<QuestionLayout> {
    let geometry = question_card_geometry(QGW_REM);
    if !qgw_enabled(adaptive, expanded, reveal_pending, block_w, true) {
        return None;
    }
    let container_max = dock_container_max(block_w, QGW_REM, lh.transcript_max_rem.map(f64::from));
    let available = (container_max - geometry.chrome).max(0.0);

    let font_key = layout_font_key(&LayoutFontInput {
        font_family: Some(&lh.prose_font),
        prose_font_size: f64::from(lh.prose_size),
        code_ligatures: false,
        heading_weight: Some(f64::from(lh.heading_weight.0)),
    });
    let cache_id = format!("{chat_id}/{}|dock", q.tool_call_id);
    let key = QgwCache::cache_key(&cache_id, geometry.base, geometry.floor, &font_key);
    let content = question_fingerprint(q);

    let cached = cache
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&key, &content);
    let measure = match cached {
        Some(m) => m,
        None => {
            let shaped = GpuiQuestionMeasure::new(cx, lh);
            let dims = MeasureDims {
                floor: geometry.floor,
                base: geometry.base,
                ch_px: shaped.ch_px(),
                prose_size: f64::from(lh.prose_size),
            };
            let built = build_measure(&texts_for(q), &dims, &|role, text| shaped.width(role, text));
            cache
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .put(key, content, built.clone());
            built
        }
    };
    solve_measured_opt(true, &measure, available, geometry.base)
}

/// The solved layout's dock width input (`layout_width`, lh-core) — the
/// value `dock_width_px` consumes as `solved_layout_width` (oracle
/// `adaptedW`, `chat.tsx:2704-2707`).
pub fn solved_dock_width_input(layout: Option<&QuestionLayout>) -> Option<f64> {
    layout.map(layout_width)
}

#[cfg(test)]
mod tests {
    // Explicit imports only: `use super::*` would pull this module's
    // `use gpui_kit::*` glob into scope, whose `test` macro (gpui::test,
    // re-exported by gpui-kit with test-support) shadows Rust's built-in
    // `#[test]`; that macro generates an outer unqualified `#[test]` fn
    // wrapping the inner fn item, which re-resolves to itself and
    // recurses unboundedly in syn's item parsing — rustc stack overflow
    // (SIGSEGV in gpui-pre-macros), first at this module's initial
    // `#[test]`. gpui-kit lib.rs warns test modules must import Kit types
    // explicitly; same precedent at stage.rs:873 / math_plugin.rs:649.
    use super::{
        build_measure, qgw_enabled, question_fingerprint, solved_dock_width_input, MeasureDims,
        OptionText, QgwCache, QuestionTexts, TextRole, QGW_CACHE_MAX, STACKED_PAD_X,
    };
    use lh_core::dock_state::dock_width_px;
    use lh_core::question_layout::{solve_measured_opt, QuestionLayout, QuestionMeasure};
    use lh_server::{OptionView, QuestionView};

    /// Fake shaping: per-role fixed advance per char.
    fn fake_width(role: TextRole, text: &str) -> f64 {
        let advance = match role {
            TextRole::Question => 10.0,
            TextRole::Body => 9.0,
            TextRole::Option => 8.0,
            TextRole::OptionDesc => 7.0,
            TextRole::Label => 6.0,
        };
        text.chars().count() as f64 * advance
    }

    fn dims() -> MeasureDims {
        MeasureDims {
            floor: 368.0,
            base: 702.0,
            ch_px: 630.0, // 70 chars × 9 (Body advance)
            prose_size: 16.0,
        }
    }

    fn texts(question: &str, options: &[&str], quiz: bool) -> QuestionTexts {
        QuestionTexts {
            question: question.to_string(),
            details: None,
            options: options
                .iter()
                .map(|l| OptionText {
                    label: l.to_string(),
                    description: None,
                })
                .collect(),
            quiz,
            ask_other: !quiz && !options.is_empty(),
        }
    }

    fn qv(question: &str, options: &[&str]) -> QuestionView {
        QuestionView {
            tool_call_id: "call_1".to_string(),
            tool: "quiz".to_string(),
            question_type: Some("check".to_string()),
            free_text: false,
            graded: true,
            question: question.to_string(),
            details: None,
            options: options
                .iter()
                .enumerate()
                .map(|(i, l)| OptionView {
                    index: i + 1,
                    label: l.to_string(),
                    description: None,
                })
                .collect(),
            multi_select: false,
            answer: None,
        }
    }

    // parity: components/question-layout.ts:433-441 (column bounds from
    // measured parts: floor 23rem, 70ch max, chrome 28) — spec 06 §adaptive.
    #[test]
    fn measure_bounds_from_fixture_strings() {
        // Short words: floors stand; max = ceil(630 + 28) = 658.
        let t = texts("What is 2 + 2?", &["3", "4"], true);
        let m = build_measure(&t, &dims(), &fake_width);
        let cols = m.columns.as_ref().expect("options present");
        assert_eq!(
            (
                cols.question.min,
                cols.question.preferred_min,
                cols.question.max
            ),
            (368.0, 368.0, 658.0)
        );
        assert_eq!(
            (cols.answer.min, cols.answer.preferred_min, cols.answer.max),
            (368.0, 368.0, 658.0)
        );
        // Short question vs taller answer (2 option rows + IDK +
        // confidence) at the default width: not triggered.
        assert!(!cols.triggered);
        // Untriggered curves are never needed (TS :544-545).
        assert_eq!(cols.question.widths, vec![368.0]);
        assert_eq!(cols.question.heights, vec![0.0]);

        // A 50-char unbreakable question word (50 × 10 = 500 + 28 chrome)
        // raises the question hard floor past 23rem.
        let long_word = "x".repeat(50);
        let t2 = texts(&long_word, &["3", "4"], true);
        let m2 = build_measure(&t2, &dims(), &fake_width);
        let cols2 = m2.columns.as_ref().expect("options present");
        assert_eq!(cols2.question.min, 528.0);
        assert_eq!(cols2.question.max, 658.0);
        // Stacked need also carries it (+ 32 stacked padding).
        assert_eq!(m2.stacked_need, 702.0f64.max(500.0 + STACKED_PAD_X));
    }

    // parity: components/question-layout.ts:66-70,538-539 (trigger at the
    // default stacked width) via the lh-core trigger law.
    #[test]
    fn trigger_boundary_long_question_short_options() {
        // 120 words ≈ 10 lines at fake widths (≈261px) vs the answer's
        // ≈167px (2 option rows + IDK row + confidence): clear of the
        // trigger law question_h + 1 >= answer_h (lh-core
        // `two_column_triggered`, question-layout.ts:68-70).
        let long_q = "word ".repeat(120);
        let t = texts(&long_q, &["yes", "no"], true);
        let m = build_measure(&t, &dims(), &fake_width);
        let cols = m.columns.as_ref().expect("options present");
        assert!(cols.triggered, "tall question triggers columns");
        assert!(cols.question.widths.len() > 1, "triggered curves measured");
        // Heights never grow as a column widens.
        for w in cols.question.heights.windows(2) {
            assert!(w[0] >= w[1], "question heights monotone");
        }
        for w in cols.answer.heights.windows(2) {
            assert!(w[0] >= w[1], "answer heights monotone");
        }
    }

    // parity: components/question-layout.ts:552-562 (solveMeasured over
    // the measure) — wide budget goes columns, floors that cannot fit
    // fall back stacked.
    #[test]
    fn measured_decision_columns_wide_stacked_narrow() {
        // Same triggered fixture as above (120 words; see trigger law).
        let long_q = "word ".repeat(120);
        let t = texts(&long_q, &["yes", "no"], true);
        let m = build_measure(&t, &dims(), &fake_width);
        match solve_measured_opt(true, &m, 1400.0, 702.0) {
            Some(QuestionLayout::Columns {
                question,
                answer,
                width,
                ..
            }) => {
                assert!(question >= 368.0 && answer >= 368.0);
                assert_eq!(width, question + answer);
                assert!(width <= 1400.0);
            }
            other => panic!("expected columns at wide budget, got {other:?}"),
        }
        // 368 + 368 > 700: knockout to stacked at the default width.
        assert_eq!(
            solve_measured_opt(true, &m, 700.0, 702.0),
            Some(QuestionLayout::Stacked {
                width: 702.0,
                binding: true
            })
        );
        // No-options questions never carry columns.
        let free = texts("Explain gravity.", &[], false);
        let mf = build_measure(&free, &dims(), &fake_width);
        assert!(mf.columns.is_none());
        assert!(matches!(
            solve_measured_opt(true, &mf, 1400.0, 702.0),
            Some(QuestionLayout::Stacked { .. })
        ));
    }

    // parity: components/question-layout.ts:601-610 (fingerprint join;
    // only the join is pure in lh-core, the GPUI counts are proxies here).
    #[test]
    fn fingerprint_stable_and_content_sensitive() {
        let a = qv("What is 2 + 2?", &["3", "4"]);
        let same = qv("What is 2 + 2?", &["3", "4"]);
        // The fingerprint is count-based (lh-core join of question-layout
        // .ts:601-610 counts): same-length edits bust neither TS's nor
        // this stand-in's fingerprint, so edits here change lengths.
        let edited_q = qv("What is 22 + 2?", &["3", "4"]);
        let edited_opt = qv("What is 2 + 2?", &["3", "44"]);
        assert_eq!(question_fingerprint(&a), question_fingerprint(&same));
        assert_ne!(question_fingerprint(&a), question_fingerprint(&edited_q));
        assert_ne!(question_fingerprint(&a), question_fingerprint(&edited_opt));
        // The join shape is TS's: q|rich|optlen|epoch.
        assert_eq!(question_fingerprint(&a).split('|').count(), 4);
    }

    // parity: components/use-question-layout.ts:54-61,118,129 (cache key
    // + reuse only for the same fingerprint; 256-entry eviction).
    #[test]
    fn cache_hit_miss_and_eviction() {
        let mut cache = QgwCache::new();
        let m = QuestionMeasure {
            stacked_need: 702.0,
            columns: None,
        };
        let key = QgwCache::cache_key("chat1/call_1|dock", 702.0, 368.0, "|16|0|");
        assert!(cache.get(&key, "fp").is_none());
        cache.put(key.clone(), "fp".to_string(), m.clone());
        assert_eq!(
            cache.get(&key, "fp"),
            Some(m.clone()),
            "same fingerprint hits"
        );
        assert_eq!(cache.get(&key, "other"), None, "changed content misses");
        let other_font = QgwCache::cache_key("chat1/call_1|dock", 702.0, 368.0, "|18|0|");
        assert_eq!(
            cache.get(&other_font, "fp"),
            None,
            "font key separates entries"
        );

        // Oldest evicted past the cap.
        let mut cache = QgwCache::new();
        for i in 0..=QGW_CACHE_MAX {
            cache.put(
                format!("k{i}"),
                "fp".to_string(),
                QuestionMeasure {
                    stacked_need: i as f64,
                    columns: None,
                },
            );
        }
        assert_eq!(cache.len(), QGW_CACHE_MAX);
        assert!(cache.get("k0", "fp").is_none(), "oldest evicted");
        assert!(cache.get(&format!("k{QGW_CACHE_MAX}"), "fp").is_some());
    }

    // parity: components/chat.tsx:2690,2698-2702,2704-2707 +
    // components/use-question-layout.ts:92-93,113-117 — enabled folding
    // and the solved-width pass-through into dock_width_px.
    #[test]
    fn enabled_folding_and_dock_width_pass_through() {
        assert!(qgw_enabled(true, true, false, 1200.0, true));
        assert!(
            !qgw_enabled(false, true, false, 1200.0, true),
            "adaptive off"
        );
        assert!(!qgw_enabled(true, false, false, 1200.0, true), "folded");
        assert!(
            !qgw_enabled(true, true, true, 1200.0, true),
            "reveal pending"
        );
        assert!(
            !qgw_enabled(true, true, false, 0.0, true),
            "block unmeasured"
        );
        assert!(
            !qgw_enabled(true, true, false, 1200.0, false),
            "no live card"
        );

        let columns = QuestionLayout::Columns {
            question: 600.0,
            answer: 368.0,
            width: 968.0,
            height: 480.0,
            binding: false,
        };
        let solved = Some(&columns);
        // Enabled pass-through: 968 + 34 chrome = 1002 (chat.tsx:2704-2707).
        assert_eq!(
            dock_width_px(
                true,
                true,
                false,
                solved_dock_width_input(solved),
                1200.0,
                16.0
            ),
            1002.0
        );
        // Any gate closed collapses to the 46rem container.
        assert_eq!(
            dock_width_px(
                false,
                true,
                false,
                solved_dock_width_input(solved),
                1200.0,
                16.0
            ),
            736.0
        );
        assert_eq!(
            dock_width_px(
                true,
                false,
                false,
                solved_dock_width_input(solved),
                1200.0,
                16.0
            ),
            736.0
        );
        assert_eq!(
            dock_width_px(
                true,
                true,
                true,
                solved_dock_width_input(solved),
                1200.0,
                16.0
            ),
            736.0
        );
        assert_eq!(
            dock_width_px(
                true,
                true,
                false,
                solved_dock_width_input(None),
                1200.0,
                16.0
            ),
            736.0
        );
        // Disabled solve is null before the dock law ever sees it.
        let m = QuestionMeasure {
            stacked_need: 702.0,
            columns: None,
        };
        assert_eq!(
            solve_measured_opt(
                qgw_enabled(false, true, false, 1200.0, true),
                &m,
                1400.0,
                702.0
            ),
            None
        );
    }
}
