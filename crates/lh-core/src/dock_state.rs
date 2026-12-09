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
}
