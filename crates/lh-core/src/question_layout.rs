//! Adaptive question layout solver (pure). TS:
//! `components/question-layout.ts` (666 lines) solver + height-curve
//! sections; spec 06 "Adaptive layout" (spec/06-ui-design.md:1082).
//!
//! The solver is pure: column heights arrive through a callback
//! (TS `ColumnSpec.height`, question-layout.ts:40) because in the app
//! each evaluation is a real off-screen layout of the probe. This port
//! keeps that seam — GPUI (Batch C5) supplies measured heights, this
//! module supplies the decisions. DOM probing, CSS class strings and
//! font loading stay GPUI-side.
//!
//! Units are px throughout, exactly as TS measures them. The rem/ch
//! constants enter as already-measured px: `question_card_geometry`
//! converts the rem geometry (46rem container, 23rem floor), and the
//! 70ch useful maximum enters a [`ColumnSpec`] as the caller's measured
//! `ch_px` via [`column_bounds`] (TS measures a 70ch box in the probe,
//! question-layout.ts:271,340-343,414,439).
//!
//! The hook layer above the solver is modelled by
//! [`solve_question_layout_opt`]/[`solve_measured_opt`]: TS's
//! `useQuestionLayout` returns `null` (stacked at the default width,
//! no adaptive widening) when its request is `null` — adaptation off,
//! a non-native/unknown card, or an unmeasured block
//! (`components/use-question-layout.ts:77-78,92-93,113-117`;
//! `components/chat.tsx:2695-2703`) — or when no live card is present
//! yet (`use-question-layout.ts:116-117`). The caller folds both into
//! the explicit `enabled` flag; this module reads no settings. The
//! hook's not-yet-settled deferral (`use-question-layout.ts:133-143`,
//! which retains the previous layout rather than deciding) is a
//! caller/probe-readiness gate, not a solver decision, so it is not
//! modelled here. [`question_content_fingerprint`] is likewise only
//! the pure join of TS's fingerprint: the DOM counts and font epoch
//! it joins (`components/question-layout.ts:601-610`) are read by the
//! future GPUI probe and passed in as numbers.

use std::cell::RefCell;
use std::collections::HashMap;

/// Width search granularity (px). TS: `WIDTH_STEP` in
/// `components/question-layout.ts:56`.
pub const WIDTH_STEP: f64 = 16.0;

/// Heights within this many px count as equal (sub-pixel rounding).
/// TS: `HEIGHT_TOLERANCE` in `components/question-layout.ts:54`
/// (unexported there; exported here for the GPUI probe).
pub const HEIGHT_TOLERANCE: f64 = 1.0;

/// The `ch` count of the useful-maximum measure (70ch). TS:
/// `MEASURE_CH` in `components/question-layout.ts:271` (unexported
/// there; the GPUI probe measures this box in the reading font).
pub const MEASURE_CH: f64 = 70.0;

/// The dock container width in rem. TS: `46 * rem` in
/// `questionCardGeometry` (`components/question-layout.ts:202-205`).
pub const DOCK_WIDTH_REM: f64 = 46.0;

/// One column's measured constraints (px, padding and borders
/// included). TS: `ColumnSpec` in
/// `components/question-layout.ts:32-45`. `height` is the callback
/// seam (see module docs); `widths`, when present, restricts the
/// solver to those measured widths.
#[derive(Debug, Clone)]
pub struct ColumnSpec<F> {
    /// Hard floor: max(23rem, widest unbreakable content).
    pub min: f64,
    /// Preferred floor: also covers diagram/image natural width.
    pub preferred_min: f64,
    /// Useful maximum: max(70ch, unbreakable, media natural) incl. padding.
    pub max: f64,
    /// The widths whose heights were measured (ascending, from `min`,
    /// with `preferredMin` and `max`).
    pub widths: Option<Vec<f64>>,
    /// Column height at a width (px).
    pub height: F,
}

/// The two-column inputs. TS: the `columns` field of `LayoutInput`
/// (`components/question-layout.ts:158`).
#[derive(Debug, Clone)]
pub struct ColumnsInput<Q, A> {
    /// Present only for questions with options; the trigger is the
    /// question part at least as tall as the answer part, both at the
    /// default stacked width (see [`two_column_triggered`]).
    pub triggered: bool,
    pub question: ColumnSpec<Q>,
    pub answer: ColumnSpec<A>,
}

/// Solver input. TS: `LayoutInput` in
/// `components/question-layout.ts:150-159`.
#[derive(Debug, Clone)]
pub struct LayoutInput<Q, A> {
    /// Maximum card inner width (px): the transcript width less chrome.
    pub available: f64,
    /// The default card inner width (46rem container less chrome).
    pub base: f64,
    /// Widest unbreakable content in the stacked layout (px, card inner).
    pub stacked_need: f64,
    /// Present only for questions with options.
    pub columns: Option<ColumnsInput<Q, A>>,
}

/// A solved layout. TS: `QuestionLayout` in
/// `components/question-layout.ts:49-51`. `binding`: the available
/// width limited the result (a wider budget could change it).
#[derive(Debug, Clone, PartialEq)]
pub enum QuestionLayout {
    Stacked {
        width: f64,
        binding: bool,
    },
    Columns {
        question: f64,
        answer: f64,
        width: f64,
        height: f64,
        binding: bool,
    },
}

/// A solved column pair before the layout union wraps it. TS: the
/// return of `solveWithFloors`/`solveColumns`
/// (`components/question-layout.ts:131,143`).
#[derive(Debug, Clone, PartialEq)]
pub struct SolvedColumns {
    pub question: f64,
    pub answer: f64,
    pub height: f64,
    pub binding: bool,
}

/// The stacked card width: never below the default, widened to fit
/// unbreakable content, never beyond the available width (unless the
/// available width is itself below the default — the container's own
/// w-full shrink handles narrow windows).
/// TS: `stackedWidth` in `components/question-layout.ts:62-64`.
pub fn stacked_width(base: f64, need: f64, available: f64) -> f64 {
    base.max((base.max(need)).min(available))
}

/// Two-column trigger: question part at least as tall as the answer
/// part, both measured at the default stacked width (1px tolerance).
/// TS: `twoColumnTriggered` in `components/question-layout.ts:68-70`.
pub fn two_column_triggered(question_height: f64, answer_height: f64) -> bool {
    question_height + HEIGHT_TOLERANCE >= answer_height
}

/// Ascending widths from min to max at `step`, max included.
/// TS: `widthGrid` in `components/question-layout.ts:73-80` (its
/// default step is [`WIDTH_STEP`]). A non-positive step would not
/// terminate in TS; here it falls back to [`WIDTH_STEP`].
pub fn width_grid(min: f64, max: f64, step: f64) -> Vec<f64> {
    let step = if step > 0.0 { step } else { WIDTH_STEP };
    let lo = min.ceil();
    let hi = lo.max(max.floor());
    let mut out = Vec::new();
    let mut w = lo;
    while w < hi {
        out.push(w);
        w += step;
    }
    out.push(hi);
    out
}

