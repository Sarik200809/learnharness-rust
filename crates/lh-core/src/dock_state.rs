//! Dock arrival states and the scroll fold machine (pure decisions
//! only — no animation, no scroll listeners, no timers; those stay
//! GPUI-side in Batch C5).
//!
//! Sources: `components/chat.tsx` DockOverlay arrival block
//! (chat.tsx:2531-2590), the fold scroll handler (chat.tsx:2855-2885)
//! and its thresholds (chat.tsx:159-165), the exported pure helpers
//! (chat.tsx:2367-2396), `components/dock-state-key.ts:16-18`, and the
//! reveal law in `src/core/question-core.ts:218-236`. Spec 06 dock
//! sections (spec/06-ui-design.md:305-320).

/// Fold threshold (px from the bottom): scrolling up past this folds
/// the dock into a slim bar. TS: `COLLAPSE_DIST` in
/// `components/chat.tsx:164`.
pub const COLLAPSE_DIST: f64 = 96.0;

/// Re-expand threshold (px from the bottom): reaching within this
/// distance re-opens the dock. The dead band between the two absorbs
/// trackpad drift. TS: `EXPAND_DIST` in `components/chat.tsx:165`.
pub const EXPAND_DIST: f64 = 16.0;

/// The teaching-cycle role of a quiz/explain question. TS:
/// `QuizQuestionType` in `src/core/question-core.ts:210-211`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuizRole {
    /// Posed BEFORE the teaching; arrives open, never collapsed.
    Predict,
    /// Posed AFTER the step's teaching; behind the reveal in teach.
    Check,
}

/// Normalize a persisted quiz `type` (display seam): non-strings and
/// anything unhealable degrade to `None` — callers render check-style.
/// The debris strip heals the recorded `"\"predict\""` wobble.
/// TS: `normalizeQuizType` in `src/core/question-core.ts:218-222`
/// (strip: `stripModelValueDebris`, `src/core/value-debris.ts:24-26`).
pub fn normalize_quiz_role(raw: Option<&str>) -> Option<QuizRole> {
    let raw = raw?;
    let v =
        raw.trim_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '.' | '"' | '\'' | '`'));
    match v {
        "predict" => Some(QuizRole::Predict),
        "check" => Some(QuizRole::Check),
        _ => None,
    }
}

/// The reveal law as a pure predicate: a teach-phase CHECK collapses
/// behind the "Check your understanding" reveal — a prediction NEVER
/// does (it precedes the teaching and gates it), and neither do
/// probe/plan questions or ask. Both teach quizzing tools (quiz and
/// explain) obey the law; records predating the `type` field carry
/// `None` and render as checks, the standing default.
/// TS: `questionNeedsReveal` in `src/core/question-core.ts:233-236`.
/// Callers pass the already-extracted raw `type` string (`None` for a
/// missing/non-string field, exactly TS's `normalizeQuizType` input
/// after the `(rawInput)?.type` read).
pub fn question_needs_reveal(tool: &str, raw_type: Option<&str>, phase: &str) -> bool {
    if (tool != "quiz" && tool != "explain") || phase != "teach" {
        return false;
    }
    normalize_quiz_role(raw_type) != Some(QuizRole::Predict)
}

/// The plugin-question branch of the same law: a teach-variant plugin
/// question whose input type is exactly `check` (no missing-type
/// default here — TS compares the typed input directly).
/// TS: `components/chat.tsx:650` (`pendingPlugin.variant === "teach"
/// && pendingPlugin.input.type === "check"`).
pub fn plugin_question_needs_reveal(variant_is_teach: bool, input_type_is_check: bool) -> bool {
    variant_is_teach && input_type_is_check
}

/// How a pending question lands: whether the dock starts expanded,
/// and whether it counts as revealed. TS: the return of
/// `revealArrival` (`components/chat.tsx:2367-2369`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArrivalState {
    pub expanded: bool,
    pub revealed: bool,
}

/// How a teach-phase question arrives: collapsed behind the reveal
/// button when it follows the composer (the learner reads the
/// teaching first), but OPEN when it follows another question (a
/// queued parallel check: the reading already happened).
/// TS: `revealArrival` in `components/chat.tsx:2367-2369`.
pub fn reveal_arrival(was_question: bool) -> ArrivalState {
    if was_question {
        ArrivalState {
            expanded: true,
            revealed: true,
        }
    } else {
        ArrivalState {
            expanded: false,
            revealed: false,
        }
    }
}

/// A probe question's arrival state: open iff the learner is at the
/// bottom following along; scrolled up in history → arrive as the
/// collapsed bar. Pure for tests.
/// TS: `probeArrivalExpanded` in `components/chat.tsx:2379-2381`.
pub fn probe_arrival_expanded(is_at_bottom: bool) -> bool {
    is_at_bottom
}

/// Which arrival branch a new pending question takes at the render
/// seam. TS: the `pendingId` change block in
/// `components/chat.tsx:2564-2576` — teach checks
/// (`requiresReveal`) go through [`reveal_arrival`]; everything else
/// through [`probe_arrival_expanded`]. A teach check following
/// another question is [`ArrivalKind::FollowQuestion`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrivalKind {
    /// Teach-phase check following the composer: collapsed, unrevealed.
    TeachCheck,
    /// Teach-phase check queued behind another question: open, revealed.
    FollowQuestion,
    /// Any other pending question (probe/plan/predict/ask): open iff
    /// the learner is at the bottom.
    Probe,
}

