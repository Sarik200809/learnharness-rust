//! The UI-facing projection of a chat record. TS: `src/core/view.ts`
//! (`projectView`), much simplified for the first slice.

use serde::{Deserialize, Serialize};

/// One row in the session transcript, in display order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ViewItem {
    /// Learner text.
    User { id: String, text: String },
    /// Tutor prose (Markdown + `$…$`/`\(…\)` math).
    Assistant {
        id: String,
        markdown: String,
        thinking: Option<String>,
    },
    /// A question the tutor posed (probe/quiz/recall/explain/ask_user_question).
    Question(QuestionView),
    /// Practice: a posed problem statement (TS `ProblemCard`).
    Problem { statement: String },
    /// Practice: concluded problem outcome, verdict, and model solution reveal (TS `ConcludeCard`).
    Conclude {
        outcome: String,
        verdict: String,
        model_solution: String,
    },
    /// Practice: learner's working thinking trace (TS `ThinkingCard` / `ThinkingBlock`).
    UserThinking { text: String },
    /// Phase transition boundary divider (TS `PhaseDivider`).
    PhaseDivider {
        phase: String,
        node_count: Option<usize>,
    },
    /// The plan map presentation block, spliced in flow after the last
    /// successful `plan_init` call of the preceding assistant group.
    /// TS `data-plan-block` part (`src/core/view.ts:521-530`), carrying
    /// the frozen `PlanBlockData` snapshot from the plan-block marker
    /// (`src/core/contracts/chat.ts:277-290`): statuses never re-derive
    /// at render.
    Plan { block: PlanBlockView },
    /// Any other tool call (file reads, etc.), shown compactly.
    Tool {
        tool_call_id: String,
        name: String,
        summary: String,
        is_error: bool,
    },
    /// A system notice (background job delivery, errors).
    Notice { text: String },
    /// THE CUT DIVIDER (TS `data-compaction-cut`, view.ts:190-201):
    /// emitted immediately BEFORE the first kept message of the active
    /// compaction; `id` is `cut_<marker id>` as TS mints it. Carries the
    /// marker's full model-facing `content` and typed `details` (click
    /// opens the summary in TS).
    CompactionCut {
        id: String,
        content: String,
        details: lh_core::compaction::CompactionDetails,
    },
    /// THE MOMENT DIVIDER (TS `data-compaction`, view.ts:502-519):
    /// minimal centered text at a compaction marker's own position in
    /// the transcript. `details` is the marker's raw details value
    /// (TS casts it; malformed legacy details ride along verbatim
    /// instead of being dropped).
    CompactionMoment {
        id: String,
        content: String,
        details: serde_json::Value,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionView {
    pub tool_call_id: String,
    /// `probe`, `quiz`, `recall`, `explain`, `ask_user_question`.
    pub tool: String,
    /// Optional quiz subtype (`"predict"` | `"check"`). TS `questionType`.
    #[serde(default)]
    pub question_type: Option<String>,
    /// Choice question (has options) vs free recall (typed answer).
    pub free_text: bool,
    /// Graded (`probe`/`quiz`/`recall`/`explain`) vs ungraded (`ask_user_question`).
    pub graded: bool,
    pub question: String,
    pub details: Option<String>,
    /// Options in display order. `index` is 1-based display position, as in
    /// the saved answer format.
    pub options: Vec<OptionView>,
    pub multi_select: bool,
    /// `None` while unanswered.
    pub answer: Option<AnswerView>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionView {
    pub index: usize,
    pub label: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnswerView {
    pub summary: String,
    pub correct: Option<bool>,
    pub explanation: Option<String>,
    /// 1-based option indices chosen by the learner.
    #[serde(default)]
    pub selected_indices: Vec<usize>,
    /// 1-based option indices marked correct (quiz/probe only).
    #[serde(default)]
    pub correct_indices: Vec<usize>,
    #[serde(default)]
    pub dont_know: bool,
    #[serde(default)]
    pub dismissed: bool,
    #[serde(default)]
    pub confidence: Option<u8>,
    #[serde(default)]
    pub thinking: Option<String>,
    #[serde(default)]
    pub reading_thinking: Option<String>,
    #[serde(default)]
    pub committed: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub other: Option<String>,
}

/// One node of a frozen plan-block snapshot. TS `PlanBlockData.nodes`
/// element (`src/core/contracts/chat.ts:288`); `status` is one of
/// `"current" | "visited" | "upcoming"` (TS `PlanNodeStatus`,
/// `src/core/contracts/plan.ts:43`), frozen at emission time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanNodeView {
    pub id: String,
    pub title: String,
    pub status: String,
}

/// The frozen plan snapshot carried by a plan-block marker. TS
/// `PlanBlockData` (`src/core/contracts/chat.ts:277-290`): only
/// `kind: "full"` survives; `current` is the node current at snapshot
/// time (`null` = none); `edges` are `(from, to)` prerequisite pairs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanBlockView {
    pub kind: String,
    pub at: String,
    #[serde(default)]
    pub current: Option<String>,
    pub nodes: Vec<PlanNodeView>,
    #[serde(default)]
    pub edges: Vec<(String, String)>,
}

pub use lh_core::question::QuestionAnswer;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionView {
    pub chat_id: String,
    pub title: String,
    pub practice: bool,
    pub items: Vec<ViewItem>,
    /// True while a turn is running for this chat.
    pub running: bool,
    /// Partial assistant text of the running turn, if any.
    pub streaming: Option<String>,
    /// Last turn failure, shown with Retry.
    pub error: Option<String>,
    /// `"probe"`, `"plan"` or `"teach"`. TS `phaseAt3Lh` (`src/core/phases.ts:148`).
    pub phase: &'static str,
    /// Latest plan tree nodes `(id, title)` if the session has a plan,
    /// from the latest `plan_init` tool output (TS popup seam,
    /// `src/core/contracts/plan.ts:111-113`). Carries no statuses —
    /// TS derives those live in the popup component, which this tuple
    /// shape cannot express yet; the in-flow block carries the frozen
    /// snapshot instead.
    #[serde(default)]
    pub plan_nodes: Vec<(String, String)>,
    /// Latest plan tree edges `(from, to)` if the session has a plan.
    #[serde(default)]
    pub plan_edges: Vec<(String, String)>,
    /// Context tokens of the last completed assistant call (TS `lastTurnContextTokens`).
    #[serde(default)]
    pub context_tokens: Option<u64>,
    /// Read-time USD cost (`sessionCost` over the `turns` log) shown
    /// only when at least one turn priced; `None` renders "—"
    /// (no turns, or all unpriced/subscription). TS `StatsBar`
    /// (`components/stats-bar.tsx:100-106`).
    #[serde(default)]
    pub total_cost: Option<f64>,
    /// Session-bound `(provider, model_id, thinking_level)` from `chat.settings`.
    #[serde(default)]
    pub session_model: Option<(String, String, Option<String>)>,
    /// Practice mode: true when between problems (last problem concluded/dismissed).
    #[serde(default)]
    pub practice_pause: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatSummary {
    pub id: String,
    pub title: String,
    pub updated_at: String,
    pub practice: bool,
    /// An unanswered question call exists. TS `danglingQuestionOf`.
    pub pending_question: bool,
    /// Practice: a posed problem not yet concluded. TS `activeProblemOf`.
    pub pending_problem: bool,
    /// A turn is running now (not record-derived).
    pub busy: bool,
}