/// First index in [lo, hi] (hi inclusive) where pred holds (pred
/// monotone false→true); hi + 1 if none.
/// TS: `firstTrue` in `components/question-layout.ts:83-92`.
fn first_true<F: FnMut(usize) -> bool>(lo: usize, hi: usize, mut pred: F) -> usize {
    let mut a = lo;
    let mut b = hi + 1;
    while a < b {
        let mid = (a + b) / 2;
        if pred(mid) {
            b = mid;
        } else {
            a = mid + 1;
        }
    }
    a
}

/// Column heights never grow when a column widens (wrapping only
/// loosens), so the search is binary rather than exhaustive: each
/// height evaluation is a real layout of the probe, and resizes must
/// stay cheap. Heights are memoized per grid index, as in TS
/// (`qMemo`/`aMemo`, question-layout.ts:108-111).
/// TS: `solveWithFloors` in `components/question-layout.ts:99-132`.
fn solve_with_floors<Q: Fn(f64) -> f64, A: Fn(f64) -> f64>(
    q: &ColumnSpec<Q>,
    a: &ColumnSpec<A>,
    q_min: f64,
    a_min: f64,
    available: f64,
    step: f64,
) -> Option<SolvedColumns> {
    if q_min + a_min > available + 0.5 {
        return None;
    }
    let q_max = q_min.max((q.max.max(q_min)).min(available - a_min));
    let a_max = a_min.max((a.max.max(a_min)).min(available - q_min));
    let grid = |widths: &Option<Vec<f64>>, lo: f64, hi: f64| -> Vec<f64> {
        match widths {
            Some(ws) => ws
                .iter()
                .copied()
                .filter(|w| *w >= lo - 0.5 && *w <= hi + 0.5)
                .collect(),
            None => width_grid(lo, hi, step),
        }
    };
    let qs = grid(&q.widths, q_min, q_max);
    let a_s = grid(&a.widths, a_min, a_max);
    if qs.is_empty() || a_s.is_empty() {
        return None;
    }
    let q_memo: RefCell<HashMap<usize, f64>> = RefCell::new(HashMap::new());
    let a_memo: RefCell<HashMap<usize, f64>> = RefCell::new(HashMap::new());
    let qh = |i: usize| -> f64 {
        if let Some(h) = q_memo.borrow().get(&i) {
            return *h;
        }
        let h = (q.height)(qs[i]);
        q_memo.borrow_mut().insert(i, h);
        h
    };
    let ah = |j: usize| -> f64 {
        if let Some(h) = a_memo.borrow().get(&j) {
            return *h;
        }
        let h = (a.height)(a_s[j]);
        a_memo.borrow_mut().insert(j, h);
        h
    };
    // The widest answer width the budget leaves beside question width i.
    let a_for = |i: usize| -> i64 {
        first_true(0, a_s.len() - 1, |j| a_s[j] > available - qs[i] + 0.5) as i64 - 1
    };
    // Question widths that leave room for at least the answer floor.
    let i_last = first_true(0, qs.len() - 1, |i| a_for(i) < 0) as i64 - 1;
    if i_last < 0 {
        return None;
    }
    // 1. The lowest card height: the question side shrinks as it widens,
    // the answer side (given the remaining budget) grows — the optimum
    // is at their crossing, or the neighbour just before it.
    let cost = |i: usize| -> f64 { qh(i).max(ah(a_for(i) as usize)) };
    let cross = first_true(0, i_last as usize, |i| qh(i) <= ah(a_for(i) as usize)) as i64;
    let mut best = f64::INFINITY;
    for i in [cross - 1, cross] {
        if i >= 0 && i <= i_last {
            best = best.min(cost(i as usize));
        }
    }
    // 2. Narrow each column as far as it can go while fitting that height.
    // The optimal pair already satisfies both, so the narrowest qualifying
    // widths are no wider than it and still fit the budget.
    let qi = first_true(0, qs.len() - 1, |i| qh(i) <= best + HEIGHT_TOLERANCE);
    let aj = first_true(0, a_s.len() - 1, |j| ah(j) <= best + HEIGHT_TOLERANCE);
    // TS indexes qs[qi]/as[aj] unconditionally (its comment above proves
    // them in range); out of range here degrades to no-fit, not a panic.
    let (question, answer) = (qs.get(qi)?, a_s.get(aj)?);
    // Unbound: both columns reached their useful maximum within the budget.
    let binding = q.max.max(q_min) + a.max.max(a_min) > available + 0.5;
    Some(SolvedColumns {
        question: *question,
        answer: *answer,
        height: best,
        binding,
    })
}

/// Two-column widths, or None when the columns cannot fit side by
/// side. Preferred floors (media at natural width) first. A question
/// diagram that cannot keep its natural width beside the answer
/// column takes all the remaining width (answer at its minimum).
/// Hard floors last.
/// TS: `solveColumns` in `components/question-layout.ts:138-148`
/// (its default step is [`WIDTH_STEP`]).
pub fn solve_columns<Q: Fn(f64) -> f64, A: Fn(f64) -> f64>(
    q: &ColumnSpec<Q>,
    a: &ColumnSpec<A>,
    available: f64,
    step: f64,
) -> Option<SolvedColumns> {
    if let Some(preferred) =
        solve_with_floors(q, a, q.preferred_min, a.preferred_min, available, step)
    {
        return Some(preferred);
    }
    let rest = (available - a.min).floor();
    if q.preferred_min > q.min && q.preferred_min > rest && rest >= q.min {
        return Some(SolvedColumns {
            question: rest,
            answer: a.min,
            height: ((q.height)(rest)).max((a.height)(a.min)),
            binding: true,
        });
    }
    // Media below its natural width: a wider budget would change the result.
    solve_with_floors(q, a, q.min, a.min, available, step).map(|hard| SolvedColumns {
        binding: true,
        ..hard
    })
}

/// Decide the layout for a budget. TS: `solveQuestionLayout` in
/// `components/question-layout.ts:161-169` (its default step is
/// [`WIDTH_STEP`]).
pub fn solve_question_layout<Q: Fn(f64) -> f64, A: Fn(f64) -> f64>(
    input: &LayoutInput<Q, A>,
    step: f64,
) -> QuestionLayout {
    if let Some(columns) = &input.columns {
        if columns.triggered {
            if let Some(solved) =
                solve_columns(&columns.question, &columns.answer, input.available, step)
            {
                return QuestionLayout::Columns {
                    width: solved.question + solved.answer,
                    question: solved.question,
                    answer: solved.answer,
                    height: solved.height,
                    binding: solved.binding,
                };
            }
        }
    }
    // Triggered columns that did not fit could fit in a wider budget.
    let binding = input.columns.as_ref().is_some_and(|c| c.triggered)
        || input.base.max(input.stacked_need) > input.available + 0.5;
    QuestionLayout::Stacked {
        width: stacked_width(input.base, input.stacked_need, input.available),
        binding,
    }
}