/// The arrival state decided during render (before the first paint —
/// the stale-open frame was the bug this replaced). In the probe
/// branch TS sets only `expanded`; `revealed` carries over unchanged
/// (`prev_revealed`), which is inert there because the reveal-pending
/// gate also requires `requires_reveal` (chat.tsx:2539).
/// TS: `components/chat.tsx:2564-2576`.
pub fn arrival_state(
    requires_reveal: bool,
    was_question: bool,
    at_bottom: bool,
    prev_revealed: bool,
) -> ArrivalState {
    if requires_reveal {
        reveal_arrival(was_question)
    } else {
        ArrivalState {
            expanded: probe_arrival_expanded(at_bottom),
            revealed: prev_revealed,
        }
    }
}

/// The same decision by kind ([`ArrivalKind`]).
pub fn arrival_for_kind(kind: ArrivalKind, at_bottom: bool, prev_revealed: bool) -> ArrivalState {
    match kind {
        ArrivalKind::TeachCheck => arrival_state(true, false, at_bottom, prev_revealed),
        ArrivalKind::FollowQuestion => arrival_state(true, true, at_bottom, prev_revealed),
        ArrivalKind::Probe => arrival_state(false, false, at_bottom, prev_revealed),
    }
}

/// Just the expanded half of the arrival decision. TS: the
/// `setExpanded(...)` calls at `components/chat.tsx:2569,2574`.
pub fn arrival_expanded(requires_reveal: bool, was_question: bool, at_bottom: bool) -> bool {
    arrival_state(requires_reveal, was_question, at_bottom, false).expanded
}

/// Dock mount state: a teach check starts as the collapsed
/// invitation even on session reload; everything else starts open.
/// TS: `useState(!requiresReveal)` in `components/chat.tsx:2533`.
pub fn initial_expanded(requires_reveal: bool) -> bool {
    !requires_reveal
}

/// Whether a teach check is still waiting behind its reveal button.
/// TS: `requiresReveal && !revealed` in `components/chat.tsx:2539`.
pub fn reveal_pending(requires_reveal: bool, revealed: bool) -> bool {
    requires_reveal && !revealed
}

/// The geometry-mute's growth rule: a reserve GROWTH while a question
/// is pending is the dock stretching (the dictation flush landing
/// many dictated lines at once, reproduced d≈152 > COLLAPSE_DIST) —
/// the spacer's scroll catch-up must not read as the learner leaving.
/// Shrinks never stamp. Pure for tests.
/// TS: `shouldStampGeometryMute` in `components/chat.tsx:2394-2396`.
pub fn should_stamp_geometry_mute(next_h: f64, prev_h: f64, pending: bool) -> bool {
    pending && next_h > prev_h + 1.0
}

/// The dock shell's fold state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoldState {
    Expanded,
    Collapsed,
}

/// Everything the fold decision reads on one scroll event. `muted`
/// folds in TS's two 400ms windows (resize clamp and transcript
/// growth, chat.tsx:2864-2867): while either is live the position is
/// never read. Timing itself is the caller's (GPUI) job.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FoldInput {
    /// Last fold state.
    pub expanded: bool,
    /// Pixel distance from the bottom:
    /// `scrollHeight - clientHeight - scrollTop` (chat.tsx:2868).
    pub distance_from_bottom: f64,
    /// Stick-to-bottom still considers the learner at the bottom
    /// (the intent gate, chat.tsx:2874).
    pub at_bottom: bool,
    /// A recent expand intent suppresses the fold (2000ms window in
    /// TS, owned by the caller; read at chat.tsx:2874).
    pub expand_intent: bool,
    /// Teach checks stay collapsed until opened (chat.tsx:2878).
    pub requires_reveal: bool,
    pub revealed: bool,
    /// Inside a geometry/growth mute window: keep the last state.
    pub muted: bool,
}

/// One scroll event through the fold machine (position, not
/// velocity): expanded folds only past [`COLLAPSE_DIST`] with no
/// expand intent and stick-to-bottom agreeing the learner left;
/// collapsed re-opens within [`EXPAND_DIST`] (and TS scrolls to the
/// bottom — that side effect is the caller's), except teach checks
/// behind an unrevealed reveal stay collapsed. Between the
/// thresholds the state holds (hysteresis).
/// TS: the `onScroll` handler in `components/chat.tsx:2858-2882`.
pub fn fold_after_scroll(input: &FoldInput) -> FoldState {
    let current = if input.expanded {
        FoldState::Expanded
    } else {
        FoldState::Collapsed
    };
    if input.muted {
        return current;
    }
    let d = input.distance_from_bottom;
    if input.expanded {
        if d > COLLAPSE_DIST && !input.expand_intent && !input.at_bottom {
            FoldState::Collapsed
        } else {
            FoldState::Expanded
        }
    } else if d < EXPAND_DIST {
        if input.requires_reveal && !input.revealed {
            FoldState::Collapsed
        } else {
            FoldState::Expanded
        }
    } else {
        FoldState::Collapsed
    }
}

/// The dock overlay's gradient band (h-24, px) — part of the reserved
/// tail. TS: `GRADIENT_H` in `components/chat.tsx:158`.
pub const GRADIENT_H: f64 = 96.0;

/// Geometry/growth mute window (ms): after a resize stamp or a reserve
/// growth stamp, the fold machine ignores scroll events — the clamp/
/// catch-up transients are phantom scrolls, not the learner leaving.
/// TS: the `400` literals at `components/chat.tsx:2864,2867`.
pub const GEOMETRY_MUTE_MS: u64 = 400;

