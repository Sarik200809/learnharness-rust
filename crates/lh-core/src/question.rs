//! Learner answers to question tools. TS: `src/core/question-core.ts`.

use serde::{Deserialize, Serialize};

/// What the learner submits for a question. Indices are the 1-based
/// `OptionView::index` values.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionAnswer {
    pub selected: Vec<usize>,
    /// Free text: the recall answer, or "Other" for ask_user_question.
    pub text: Option<String>,
    pub thinking: Option<String>,
    /// 0..=100, graded choice questions only.
    pub confidence: Option<u8>,
    pub dont_know: bool,
    /// Skipped without answering.
    pub dismissed: bool,
}