/// Whether two layouts are the same for layout purposes (binding and
/// height ignored, exactly as TS). TS: `sameLayout` in
/// `components/use-question-layout.ts:45-49`.
pub fn same_layout(a: Option<&QuestionLayout>, b: Option<&QuestionLayout>) -> bool {
    match (a, b) {
        (None, None) => true,
        (None, Some(_)) | (Some(_), None) => false,
        (
            Some(QuestionLayout::Stacked { width: w1, .. }),
            Some(QuestionLayout::Stacked { width: w2, .. }),
        ) => w1 == w2,
        (
            Some(QuestionLayout::Columns {
                question: q1,
                answer: a1,
                ..
            }),
            Some(QuestionLayout::Columns {
                question: q2,
                answer: a2,
                ..
            }),
        ) => q1 == q2 && a1 == a2,
        _ => false,
    }
}

/// The question card's geometry at a root font size (px): the dock
/// container's width (46rem), its horizontal chrome (px-4 padding +
/// the shell's 1px borders), the card's default inner width (the
/// container less that) and the column floor (owner: half the
/// default card, 23rem).
/// TS: `questionCardGeometry` in `components/question-layout.ts:202-205`
/// (its default rem is 16).
#[derive(Debug, Clone, PartialEq)]
pub struct QuestionCardGeometry {
    pub container: f64,
    pub chrome: f64,
    pub base: f64,
    pub floor: f64,
}

pub fn question_card_geometry(rem: f64) -> QuestionCardGeometry {
    let chrome = 2.0 * rem + 2.0;
    let container = DOCK_WIDTH_REM * rem;
    QuestionCardGeometry {
        container,
        chrome,
        base: container - chrome,
        floor: 23.0 * rem,
    }
}

/// The widest the dock container may grow (px): the Transcript width
/// setting (rem; None = Full) or, at Full, the bottom block less 1rem.
/// TS: `dockContainerMax` in `components/question-layout.ts:211-214`.
pub fn dock_container_max(block_width: f64, rem: f64, transcript_max_width: Option<f64>) -> f64 {
    let cap = transcript_max_width.map_or(f64::INFINITY, |w| w * rem);
    cap.min(block_width - rem)
}

/// The identity the layout measurements depend on besides content and
/// widths: reading font family, prose size, code ligatures and the
/// markdown heading weight, joined exactly as TS joins them.
/// TS: `layoutFontKey` in `components/question-layout.ts:219-226`.
/// (JS prints integral numbers without a fraction — Rust's `f64`
/// Display does the same at these magnitudes.)
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutFontInput<'a> {
    pub font_family: Option<&'a str>,
    pub prose_font_size: f64,
    pub code_ligatures: bool,
    pub heading_weight: Option<f64>,
}

pub fn layout_font_key(input: &LayoutFontInput) -> String {
    format!(
        "{}|{}|{}|{}",
        input.font_family.unwrap_or(""),
        input.prose_font_size,
        if input.code_ligatures { 1 } else { 0 },
        input
            .heading_weight
            .map_or_else(String::new, |w| w.to_string()),
    )
}

/// A column's bounds from its measured parts — the arithmetic of the
/// probe's column builder, without the DOM reads.
/// TS: `probe.column` in `components/question-layout.ts:433-441`:
/// min = max(floor, unbreakable), preferredMin = max(min, media
/// natural width), max = max(preferredMin, ceil(70ch + chrome)).
/// `floor` is 23rem in px (see [`question_card_geometry`]);
/// `ch_px` is the measured [`MEASURE_CH`] box width.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnBounds {
    pub min: f64,
    pub preferred_min: f64,
    pub max: f64,
}

pub fn column_bounds(
    floor: f64,
    unbreakable_w: f64,
    media_natural_w: f64,
    ch_px: f64,
    chrome: f64,
) -> ColumnBounds {
    let min = floor.max(unbreakable_w);
    let preferred_min = min.max(media_natural_w);
    let max = preferred_min.max((ch_px + chrome).ceil());
    ColumnBounds {
        min,
        preferred_min,
        max,
    }
}

/// The narrowest width (≥ start) at which nothing overflows, given
/// the overflow measured at any width. Overflow that does not shrink
/// when widened is not width-dependent; ignore it. Any overflow
/// counts — even under a pixel it shows a scrollbar — and the result
/// carries 1px of slack: scrollWidth/clientWidth are rounded
/// integers, the content's real width is fractional (more so at 2x).
/// TS: `unbreakable` in `components/question-layout.ts:376-383`.
pub fn unbreakable_width<F: Fn(f64) -> f64>(start: f64, overflow_at: F) -> f64 {
    let o1 = overflow_at(start);
    if o1 <= 0.0 {
        return start;
    }
    let w2 = (start + o1).ceil() + 1.0;
    let o2 = overflow_at(w2);
    if o2 <= 0.0 {
        return w2;
    }
    if o2 < o1 {
        (w2 + o2).ceil() + 1.0
    } else {
        start
    }
}

/// One column's content-only measurements: everything but the window.
/// TS: `MeasuredColumn` in `components/question-layout.ts:456-463`.
#[derive(Debug, Clone, PartialEq)]
pub struct MeasuredColumn {
    pub min: f64,
    pub preferred_min: f64,
    pub max: f64,
    /// Heights at min, min + WIDTH_STEP, …, and max (ascending widths).
    pub widths: Vec<f64>,
    pub heights: Vec<f64>,
}

/// The columns part of a [`QuestionMeasure`]. TS: the `columns` field
/// of `QuestionMeasure` (`components/question-layout.ts:474`).
#[derive(Debug, Clone, PartialEq)]
pub struct MeasuredColumns {
    pub triggered: bool,
    pub question: MeasuredColumn,
    pub answer: MeasuredColumn,
}

/// Everything the layout needs that depends only on the question's
/// content and the reading font — never on the window. Measured once
/// per question; a window/transcript width change re-decides from
/// these numbers by arithmetic alone ([`solve_measured`]): no DOM
/// reads, no forced layout. Answered cards re-solve from the same
/// measure (theirs measured on a stand-in of the question card, at
/// the card's own width) — TS `components/answered-card.tsx:49-55,92-94`.
/// TS: `QuestionMeasure` in `components/question-layout.ts:471-475`.
#[derive(Debug, Clone, PartialEq)]
pub struct QuestionMeasure {
    pub stacked_need: f64,
    /// Present only for questions with options.
    pub columns: Option<MeasuredColumns>,
}

/// A column's height curve on its width grid. Height never grows as
/// a column widens, so where the two ends of a stretch agree,
/// everything between agrees too: only the stretches where wrapping
/// changes are split further. A short options column costs two
/// measurements. TS: `heightCurve` in
/// `components/question-layout.ts:485-502`.
pub fn height_curve<F: Fn(f64) -> f64>(widths: &[f64], height: F) -> Vec<f64> {
    fn fill<F: Fn(f64) -> f64>(lo: usize, hi: usize, out: &mut [f64], widths: &[f64], height: &F) {
        if hi - lo < 2 {
            return;
        }
        if (out[lo] - out[hi]).abs() < HEIGHT_TOLERANCE {
            let v = out[lo];
            for slot in out.iter_mut().take(hi).skip(lo + 1) {
                *slot = v;
            }
            return;
        }
        let mid = (lo + hi) / 2;
        out[mid] = height(widths[mid]);
        fill(lo, mid, out, widths, height);
        fill(mid, hi, out, widths, height);
    }

    if widths.is_empty() {
        return Vec::new();
    }
    let mut out = vec![0.0; widths.len()];
    out[0] = height(widths[0]);
    if widths.len() > 1 {
        let last = widths.len() - 1;
        out[last] = height(widths[last]);
        fill(0, last, &mut out, widths, &height);
    }
    out
}