/// Expand-intent suppress window (ms): an explicit expand (bar click,
/// at-bottom arrival reveal) suppresses the fold branch while its
/// smooth scroll to the bottom settles. TS: the `2000` at
/// `components/chat.tsx:2808-2810`.
pub const EXPAND_INTENT_MS: u64 = 2000;

/// Breathing gap subtracted from the column height in the dock height
/// budget (px). TS: the `32` in `dockHeightBudget`
/// (`components/dock-height.ts:34`).
pub const BUDGET_GAP_PX: f64 = 32.0;

/// The least content a clipped question scroll area must show (lines):
/// fewer and the whole dock content scrolls instead. TS:
/// `MIN_VISIBLE_LINES` in `components/dock-height.ts:31`.
pub const MIN_VISIBLE_LINES: f64 = 3.0;

/// Plan marginalia gap (px) from the dock container's edge. TS:
/// `MARGIN_GAP` in `components/chat.tsx:155`.
pub const MARGIN_GAP: f64 = 16.0;

/// Plan marginalia fade floor (px): below this flank width the bare
/// diagram fades out (it never pops away). TS: `MARGIN_MIN_W` in
/// `components/chat.tsx:156`.
pub const MARGIN_MIN_W: f64 = 220.0;

/// Whether a mute stamp is still inside its 400ms window. A `None`
/// stamp (never stamped) is never active; a stamp in the "future"
/// (clock skew) reads active, exactly like TS's negative difference.
/// TS: `Date.now() - geometryAtRef.current < 400` (and growthAtRef) at
/// `components/chat.tsx:2864-2867`. Timestamps are caller-owned ms.
pub fn mute_active(now_ms: u64, stamp_ms: Option<u64>) -> bool {
    stamp_ms.is_some_and(|t| now_ms.saturating_sub(t) < GEOMETRY_MUTE_MS)
}

/// Whether an expand-intent stamp is still inside its 2000ms suppress
/// window. TS: `expandIntentRef` cleared by the 2000ms timer at
/// `components/chat.tsx:2805-2814`.
pub fn expand_intent_active(now_ms: u64, stamp_ms: Option<u64>) -> bool {
    stamp_ms.is_some_and(|t| now_ms.saturating_sub(t) < EXPAND_INTENT_MS)
}

/// Transcript content growth stamp rule: growth frames stamp the same
/// mute (the live-turn chase must never read as leaving). Shrinks
/// stamp nothing. TS: `h > prevH + 0.5` at `components/chat.tsx:2771`.
pub fn transcript_grew(prev_h: f64, next_h: f64) -> bool {
    next_h > prev_h + 0.5
}

/// Block width change stamp rule: a width move of more than 1px stamps
/// the geometry mute (a resize/rewrap re-clamps scrollTop and emits
/// phantom scroll events). TS: `Math.abs(next - blockWRef) > 1` at
/// `components/chat.tsx:2671-2674`.
pub fn block_width_changed(prev_w: f64, next_w: f64) -> bool {
    (next_w - prev_w).abs() > 1.0
}

/// Inputs to the dock height budget. Mirrors `DockHeightMeasurements`
/// (`components/dock-height.ts:7-26`): `question_height` is `None`
/// when collapsed, in chat mode, or showing malformed input;
/// `question_min_content_height` / `question_natural_height` are the
/// TS optional fields (absent = 0 / the question height).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DockHeightMeasurements {
    pub column_height: f64,
    /// Stats/toolbar and block padding, outside the scrolling
    /// viewport.
    pub outside_height: f64,
    /// Everything in the viewport except the animated shell.
    pub before_shell_height: f64,
    pub shell_border_height: f64,
    /// Natural content height, not the shell's animated/clamped
    /// height.
    pub content_height: f64,
    pub question_height: Option<f64>,
    /// The region's height that is not scrollable content
    /// (`regionChrome`).
    pub question_padding_height: f64,
    pub question_min_content_height: Option<f64>,
    /// The question's uncapped height (scroll areas' hidden overflow
    /// added back); defaults to `question_height`.
    pub question_natural_height: Option<f64>,
}

/// The dock height budget result. TS: the return of `dockHeightBudget`
/// (`components/dock-height.ts:51`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DockHeightBudget {
    pub viewport_max_height: f64,
    pub shell_max_height: f64,
    pub question_max_height: Option<f64>,
    /// True when the cap would clip the question below its chrome
    /// (or chrome + ~3 lines of content): the whole content scrolls
    /// instead, stats/toolbar never inside the scrolling viewport.
    pub scroll_whole_content: bool,
}

/// The dock height budget: available = columnHeight − 32; viewport,
/// shell and question caps derive by subtraction; a question cap at
/// or below its chrome — or below chrome + the minimum content while
/// clipping the natural height — uncaps the question and scrolls the
/// whole content. A question that fits under its cap is never
/// affected. TS: `dockHeightBudget` in `components/dock-height.ts:33-52`.
pub fn dock_height_budget(m: &DockHeightMeasurements) -> DockHeightBudget {
    let available = (m.column_height - BUDGET_GAP_PX).max(0.0);
    let viewport_max_height = (available - m.outside_height).max(0.0);
    let shell_max_height = (viewport_max_height - m.before_shell_height).max(0.0);
    let natural_height =
        m.before_shell_height + m.shell_border_height + m.content_height;
    let question_max_height = m.question_height.map(|qh| {
        (viewport_max_height - (natural_height - qh)).max(0.0)
    });
    let scroll_whole_content = match question_max_height {
        None => natural_height > viewport_max_height,
        Some(cap) => {
            cap <= m.question_padding_height
                || (cap
                    < (m.question_natural_height
                        .unwrap_or_else(|| m.question_height.unwrap_or(0.0))
                        - 0.5)
                    && cap
                        < m.question_padding_height
                            + m.question_min_content_height.unwrap_or(0.0))
        }
    };
    DockHeightBudget {
        viewport_max_height,
        shell_max_height,
        question_max_height,
        scroll_whole_content,
    }
}