/// The widths a column's curve is measured at: its grid from `min`,
/// plus `preferredMin` (a diagram's natural width) when it falls
/// between. TS: `curveWidths` in
/// `components/question-layout.ts:506-513`.
pub fn curve_widths(min: f64, preferred_min: f64, max: f64) -> Vec<f64> {
    let mut widths = width_grid(min, max, WIDTH_STEP);
    let p = preferred_min.ceil();
    if !widths.contains(&p) && p > widths[0] && p < *widths.last().unwrap_or(&p) {
        let at = widths.iter().position(|w| *w > p).unwrap_or(widths.len());
        widths.insert(at, p);
    }
    widths
}

/// Height at any width from the curve: exact at measured widths;
/// between them, the measured width below (never an underestimate —
/// narrower never wraps less). Only a diagram column given "all the
/// rest" asks between. TS: `curveHeight` in
/// `components/question-layout.ts:518-527`. An empty curve reads 0
/// (TS reads `heights[lo]` unconditionally; measured columns are
/// never empty).
pub fn curve_height(c: &MeasuredColumn, width: f64) -> f64 {
    if c.widths.is_empty() {
        return 0.0;
    }
    let mut lo = 0usize;
    let mut hi = c.widths.len() - 1;
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if c.widths[mid] <= width + 0.5 {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    c.heights.get(lo).copied().unwrap_or(0.0)
}

/// The [`ColumnSpec`] a measured column decides from: its measured
/// widths, heights read off the curve. TS: the `spec` adapter in
/// `solveMeasured` (`components/question-layout.ts:553-555`).
pub fn measured_column_spec(c: &MeasuredColumn) -> ColumnSpec<impl Fn(f64) -> f64> {
    let owned = c.clone();
    ColumnSpec {
        min: c.min,
        preferred_min: c.preferred_min,
        max: c.max,
        widths: Some(c.widths.clone()),
        height: move |w| curve_height(&owned, w),
    }
}

/// Decide the layout for a budget from the measured numbers alone.
/// TS: `solveMeasured` in `components/question-layout.ts:552-562`.
pub fn solve_measured(m: &QuestionMeasure, available: f64, base: f64) -> QuestionLayout {
    let columns = m.columns.as_ref().map(|c| ColumnsInput {
        triggered: c.triggered,
        question: measured_column_spec(&c.question),
        answer: measured_column_spec(&c.answer),
    });
    solve_question_layout(
        &LayoutInput {
            available,
            base,
            stacked_need: m.stacked_need,
            columns,
        },
        WIDTH_STEP,
    )
}

/// A solved layout's total card inner width (px): the stacked width,
/// or question + answer for columns — TS sets `width:
/// solved.question + solved.answer` on the columns branch
/// (`components/question-layout.ts:164`). This is the value the dock
/// law consumes as `solved_layout_width` (`crate::dock_state::dock_width_px`,
/// TS `adaptedW` at `components/chat.tsx:2690-2707`).
pub fn layout_width(layout: &QuestionLayout) -> f64 {
    match layout {
        QuestionLayout::Stacked { width, .. } => *width,
        QuestionLayout::Columns { width, .. } => *width,
    }
}

/// The hook-level solve: `None` when adaptation is not active for this
/// card (the caller passes `enabled = request.is_some() &&
/// live_card_present`, folding TS's null-request and no-live-card
/// conditions — see the module docs), else the pure solver's decision.
/// Knockout inside the solver (columns cannot fit) is NOT `None`: it
/// falls back to stacked, exactly as TS `solveQuestionLayout` does
/// (`components/question-layout.ts:161-169`).
/// TS: `useQuestionLayout`'s null return
/// (`components/use-question-layout.ts:92-93,113-117`).
pub fn solve_question_layout_opt<Q: Fn(f64) -> f64, A: Fn(f64) -> f64>(
    enabled: bool,
    input: &LayoutInput<Q, A>,
    step: f64,
) -> Option<QuestionLayout> {
    if enabled {
        Some(solve_question_layout(input, step))
    } else {
        None
    }
}

/// The measured-numbers form of [`solve_question_layout_opt`]: `None`
/// when not enabled (see its docs), else [`solve_measured`]. TS: the
/// DECIDE branch of `useQuestionLayout`
/// (`components/use-question-layout.ts:129-132`) over the null/active
/// gate at `:92-93,113-117`.
pub fn solve_measured_opt(
    enabled: bool,
    m: &QuestionMeasure,
    available: f64,
    base: f64,
) -> Option<QuestionLayout> {
    if enabled {
        Some(solve_measured(m, available, base))
    } else {
        None
    }
}

/// The numeric inputs of TS's content fingerprint, as counted by the
/// (GPUI-side) probe: descendant element count of the question part,
/// rich elements (`.katex, svg, img, code, table`) in the options
/// excluding draft fields, option text length excluding typing
/// fields, and the loaded-fonts epoch.
/// TS: `questionContentFingerprint`
/// (`components/question-layout.ts:601-610`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContentFingerprintInput {
    pub question_elements: usize,
    pub rich_elements: usize,
    pub option_text_len: usize,
    pub font_epoch: u64,
}