/// About [`MIN_VISIBLE_LINES`] lines of the region's reading text, in
/// px. A non-positive line height (CSS `normal`) falls back to
/// 1.5 × the font size. TS: `minContentHeight` in
/// `components/dock-height.ts:73-78`.
pub fn min_content_height(line_height_px: f64, font_size_px: f64) -> f64 {
    let line = if line_height_px > 0.0 {
        line_height_px
    } else {
        font_size_px * 1.5
    };
    MIN_VISIBLE_LINES * line
}

/// Pre-measure fallback cap for a question region: `55dvh` of the
/// viewport height (the `--dock-max-h` CSS fallback before the
/// measured budget lands; the old fixed cap that cut long questions
/// short). TS: `max-h-[var(--dock-max-h,55dvh)]` in
/// `components/question-dock.tsx:1095,1100,1104`.
pub fn fallback_question_cap_px(viewport_height: f64) -> f64 {
    viewport_height * 0.55
}

/// Pre-measure fallback cap for a practice statement: `40vh` of the
/// viewport height. TS: `max-h-[var(--dock-max-h,40vh)]` in
/// `components/practice-dock.tsx:149`.
pub fn fallback_practice_cap_px(viewport_height: f64) -> f64 {
    viewport_height * 0.40
}

/// One reserve offer: the transcript's reserved tail. Returns the new
/// reserve, or `None` when the offer is suppressed — the reserve
/// grows immediately but NEVER shrinks while a question/problem owns
/// the dock (a shrink ≤ prev + 0.5px is dropped); composer mode may
/// shrink. The caller stamps the geometry mute on growth via
/// [`should_stamp_geometry_mute`] and stores the returned value.
/// TS: the `offer` callback at `components/chat.tsx:2718-2726`
/// (next = blockH + `GRADIENT_H`).
pub fn next_reserve(prev_reserve: f64, block_height: f64, owns_dock: bool) -> Option<f64> {
    let next = block_height + GRADIENT_H;
    if next <= prev_reserve + 0.5 && owns_dock {
        None
    } else {
        Some(next)
    }
}

/// The dock container width (px) under the adaptive question law: the
/// solved card width plus chrome when an expanded, non-reveal native
/// question solved wider than the default 46rem container, else the
/// container width — always capped at the block width (unmeasured
/// block = no cap). Folded bars, reveal invitations, plugin
/// questions, practice and the composer keep the default. Instant
/// end-state (the TS width morph is animation-only, out of scope
/// here). TS: `adaptedW`/`dockW` at `components/chat.tsx:2690-2707`
/// over `questionCardGeometry` (`components/question-layout.ts:202-205`).
pub fn dock_width_px(
    adaptive: bool,
    expanded: bool,
    reveal_pending: bool,
    solved_layout_width: Option<f64>,
    block_w: f64,
    rem: f64,
) -> f64 {
    let geometry = crate::question_layout::question_card_geometry(rem);
    let adapted = if adaptive && expanded && !reveal_pending {
        solved_layout_width
            .filter(|w| w + geometry.chrome > geometry.container)
            .map(|w| w + geometry.chrome)
    } else {
        None
    };
    let cap = if block_w > 0.0 {
        block_w
    } else {
        f64::INFINITY
    };
    adapted.unwrap_or(geometry.container).min(cap)
}

/// The plan marginalia's flank width (px): from the dock container's
/// right edge to the block's right edge less both gaps, rounded.
/// TS: `flankW` at `components/chat.tsx:2708`.
pub fn plan_flank_width(block_w: f64, dock_w: f64) -> f64 {
    (block_w / 2.0 - dock_w / 2.0 - 2.0 * MARGIN_GAP).round()
}

/// Whether the plan marginalia shows: only while the dock is expanded
/// and the flank is at least [`MARGIN_MIN_W`]. TS: the class gate at
/// `components/chat.tsx:3079-3082` (instant here; TS fades 300ms).
pub fn marginalia_visible(expanded: bool, flank_w: f64) -> bool {
    expanded && flank_w >= MARGIN_MIN_W
}

/// Whether an inner dock scroller can consume a wheel delta toward
/// its edge: a scroller with <2px of overflow never consumes; upward
/// needs `scroll_top > 0`, downward needs room past the 0.5px slack.
/// TS: the loop body of `forwardDockWheel` in
/// `components/dock-height.ts:220-226`.
pub fn inner_scroller_can_consume(
    scroll_top: f64,
    scroll_height: f64,
    client_height: f64,
    delta_y: f64,
) -> bool {
    if scroll_height - client_height < 2.0 {
        return false;
    }
    if delta_y < 0.0 {
        scroll_top > 0.0
    } else {
        scroll_top < scroll_height - client_height - 0.5
    }
}

/// The transcript delta a dock wheel event forwards to, once no inner
/// scroller can consume it: line mode (1) ×16, page mode (2) × the
/// transcript's client height, pixel mode (0) ×1; a zero delta never
/// forwards. TS: `forwardDockWheel` in
/// `components/dock-height.ts:220-229`.
pub fn forwarded_wheel_delta(
    delta_y: f64,
    delta_mode: i32,
    transcript_client_height: f64,
) -> Option<f64> {
    if delta_y == 0.0 {
        return None;
    }
    let factor = match delta_mode {
        1 => 16.0,
        2 => transcript_client_height,
        _ => 1.0,
    };
    Some(delta_y * factor)
}

/// The dock shell's variant key (the height-morph trigger): a docked
/// variant carries its fold state — question AND practice alike; an
/// undocked band (the composer) has no fold term, so typing growth
/// never morphs.
/// TS: `dockStateKey` in `components/dock-state-key.ts:16-18`.
pub fn dock_state_key(mode: &str, docked: bool, expanded: bool) -> String {
    if docked {
        format!("{mode}:{expanded}")
    } else {
        format!("{mode}:-")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // parity: learnharness/tests/reveal-arrival.test.ts:38-46
    #[test]
    fn reveal_arrival_cases() {
        assert_eq!(
            reveal_arrival(false),
            ArrivalState {
                expanded: false,
                revealed: false
            }
        );
        assert_eq!(
            reveal_arrival(true),
            ArrivalState {
                expanded: true,
                revealed: true
            }
        );
    }

    // parity: learnharness/tests/reveal-arrival.test.ts:54-62
    #[test]
    fn probe_arrival_cases() {
        assert!(probe_arrival_expanded(true));
        assert!(!probe_arrival_expanded(false));
    }

    // parity: learnharness/tests/reveal-arrival.test.ts:20-36
    #[test]
    fn geometry_mute_cases() {
        // Growth while a question is pending stamps (dictation flush).
        assert!(should_stamp_geometry_mute(545.0, 393.0, true));
        // Sub-pixel growth does not stamp (rounding noise).
        assert!(!should_stamp_geometry_mute(394.0, 393.0, true));
        assert!(!should_stamp_geometry_mute(393.5, 393.0, true));
        // Shrink never stamps — the fold's own give-back.
        assert!(!should_stamp_geometry_mute(40.0, 545.0, true));
        // No growth stamps without a pending question (composer life).
        assert!(!should_stamp_geometry_mute(545.0, 393.0, false));
    }

    // parity: learnharness/tests/question-core.test.ts:762-779,755-759
    // (typed: the raw `type` arrives already extracted, None for
    // missing/non-string — TS's normalizeQuizType input after the
    // `(rawInput)?.type` read, question-core.ts:235).
    #[test]
    fn needs_reveal_cases() {
        assert!(question_needs_reveal("quiz", Some("check"), "teach"));
        assert!(
            !question_needs_reveal("quiz", Some("predict"), "teach"),
            "predictions arrive OPEN"
        );
        assert!(
            question_needs_reveal("quiz", None, "teach"),
            "old records render check-style"
        );
        assert!(!question_needs_reveal("quiz", Some("predict"), "probe"));
        assert!(!question_needs_reveal("quiz", Some("check"), "probe"));
        assert!(!question_needs_reveal(
            "ask_user_question",
            Some("check"),
            "teach"
        ));
        // Explain joined the law 2026-10-09, mirroring quiz exactly.
        assert!(question_needs_reveal("explain", Some("check"), "teach"));
        assert!(!question_needs_reveal("explain", Some("predict"), "teach"));
        assert!(
            question_needs_reveal("explain", None, "teach"),
            "pre-type explain records render check-style"
        );
        assert!(!question_needs_reveal("explain", Some("check"), "probe"));
        // normalizeQuizType table (question-core.test.ts:755-759).
        assert_eq!(
            normalize_quiz_role(Some("predict")),
            Some(QuizRole::Predict)
        );
        assert_eq!(normalize_quiz_role(Some("check")), Some(QuizRole::Check));
        assert_eq!(normalize_quiz_role(None), None);
        assert_eq!(normalize_quiz_role(Some("prediction")), None);
        // The debris strip (question-core.ts:218-222): a quoted wobble heals.
        assert_eq!(
            normalize_quiz_role(Some("\"predict\"")),
            Some(QuizRole::Predict)
        );
        assert!(!question_needs_reveal("quiz", Some("\"predict\""), "teach"));
    }

    // parity: components/chat.tsx:650 (plugin branch) — hand-derived.
    #[test]
    fn plugin_needs_reveal_cases() {
        assert!(plugin_question_needs_reveal(true, true));
        assert!(!plugin_question_needs_reveal(true, false));
        assert!(!plugin_question_needs_reveal(false, true));
        assert!(!plugin_question_needs_reveal(false, false));
    }

    // parity: components/chat.tsx:2564-2576 arrival block — hand-derived
    // per branch; reveal/probe halves pinned by reveal-arrival.test.ts.
    #[test]
    fn arrival_state_by_kind() {
        // Teach check after the composer: collapsed behind the reveal,
        // whatever the scroll position.
        for at_bottom in [true, false] {
            assert_eq!(
                arrival_for_kind(ArrivalKind::TeachCheck, at_bottom, true),
                ArrivalState {
                    expanded: false,
                    revealed: false
                }
            );
            // Teach check queued behind another question: open + revealed.
            assert_eq!(
                arrival_for_kind(ArrivalKind::FollowQuestion, at_bottom, false),
                ArrivalState {
                    expanded: true,
                    revealed: true
                }
            );
        }
        // Probe: open iff at the bottom; revealed carries over (inert).
        assert_eq!(
            arrival_for_kind(ArrivalKind::Probe, true, false),
            ArrivalState {
                expanded: true,
                revealed: false
            }
        );
        assert_eq!(
            arrival_for_kind(ArrivalKind::Probe, false, true),
            ArrivalState {
                expanded: false,
                revealed: true
            }
        );
        // The bool-shaped core agrees with the kind mapping.
        for requires_reveal in [true, false] {
            for was_question in [true, false] {
                for at_bottom in [true, false] {
                    assert_eq!(
                        arrival_expanded(requires_reveal, was_question, at_bottom),
                        arrival_state(requires_reveal, was_question, at_bottom, false).expanded
                    );
                }
            }
        }
        assert!(!arrival_expanded(true, false, true));
        assert!(arrival_expanded(true, true, false));
        assert!(arrival_expanded(false, false, true));
        assert!(!arrival_expanded(false, true, false));
    }

    // parity: components/chat.tsx:2533,2539 — hand-derived.
    #[test]
    fn mount_and_reveal_pending_cases() {
        assert!(!initial_expanded(true));
        assert!(initial_expanded(false));
        assert!(reveal_pending(true, false));
        assert!(!reveal_pending(true, true));
        assert!(!reveal_pending(false, false));
        assert!(!reveal_pending(false, true));
    }

    fn fold(expanded: bool, d: f64) -> FoldState {
        fold_after_scroll(&FoldInput {
            expanded,
            distance_from_bottom: d,
            at_bottom: false,
            expand_intent: false,
            requires_reveal: false,
            revealed: true,
            muted: false,
        })
    }

    // parity: components/chat.tsx:159-165,2868-2881 — hand-derived from
    // the scroll handler (COLLAPSE_DIST=96, EXPAND_DIST=16).
    #[test]
    fn fold_thresholds_and_hysteresis() {
        assert_eq!((COLLAPSE_DIST, EXPAND_DIST), (96.0, 16.0));
        // Expanded side: folds only strictly past COLLAPSE_DIST.
        assert_eq!(fold(true, 200.0), FoldState::Collapsed);
        assert_eq!(fold(true, 97.0), FoldState::Collapsed);
        assert_eq!(fold(true, 96.0), FoldState::Expanded);
        // Dead band holds whichever state it entered with.
        assert_eq!(fold(true, 50.0), FoldState::Expanded);
        assert_eq!(fold(false, 50.0), FoldState::Collapsed);
        // Collapsed side: re-opens only strictly within EXPAND_DIST.
        assert_eq!(fold(false, 15.0), FoldState::Expanded);
        assert_eq!(fold(false, 16.0), FoldState::Collapsed);
        assert_eq!(fold(false, 0.0), FoldState::Expanded);
    }

    // parity: components/chat.tsx:2874,2878 — the fold's intent gates.
    #[test]
    fn fold_intent_gates() {
        let base = FoldInput {
            expanded: true,
            distance_from_bottom: 200.0,
            at_bottom: false,
            expand_intent: false,
            requires_reveal: false,
            revealed: true,
            muted: false,
        };
        // Expand intent suppresses the fold.
        assert_eq!(
            fold_after_scroll(&FoldInput {
                expand_intent: true,
                ..base
            }),
            FoldState::Expanded
        );
        // Stick-to-bottom still at the bottom suppresses the fold.
        assert_eq!(
            fold_after_scroll(&FoldInput {
                at_bottom: true,
                ..base
            }),
            FoldState::Expanded
        );
        // A teach check behind its reveal never auto-expands at the bottom.
        let collapsed_teach = FoldInput {
            expanded: false,
            distance_from_bottom: 0.0,
            requires_reveal: true,
            revealed: false,
            ..base
        };
        assert_eq!(fold_after_scroll(&collapsed_teach), FoldState::Collapsed);
        assert_eq!(
            fold_after_scroll(&FoldInput {
                revealed: true,
                ..collapsed_teach
            }),
            FoldState::Expanded
        );
    }

    // parity: components/chat.tsx:2860-2867 — while muted (resize clamp
    // or growth window) the position machine never reads the scroll.
    #[test]
    fn fold_mute_holds_state() {
        let base = FoldInput {
            expanded: true,
            distance_from_bottom: 500.0,
            at_bottom: false,
            expand_intent: false,
            requires_reveal: false,
            revealed: true,
            muted: true,
        };
        assert_eq!(fold_after_scroll(&base), FoldState::Expanded);
        assert_eq!(
            fold_after_scroll(&FoldInput {
                expanded: false,
                distance_from_bottom: 0.0,
                ..base
            }),
            FoldState::Collapsed
        );
    }

    // parity: learnharness/tests/dock-state-key.test.ts:15-37
    #[test]
    fn dock_state_key_cases() {
        assert_eq!(
            dock_state_key("practice:call_p1", true, true),
            "practice:call_p1:true"
        );
        assert_eq!(
            dock_state_key("practice:call_p1", true, false),
            "practice:call_p1:false"
        );
        assert_eq!(
            dock_state_key("question:call_q1", true, true),
            "question:call_q1:true"
        );
        assert_eq!(
            dock_state_key("question:call_q1", true, false),
            "question:call_q1:false"
        );
        // Same variant + same fold = same key (typing never morphs);
        // toggling the fold changes it (that is what animates).
        assert_eq!(
            dock_state_key("practice:call_p1", true, true),
            dock_state_key("practice:call_p1", true, true)
        );
        assert_ne!(
            dock_state_key("practice:call_p1", true, true),
            dock_state_key("practice:call_p1", true, false)
        );
        // An undocked band (the composer) has no fold term.
        assert_eq!(dock_state_key("chat", false, true), "chat:-");
        assert_eq!(dock_state_key("chat", false, false), "chat:-");
    }

    // ─── G11: mutes, intent, budget, reserve, width, wheel ───

    // parity: components/chat.tsx:2805-2814,2864-2867 — hand-derived
    // from the 400ms/2000ms literals (strict `<` windows).
    #[test]
    fn mute_and_intent_windows() {
        assert_eq!((GEOMETRY_MUTE_MS, EXPAND_INTENT_MS), (400, 2000));
        assert!(!mute_active(10_000, None));
        assert!(mute_active(1_000, Some(700)));
        assert!(mute_active(1_000, Some(601)));
        assert!(!mute_active(1_000, Some(600)), "exactly 400ms is over");
        assert!(expand_intent_active(2_999, Some(1_000)));
        assert!(!expand_intent_active(3_000, Some(1_000)), "exactly 2000ms is over");
        assert!(!expand_intent_active(3_000, None));
        // Growth/width stamp rules (chat.tsx:2771,2671): strict edges.
        assert!(transcript_grew(100.0, 100.6));
        assert!(!transcript_grew(100.0, 100.5));
        assert!(!transcript_grew(100.0, 90.0));
        assert!(block_width_changed(800.0, 801.5));
        assert!(!block_width_changed(800.0, 801.0));
        assert!(!block_width_changed(800.0, 799.0));
    }

    fn normal_measurements() -> DockHeightMeasurements {
        DockHeightMeasurements {
            column_height: 700.0,
            outside_height: 60.0,
            before_shell_height: 0.0,
            shell_border_height: 2.0,
            content_height: 800.0,
            question_height: Some(600.0),
            question_padding_height: 12.0,
            question_min_content_height: None,
            question_natural_height: None,
        }
    }

    // parity: learnharness/tests/dock-height.test.tsx:40-133 —
    // dockHeightBudget cases (components/dock-height.ts:33-52).
    #[test]
    fn dock_height_budget_cases() {
        let n = normal_measurements();
        assert_eq!(
            dock_height_budget(&n),
            DockHeightBudget {
                viewport_max_height: 608.0,
                shell_max_height: 608.0,
                question_max_height: Some(406.0),
                scroll_whole_content: false,
            }
        );
        let grown = DockHeightMeasurements {
            before_shell_height: 170.0,
            content_height: 880.0,
            ..n
        };
        let b = dock_height_budget(&grown);
        assert_eq!(b.question_max_height, Some(156.0));
        assert_eq!(b.shell_max_height, 438.0);
        // Computed zero is preserved and scrolls whole content.
        let zero = DockHeightMeasurements {
            column_height: 292.0,
            ..n
        };
        assert_eq!(dock_height_budget(&zero).question_max_height, Some(0.0));
        assert!(dock_height_budget(&zero).scroll_whole_content);
        // Chrome edge: cap <= padding scrolls, cap == padding+1 does not.
        assert!(dock_height_budget(&DockHeightMeasurements {
            column_height: 306.0,
            ..n
        })
        .scroll_whole_content);
        assert!(!dock_height_budget(&DockHeightMeasurements {
            column_height: 307.0,
            ..n
        })
        .scroll_whole_content);
        // Three-line minimum: cap == chrome + 72 exactly is enough.
        let min = DockHeightMeasurements {
            question_min_content_height: Some(72.0),
            ..n
        };
        assert!(dock_height_budget(&DockHeightMeasurements {
            column_height: 307.0,
            ..min
        })
        .scroll_whole_content);
        assert_eq!(
            dock_height_budget(&DockHeightMeasurements {
                column_height: 378.0,
                ..min
            })
            .question_max_height,
            Some(84.0)
        );
        assert!(!dock_height_budget(&DockHeightMeasurements {
            column_height: 378.0,
            ..min
        })
        .scroll_whole_content);
        assert!(dock_height_budget(&DockHeightMeasurements {
            column_height: 377.0,
            ..min
        })
        .scroll_whole_content);
        // A short question that fits under its cap is never affected.
        let short = DockHeightMeasurements {
            question_height: Some(60.0),
            content_height: 260.0,
            column_height: 400.0,
            ..min
        };
        assert!(!dock_height_budget(&short).scroll_whole_content);
        // Measured while capped: natural height still counts.
        let capped = DockHeightMeasurements {
            question_min_content_height: Some(120.0),
            question_height: Some(90.0),
            content_height: 290.0,
            column_height: 384.0,
            ..min
        };
        assert_eq!(dock_height_budget(&capped).question_max_height, Some(90.0));
        assert!(!dock_height_budget(&capped).scroll_whole_content);
        assert!(dock_height_budget(&DockHeightMeasurements {
            question_natural_height: Some(600.0),
            ..capped
        })
        .scroll_whole_content);
        // Never negative, even if the toolbar exceeds the column.
        let tiny = dock_height_budget(&DockHeightMeasurements {
            column_height: 20.0,
            ..n
        });
        assert_eq!(
            (
                tiny.viewport_max_height,
                tiny.shell_max_height,
                tiny.question_max_height
            ),
            (0.0, 0.0, Some(0.0))
        );
        assert!(tiny.scroll_whole_content);
        // Collapsed (no question): natural height vs viewport decides.
        let collapsed = DockHeightMeasurements {
            question_height: None,
            content_height: 42.0,
            ..n
        };
        assert!(!dock_height_budget(&collapsed).scroll_whole_content);
        assert!(dock_height_budget(&DockHeightMeasurements {
            before_shell_height: 650.0,
            ..collapsed
        })
        .scroll_whole_content);
    }

    // parity: learnharness/tests/dock-height.test.tsx:110-122 —
    // minContentHeight = MIN_VISIBLE_LINES × line (1.5×font fallback).
    #[test]
    fn min_content_height_cases() {
        assert_eq!(MIN_VISIBLE_LINES, 3.0);
        assert_eq!(min_content_height(24.0, 16.0), 72.0);
        assert_eq!(min_content_height(0.0, 16.0), 72.0);
        assert_eq!(min_content_height(20.0, 16.0), 60.0);
    }

    // parity: components/question-dock.tsx:1095 (55dvh) +
    // components/practice-dock.tsx:149 (40vh) — pre-measure fallbacks.
    #[test]
    fn fallback_cap_cases() {
        assert!((fallback_question_cap_px(800.0) - 440.0).abs() < 1e-9);
        assert!((fallback_practice_cap_px(800.0) - 320.0).abs() < 1e-9);
    }

    // parity: components/chat.tsx:2718-2726 — reserve grows
    // immediately, never shrinks while a question/problem owns the
    // dock; composer mode may shrink. GRADIENT_H=96 (chat.tsx:158).
    #[test]
    fn reserve_offer_cases() {
        assert_eq!(GRADIENT_H, 96.0);
        assert_eq!(next_reserve(0.0, 100.0, true), Some(196.0));
        assert_eq!(next_reserve(296.0, 200.0, true), None);
        assert_eq!(next_reserve(296.0, 200.5, true), None, "+0.5 edge held");
        assert_eq!(next_reserve(296.0, 201.0, true), Some(297.0));
        assert_eq!(next_reserve(296.0, 100.0, false), Some(196.0));
    }

    // parity: components/chat.tsx:2690-2708 + question-layout.ts:202-205
    // — adapted width only when solved wider than the 46rem container.
    #[test]
    fn dock_width_and_flank_cases() {
        // rem 16: container 736, chrome 34 (2*16+2).
        assert_eq!(dock_width_px(false, true, false, Some(1000.0), 1200.0, 16.0), 736.0);
        assert_eq!(dock_width_px(true, true, false, Some(1000.0), 1200.0, 16.0), 1034.0);
        assert_eq!(dock_width_px(true, true, false, Some(702.0), 1200.0, 16.0), 736.0);
        assert_eq!(dock_width_px(true, false, false, Some(1000.0), 1200.0, 16.0), 736.0);
        assert_eq!(dock_width_px(true, true, true, Some(1000.0), 1200.0, 16.0), 736.0);
        assert_eq!(dock_width_px(true, true, false, None, 1200.0, 16.0), 736.0);
        // Block cap wins; unmeasured block (0) never caps.
        assert_eq!(dock_width_px(true, true, false, Some(1000.0), 800.0, 16.0), 800.0);
        assert_eq!(dock_width_px(true, true, false, Some(1000.0), 0.0, 16.0), 1034.0);
        // Flank: block/2 − dock/2 − 2×16, rounded; visible gate.
        assert_eq!((MARGIN_GAP, MARGIN_MIN_W), (16.0, 220.0));
        assert_eq!(plan_flank_width(1200.0, 736.0), 200.0);
        assert_eq!(plan_flank_width(1512.0, 736.0), 356.0);
        assert!(marginalia_visible(true, 220.0));
        assert!(!marginalia_visible(true, 219.0));
        assert!(!marginalia_visible(false, 500.0));
    }

    // parity: learnharness/tests/dock-height.test.tsx:358-386 —
    // forwardDockWheel edges + line/page normalization
    // (components/dock-height.ts:220-229).
    #[test]
    fn wheel_forwarding_cases() {
        // Inner scroller consumption at edges (sh 400, ch 100).
        assert!(inner_scroller_can_consume(50.0, 400.0, 100.0, -20.0));
        assert!(!inner_scroller_can_consume(0.0, 400.0, 100.0, -20.0));
        assert!(inner_scroller_can_consume(50.0, 400.0, 100.0, 20.0));
        assert!(!inner_scroller_can_consume(300.0, 400.0, 100.0, 20.0));
        assert!(inner_scroller_can_consume(299.0, 400.0, 100.0, 20.0));
        assert!(!inner_scroller_can_consume(0.0, 101.0, 100.0, -20.0), "<2px overflow");
        // Forwarded delta normalization.
        assert_eq!(forwarded_wheel_delta(100.0, 0, 800.0), Some(100.0));
        assert_eq!(forwarded_wheel_delta(1.0, 1, 800.0), Some(16.0));
        assert_eq!(forwarded_wheel_delta(1.0, 2, 800.0), Some(800.0));
        assert_eq!(forwarded_wheel_delta(-20.0, 0, 800.0), Some(-20.0));
        assert_eq!(forwarded_wheel_delta(0.0, 1, 800.0), None);
    }
}