/// The content fingerprint string: the four counts joined exactly as
/// TS joins them. Only the join is pure; counting elements/text and
/// the font epoch are DOM/font-set reads the caller supplies.
/// TS: `questionContentFingerprint`
/// (`components/question-layout.ts:601-610`).
pub fn question_content_fingerprint(input: &ContentFingerprintInput) -> String {
    format!(
        "{}|{}|{}|{}",
        input.question_elements, input.rich_elements, input.option_text_len, input.font_epoch
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    type BoxedSpec = ColumnSpec<Box<dyn Fn(f64) -> f64>>;

    /// TS `textColumn` (tests/question-layout.test.ts:17-24): a fixed
    /// amount of "area" wrapped at the width, line height 24.
    fn text_column(area: f64, min: f64, preferred_min: f64, max: f64) -> BoxedSpec {
        ColumnSpec {
            min,
            preferred_min,
            max,
            widths: None,
            height: Box::new(move |w: f64| (area / w / 24.0).ceil() * 24.0),
        }
    }

    fn flat_column(height: f64) -> BoxedSpec {
        ColumnSpec {
            min: 368.0,
            preferred_min: 368.0,
            max: 600.0,
            widths: None,
            height: Box::new(move |_| height),
        }
    }

    // parity: learnharness/tests/question-layout.test.ts:26-34
    #[test]
    fn stacked_width_cases() {
        assert_eq!(stacked_width(702.0, 0.0, 1800.0), 702.0);
        assert_eq!(stacked_width(702.0, 900.0, 1800.0), 900.0);
        assert_eq!(stacked_width(702.0, 2400.0, 1800.0), 1800.0);
        // A narrow window: the container's own w-full shrink handles it.
        assert_eq!(stacked_width(702.0, 900.0, 500.0), 702.0);
    }

    // parity: learnharness/tests/question-layout.test.ts:36-43
    #[test]
    fn two_column_trigger_cases() {
        assert!(two_column_triggered(300.0, 200.0));
        assert!(two_column_triggered(200.0, 200.0));
        assert!(two_column_triggered(199.5, 200.0));
        assert!(!two_column_triggered(150.0, 200.0));
    }

    // parity: learnharness/tests/question-layout.test.ts:45-51
    #[test]
    fn width_grid_cases() {
        assert_eq!(
            width_grid(368.0, 390.0, 8.0),
            vec![368.0, 376.0, 384.0, 390.0]
        );
        assert_eq!(width_grid(400.0, 400.0, 8.0), vec![400.0]);
        assert_eq!(width_grid(400.0, 300.0, 8.0), vec![400.0]);
    }

    // parity: learnharness/tests/question-layout.test.ts:54-65
    #[test]
    fn lowest_height_then_narrow() {
        let answer = flat_column(120.0);
        let question = text_column(600.0 * 24.0 * 20.0, 368.0, 368.0, 600.0);
        let solved = solve_columns(&question, &answer, 1400.0, WIDTH_STEP).unwrap();
        // The question takes its useful maximum (lowest height); the
        // answer side stays at its floor because widening it cannot
        // lower the card.
        assert_eq!(solved.question, 600.0);
        assert_eq!(solved.answer, 368.0);
        assert_eq!(solved.height, 480.0);
    }

    // parity: learnharness/tests/question-layout.test.ts:67-76
    #[test]
    fn narrows_question_when_answers_taller() {
        let answer = flat_column(400.0);
        let question = text_column(600.0 * 24.0 * 10.0, 368.0, 368.0, 600.0);
        let solved = solve_columns(&question, &answer, 1400.0, WIDTH_STEP).unwrap();
        assert_eq!(solved.height, 400.0);
        // Narrowest question width still within 400px: 16 lines.
        assert!((question.height)(solved.question) <= 400.0);
        assert!(
            (question.height)(solved.question - WIDTH_STEP) > 400.0 || solved.question == 368.0
        );
        assert_eq!(solved.answer, 368.0);
    }

    // parity: learnharness/tests/question-layout.test.ts:78-83
    #[test]
    fn evaluates_few_widths() {
        let calls = Rc::new(Cell::new(0usize));
        let counted = |area: f64| {
            let calls = Rc::clone(&calls);
            ColumnSpec {
                min: 368.0,
                preferred_min: 368.0,
                max: 600.0,
                widths: None,
                height: Box::new(move |w: f64| {
                    calls.set(calls.get() + 1);
                    (area / w / 24.0).ceil() * 24.0
                }) as Box<dyn Fn(f64) -> f64>,
            }
        };
        solve_columns(
            &counted(600.0 * 24.0 * 20.0),
            &counted(368.0 * 24.0 * 6.0),
            1100.0,
            WIDTH_STEP,
        );
        assert!(calls.get() <= 24, "{} height evaluations", calls.get());
    }

    // parity: learnharness/tests/question-layout.test.ts:85-91
    #[test]
    fn respects_budget_and_refuses_at_floors() {
        let a = text_column(100_000.0, 368.0, 368.0, 600.0);
        let q = text_column(500_000.0, 368.0, 368.0, 600.0);
        let solved = solve_columns(&q, &a, 800.0, WIDTH_STEP).unwrap();
        assert!(solved.question + solved.answer <= 800.0);
        assert_eq!(solve_columns(&q, &a, 700.0, WIDTH_STEP), None);
    }

    // parity: learnharness/tests/question-layout.test.ts:93-99
    #[test]
    fn unbreakable_raises_floor() {
        let q = text_column(400_000.0, 700.0, 700.0, 700.0);
        let a = text_column(50_000.0, 368.0, 368.0, 600.0);
        assert_eq!(
            solve_columns(&q, &a, 1000.0, WIDTH_STEP),
            None,
            "700 + 368 > 1000"
        );
        let solved = solve_columns(&q, &a, 1100.0, WIDTH_STEP).unwrap();
        assert_eq!(solved.question, 700.0);
    }

    // parity: learnharness/tests/question-layout.test.ts:101-105
    #[test]
    fn diagram_keeps_natural_width_when_it_fits() {
        let q = text_column(300_000.0, 368.0, 900.0, 900.0);
        let a = text_column(40_000.0, 368.0, 368.0, 600.0);
        assert!(solve_columns(&q, &a, 1400.0, WIDTH_STEP).unwrap().question >= 900.0);
    }

    // parity: learnharness/tests/question-layout.test.ts:107-122
    #[test]
    fn diagram_without_room_takes_all_the_rest() {
        // A wide diagram: taller when wider, so the lowest height
        // alone would shrink it.
        let q = ColumnSpec {
            min: 368.0,
            preferred_min: 1090.0,
            max: 1090.0,
            widths: None,
            height: Box::new(|w| 200.0 + w * 0.2) as Box<dyn Fn(f64) -> f64>,
        };
        let a = text_column(40_000.0, 368.0, 368.0, 600.0);
        let tight = solve_columns(&q, &a, 1262.0, WIDTH_STEP).unwrap();
        assert_eq!(
            (tight.question, tight.answer, tight.binding),
            (1262.0 - 368.0, 368.0, true)
        );
        assert_eq!(tight.height, ((q.height)(894.0)).max((a.height)(368.0)));
        // The answer's own unbreakable minimum is kept.
        let wide_answer = text_column(40_000.0, 420.0, 420.0, 600.0);
        assert_eq!(
            solve_columns(&q, &wide_answer, 1262.0, WIDTH_STEP)
                .unwrap()
                .question,
            1262.0 - 420.0
        );
        // No room even for the question's hard floor beside the answer.
        assert_eq!(solve_columns(&q, &a, 700.0, WIDTH_STEP), None);
    }

    // parity: learnharness/tests/question-layout.test.ts:129-143
    #[test]
    fn question_layout_cases() {
        let answer = flat_column(120.0);
        let question = text_column(600.0 * 24.0 * 20.0, 368.0, 368.0, 600.0);
        // Text-answer questions (no columns input) stay stacked.
        assert_eq!(
            solve_question_layout(
                &LayoutInput {
                    available: 1400.0,
                    base: 702.0,
                    stacked_need: 0.0,
                    columns: None::<ColumnsInput<Box<dyn Fn(f64) -> f64>, Box<dyn Fn(f64) -> f64>>>,
                },
                WIDTH_STEP,
            ),
            QuestionLayout::Stacked {
                width: 702.0,
                binding: false
            }
        );
        // An untriggered question stays stacked.
        let untriggered = solve_question_layout(
            &LayoutInput {
                available: 1400.0,
                base: 702.0,
                stacked_need: 0.0,
                columns: Some(ColumnsInput {
                    triggered: false,
                    question: text_column(600.0 * 24.0 * 20.0, 368.0, 368.0, 600.0),
                    answer: flat_column(120.0),
                }),
            },
            WIDTH_STEP,
        );
        assert!(matches!(untriggered, QuestionLayout::Stacked { .. }));
        // A triggered one that fits goes to columns (600 + 368).
        let layout = solve_question_layout(
            &LayoutInput {
                available: 1400.0,
                base: 702.0,
                stacked_need: 0.0,
                columns: Some(ColumnsInput {
                    triggered: true,
                    question,
                    answer,
                }),
            },
            WIDTH_STEP,
        );
        match &layout {
            QuestionLayout::Columns { width, .. } => assert_eq!(*width, 968.0),
            other => panic!("expected columns, got {other:?}"),
        }
        // A triggered question that cannot fit falls back to stacked.
        let layout = solve_question_layout(
            &LayoutInput {
                available: 720.0,
                base: 702.0,
                stacked_need: 710.0,
                columns: Some(ColumnsInput {
                    triggered: true,
                    question: text_column(600.0 * 24.0 * 20.0, 368.0, 368.0, 600.0),
                    answer: flat_column(120.0),
                }),
            },
            WIDTH_STEP,
        );
        assert_eq!(
            layout,
            QuestionLayout::Stacked {
                width: 710.0,
                binding: true
            }
        );
    }

    // parity: learnharness/tests/question-layout.test.ts:150-157
    #[test]
    fn binding_marks_budget_limits() {
        let cols = |triggered: bool| {
            Some(ColumnsInput {
                triggered,
                question: text_column(600.0 * 24.0 * 20.0, 368.0, 368.0, 600.0),
                answer: flat_column(120.0),
            })
        };
        let binding_of = |l: &QuestionLayout| match l {
            QuestionLayout::Stacked { binding, .. } => *binding,
            QuestionLayout::Columns { binding, .. } => *binding,
        };
        let free = solve_question_layout(
            &LayoutInput {
                available: 1400.0,
                base: 702.0,
                stacked_need: 0.0,
                columns: cols(true),
            },
            WIDTH_STEP,
        );
        assert!(!binding_of(&free), "600 + 600 fit in 1400");
        let tight = solve_question_layout(
            &LayoutInput {
                available: 1000.0,
                base: 702.0,
                stacked_need: 0.0,
                columns: cols(true),
            },
            WIDTH_STEP,
        );
        assert!(binding_of(&tight));
        for (available, need, expected) in [(1400.0, 900.0, false), (800.0, 900.0, true)] {
            let l = solve_question_layout(
                &LayoutInput {
                    available,
                    base: 702.0,
                    stacked_need: need,
                    columns: None::<ColumnsInput<Box<dyn Fn(f64) -> f64>, Box<dyn Fn(f64) -> f64>>>,
                },
                WIDTH_STEP,
            );
            assert_eq!(binding_of(&l), expected);
        }
    }

    fn curve_of(spec: &BoxedSpec) -> (MeasuredColumn, usize) {
        let calls = Cell::new(0usize);
        let widths = curve_widths(spec.min, spec.preferred_min, spec.max);
        let heights = height_curve(&widths, |w| {
            calls.set(calls.get() + 1);
            (spec.height)(w)
        });
        (
            MeasuredColumn {
                min: spec.min,
                preferred_min: spec.preferred_min,
                max: spec.max,
                widths,
                heights,
            },
            calls.get(),
        )
    }

    // parity: learnharness/tests/question-layout.test.ts:171-176
    #[test]
    fn height_curve_skips_flat_stretches() {
        let question = text_column(600.0 * 24.0 * 20.0, 368.0, 368.0, 700.0);
        let (column, calls) = curve_of(&question);
        for (i, w) in column.widths.iter().enumerate() {
            assert_eq!(column.heights[i], (question.height)(*w), "width {w}");
        }
        assert!(
            calls < column.widths.len(),
            "{calls} of {} measured",
            column.widths.len()
        );
        let (_, flat_calls) = curve_of(&flat_column(120.0));
        assert_eq!(flat_calls, 2, "a flat options column: both ends only");
    }

    // parity: learnharness/tests/question-layout.test.ts:178-183
    #[test]
    fn curve_height_reads_measured_width_below() {
        let question = text_column(600.0 * 24.0 * 20.0, 368.0, 368.0, 700.0);
        let (column, _) = curve_of(&question);
        let mut w = column.min;
        while w <= column.max {
            assert!(
                curve_height(&column, w) >= (question.height)(w),
                "width {w}"
            );
            w += 1.0;
        }
        assert_eq!(
            curve_height(&column, column.max),
            (question.height)(column.max)
        );
        assert_eq!(
            curve_height(&column, column.min + WIDTH_STEP),
            (question.height)(column.min + WIDTH_STEP)
        );
    }

    // parity: learnharness/tests/question-layout.test.ts:185-188
    #[test]
    fn curve_widths_cases() {
        assert_eq!(
            curve_widths(368.0, 500.0, 560.0),
            vec![
                368.0, 384.0, 400.0, 416.0, 432.0, 448.0, 464.0, 480.0, 496.0, 500.0, 512.0, 528.0,
                544.0, 560.0
            ]
        );
        assert_eq!(curve_widths(368.0, 368.0, 400.0), vec![368.0, 384.0, 400.0]);
    }

    // parity: learnharness/tests/question-layout.test.ts:190-210
    #[test]
    fn measured_decides_exactly_as_live() {
        // Realistic questions (2–30 lines at the floor) beside flat or
        // wrapping options. The arithmetic decision compares only
        // measured heights, so it equals a solve that measures on
        // demand at the same candidate widths.
        // TS's `text` (question-layout.test.ts:195): height
        // ceil((lines*368)/w)*24, min/preferredMin 368.
        let text = |lines: f64, max: f64| ColumnSpec {
            min: 368.0,
            preferred_min: 368.0,
            max,
            widths: None,
            height: Box::new(move |w: f64| ((lines * 368.0) / w).ceil() * 24.0)
                as Box<dyn Fn(f64) -> f64>,
        };
        for lines in [2.0, 6.0, 12.0, 20.0, 30.0] {
            for answer_lines in [0.0, 3.0, 10.0] {
                let q = text(lines, 700.0);
                let a = if answer_lines > 0.0 {
                    text(answer_lines, 600.0)
                } else {
                    flat_column(120.0)
                };
                let (qc, _) = curve_of(&q);
                let (ac, _) = curve_of(&a);
                // TS `live(c, m) = {...c, widths: m.widths}`: same spec,
                // restricted to the measured widths.
                let live = |lines: f64, max: f64, m: &MeasuredColumn| ColumnSpec {
                    min: 368.0,
                    preferred_min: 368.0,
                    max,
                    widths: Some(m.widths.clone()),
                    height: Box::new(move |w: f64| ((lines * 368.0) / w).ceil() * 24.0)
                        as Box<dyn Fn(f64) -> f64>,
                };
                let live_flat = |m: &MeasuredColumn| ColumnSpec {
                    min: 368.0,
                    preferred_min: 368.0,
                    max: 600.0,
                    widths: Some(m.widths.clone()),
                    height: Box::new(|_| 120.0) as Box<dyn Fn(f64) -> f64>,
                };
                let mut available = 700.0;
                while available <= 1500.0 {
                    let exact = solve_question_layout(
                        &LayoutInput {
                            available,
                            base: 702.0,
                            stacked_need: 0.0,
                            columns: Some(ColumnsInput {
                                triggered: true,
                                question: live(lines, 700.0, &qc),
                                answer: if answer_lines > 0.0 {
                                    live(answer_lines, 600.0, &ac)
                                } else {
                                    live_flat(&ac)
                                },
                            }),
                        },
                        WIDTH_STEP,
                    );
                    let decided = solve_question_layout(
                        &LayoutInput {
                            available,
                            base: 702.0,
                            stacked_need: 0.0,
                            columns: Some(ColumnsInput {
                                triggered: true,
                                question: measured_column_spec(&qc),
                                answer: measured_column_spec(&ac),
                            }),
                        },
                        WIDTH_STEP,
                    );
                    assert_eq!(
                        decided, exact,
                        "{lines}/{answer_lines} lines at {available}"
                    );
                    available += 3.0;
                }
            }
        }
    }

    // parity: components/question-layout.ts:202-214 (geometry) — hand-derived.
    #[test]
    fn card_geometry_and_dock_cap() {
        let g = question_card_geometry(16.0);
        assert_eq!(
            g,
            QuestionCardGeometry {
                container: 736.0,
                chrome: 34.0,
                base: 702.0,
                floor: 368.0
            }
        );
        let g20 = question_card_geometry(20.0);
        assert_eq!(
            (g20.container, g20.chrome, g20.base, g20.floor),
            (920.0, 42.0, 878.0, 460.0)
        );
        // Full width: the block less 1rem (question-layout.ts:211-214).
        assert_eq!(dock_container_max(1000.0, 16.0, None), 984.0);
        assert_eq!(dock_container_max(1000.0, 16.0, Some(46.0)), 736.0);
        assert_eq!(dock_container_max(700.0, 16.0, Some(46.0)), 684.0);
    }

    // parity: components/question-layout.ts:433-441 (probe.column arithmetic).
    #[test]
    fn column_bounds_cases() {
        // Unbreakable content raises the hard floor past 23rem.
        let b = column_bounds(368.0, 700.0, 0.0, 600.0, 34.0);
        assert_eq!((b.min, b.preferred_min, b.max), (700.0, 700.0, 700.0));
        // A diagram's natural width raises the preferred floor and the max.
        let b = column_bounds(368.0, 500.0, 900.0, 600.0, 34.0);
        assert_eq!((b.min, b.preferred_min, b.max), (500.0, 900.0, 900.0));
        // 70ch + chrome is the useful maximum when nothing else raises it.
        let b = column_bounds(368.0, 368.0, 0.0, 600.0, 34.0);
        assert_eq!((b.min, b.preferred_min, b.max), (368.0, 368.0, 634.0));
        let b = column_bounds(368.0, 368.0, 0.0, 634.2, 0.0);
        assert_eq!(b.max, 635.0);
    }

    // parity: components/question-layout.ts:376-383 (probe.unbreakable).
    #[test]
    fn unbreakable_width_cases() {
        assert_eq!(unbreakable_width(368.0, |w| (500.0 - w).max(0.0)), 501.0);
        assert_eq!(unbreakable_width(368.0, |_| 0.0), 368.0);
        // Overflow that does not shrink is not width-dependent: ignored.
        assert_eq!(unbreakable_width(368.0, |_| 10.0), 368.0);
        // Shrinking but stubborn overflow: o2 still < o1, so widen once
        // more: ceil(368+132)+1 = 501, then ceil(501+1)+1 = 503.
        assert_eq!(unbreakable_width(368.0, |w| (500.0 - w).max(1.0)), 503.0);
    }

    // parity: components/question-layout.ts:219-226 (layoutFontKey).
    #[test]
    fn layout_font_key_cases() {
        assert_eq!(
            layout_font_key(&LayoutFontInput {
                font_family: None,
                prose_font_size: 16.0,
                code_ligatures: false,
                heading_weight: None,
            }),
            "|16|0|"
        );
        assert_eq!(
            layout_font_key(&LayoutFontInput {
                font_family: Some("Serif"),
                prose_font_size: 15.5,
                code_ligatures: true,
                heading_weight: Some(600.0),
            }),
            "Serif|15.5|1|600"
        );
    }

    // parity: components/use-question-layout.ts:45-49 (sameLayout).
    #[test]
    fn same_layout_cases() {
        assert!(same_layout(None, None));
        assert!(!same_layout(
            None,
            Some(&QuestionLayout::Stacked {
                width: 1.0,
                binding: false
            })
        ));
        // Binding is ignored, as in TS.
        assert!(same_layout(
            Some(&QuestionLayout::Stacked {
                width: 702.0,
                binding: false
            }),
            Some(&QuestionLayout::Stacked {
                width: 702.0,
                binding: true
            }),
        ));
        assert!(!same_layout(
            Some(&QuestionLayout::Stacked {
                width: 702.0,
                binding: false
            }),
            Some(&QuestionLayout::Stacked {
                width: 703.0,
                binding: false
            }),
        ));
        assert!(same_layout(
            Some(&QuestionLayout::Columns {
                question: 600.0,
                answer: 368.0,
                width: 968.0,
                height: 480.0,
                binding: false
            }),
            Some(&QuestionLayout::Columns {
                question: 600.0,
                answer: 368.0,
                width: 968.0,
                height: 999.0,
                binding: true
            }),
        ));
        assert!(!same_layout(
            Some(&QuestionLayout::Stacked {
                width: 968.0,
                binding: false
            }),
            Some(&QuestionLayout::Columns {
                question: 600.0,
                answer: 368.0,
                width: 968.0,
                height: 480.0,
                binding: false
            }),
        ));
    }

    // parity: components/answered-card.tsx:49-55,92-94 — the answered card
    // re-solves from the same measure (measured on a stand-in) at its own
    // card width; the pure decision is identical.
    #[test]
    fn answered_resolve_from_same_measure() {
        let question = text_column(600.0 * 24.0 * 20.0, 368.0, 368.0, 700.0);
        let answer = flat_column(120.0);
        let (qc, _) = curve_of(&question);
        let (ac, _) = curve_of(&answer);
        let measure = QuestionMeasure {
            stacked_need: 0.0,
            columns: Some(MeasuredColumns {
                triggered: true,
                question: qc,
                answer: ac,
            }),
        };
        // At the dock's wide budget: columns, as the question card decided.
        match solve_measured(&measure, 1400.0, 702.0) {
            QuestionLayout::Columns {
                question,
                answer,
                width,
                ..
            } => {
                // Narrowest widths fitting the lowest height (432px =
                // 18 lines): the question needs ceil(288000/w/24) <= 18,
                // i.e. w >= 666.67 — grid point 672.
                assert_eq!((question, answer, width), (672.0, 368.0, 1040.0));
            }
            other => panic!("expected columns, got {other:?}"),
        }
        // At a narrow answered-card width the same measure falls back.
        assert_eq!(
            solve_measured(&measure, 720.0, 702.0),
            QuestionLayout::Stacked {
                width: 702.0,
                binding: true
            }
        );
    }

    // parity: components/use-question-layout.ts:77-78,92-93,113-117 —
    // null when the request is null (adaptation off / not near screen)
    // or no live card; a solver knockout is stacked, never null.
    #[test]
    fn gated_null_conditions() {
        let columns_input = || LayoutInput {
            available: 1400.0,
            base: 702.0,
            stacked_need: 0.0,
            columns: Some(ColumnsInput {
                triggered: true,
                question: text_column(600.0 * 24.0 * 20.0, 368.0, 368.0, 600.0),
                answer: flat_column(120.0),
            }),
        };
        // Enabled: the columns decision passes through (600 + 368).
        let on = solve_question_layout_opt(true, &columns_input(), WIDTH_STEP).unwrap();
        assert_eq!(layout_width(&on), 968.0);
        match &on {
            QuestionLayout::Columns {
                question,
                answer,
                width,
                ..
            } => assert_eq!((*question, *answer, *width), (600.0, 368.0, 968.0)),
            other => panic!("expected columns, got {other:?}"),
        }
        // Disabled: null, whatever the solver would have decided.
        assert_eq!(
            solve_question_layout_opt(false, &columns_input(), WIDTH_STEP),
            None
        );
        // Stacked-only input: enabled decides, disabled is null.
        let stacked_input = LayoutInput {
            available: 1400.0,
            base: 702.0,
            stacked_need: 900.0,
            columns: None::<ColumnsInput<Box<dyn Fn(f64) -> f64>, Box<dyn Fn(f64) -> f64>>>,
        };
        assert_eq!(
            solve_question_layout_opt(true, &stacked_input, WIDTH_STEP),
            Some(QuestionLayout::Stacked {
                width: 900.0,
                binding: false
            })
        );
        assert_eq!(
            solve_question_layout_opt(false, &stacked_input, WIDTH_STEP),
            None
        );
        // The measured form gates identically.
        let question = text_column(600.0 * 24.0 * 20.0, 368.0, 368.0, 600.0);
        let answer = flat_column(120.0);
        let (qc, _) = curve_of(&question);
        let (ac, _) = curve_of(&answer);
        let measure = QuestionMeasure {
            stacked_need: 0.0,
            columns: Some(MeasuredColumns {
                triggered: true,
                question: qc,
                answer: ac,
            }),
        };
        assert_eq!(solve_measured_opt(false, &measure, 1400.0, 702.0), None);
        let decided = solve_measured_opt(true, &measure, 1400.0, 702.0).unwrap();
        assert_eq!(layout_width(&decided), 968.0);
    }

    // parity: components/question-layout.ts:100,107,116 — hand-derived
    // boundary: floors exactly fitting (and the +0.5px slack) solve;
    // past the slack is the knockout (None).
    #[test]
    fn exact_fit_boundary_and_knockout() {
        let q = flat_column(120.0);
        let a = flat_column(120.0);
        // 368 + 368 exactly: fits side by side at the floors.
        let exact = solve_columns(&q, &a, 736.0, WIDTH_STEP).unwrap();
        assert_eq!((exact.question, exact.answer), (368.0, 368.0));
        // The 0.5px slack: 736 > 735.5 + 0.5 is false, so still fits.
        assert!(solve_columns(&q, &a, 735.5, WIDTH_STEP).is_some());
        // Past the slack (and plainly short): knockout to None.
        assert_eq!(solve_columns(&q, &a, 735.4, WIDTH_STEP), None);
        assert_eq!(solve_columns(&q, &a, 700.0, WIDTH_STEP), None);
    }

    // parity: components/chat.tsx:2690-2707 + components/question-layout.ts:202-205
    // — the solved width feeds adaptedW only when it (plus chrome)
    // exceeds the 46rem container; at exactly the container it does not.
    #[test]
    fn solved_width_plugs_into_dock_width() {
        let dock_w = |layout: Option<&QuestionLayout>| {
            crate::dock_state::dock_width_px(
                true,
                true,
                false,
                layout.map(layout_width),
                1200.0,
                16.0,
            )
        };
        // Columns solved 600 + 368 = 968 -> dock 968 + 34 chrome = 1002.
        let columns = solve_question_layout(
            &LayoutInput {
                available: 1400.0,
                base: 702.0,
                stacked_need: 0.0,
                columns: Some(ColumnsInput {
                    triggered: true,
                    question: text_column(600.0 * 24.0 * 20.0, 368.0, 368.0, 600.0),
                    answer: flat_column(120.0),
                }),
            },
            WIDTH_STEP,
        );
        assert_eq!(dock_w(Some(&columns)), 1002.0);
        // Stacked at the default base: 702 + 34 == 736 container — the
        // strict `>` in adaptedW means no widening at the boundary.
        let stacked_base = solve_question_layout(
            &LayoutInput {
                available: 1400.0,
                base: 702.0,
                stacked_need: 0.0,
                columns: None::<ColumnsInput<Box<dyn Fn(f64) -> f64>, Box<dyn Fn(f64) -> f64>>>,
            },
            WIDTH_STEP,
        );
        assert_eq!(dock_w(Some(&stacked_base)), 736.0);
        // Stacked widened for unbreakable content out to its need: 900 + 34.
        let stacked_wide = solve_question_layout(
            &LayoutInput {
                available: 1800.0,
                base: 702.0,
                stacked_need: 900.0,
                columns: None::<ColumnsInput<Box<dyn Fn(f64) -> f64>, Box<dyn Fn(f64) -> f64>>>,
            },
            WIDTH_STEP,
        );
        assert_eq!(dock_w(Some(&stacked_wide)), 934.0);
        // Gated off (null layout) and folded: the fixed 46rem container.
        assert_eq!(dock_w(None), 736.0);
        assert_eq!(
            crate::dock_state::dock_width_px(
                true,
                false,
                false,
                Some(layout_width(&columns)),
                1200.0,
                16.0
            ),
            736.0
        );
    }

    // parity: components/question-layout.ts:601-610 — hand-derived:
    // only the join is pure; the counts/epoch are probe-supplied.
    #[test]
    fn content_fingerprint_join() {
        assert_eq!(
            question_content_fingerprint(&ContentFingerprintInput {
                question_elements: 12,
                rich_elements: 3,
                option_text_len: 45,
                font_epoch: 2,
            }),
            "12|3|45|2"
        );
        assert_eq!(
            question_content_fingerprint(&ContentFingerprintInput {
                question_elements: 0,
                rich_elements: 0,
                option_text_len: 0,
                font_epoch: 0,
            }),
            "0|0|0|0"
        );
    }
}
