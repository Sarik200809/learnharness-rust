//! LearnHarness composition root.
//!
//! [`App`] owns the data directory, the Pi sidecar and per-chat turn state.
//! The GPUI app (`lh-app`) and the CLI (`lh-cli`) call it in-process. All
//! methods are safe to call from any thread; async methods need a Tokio
//! runtime. Long work (a model turn) runs in the background; progress
//! arrives as [`AppEvent`]s from [`App::subscribe`].
//!
//! Public API (stable for lh-app):
//! - `App::start(AppConfig) -> Result<App>`
//! - `list_chats()`, `view(chat_id)`, `delete_chat(chat_id)`
//! - `create_chat(practice, first_message) -> chat_id` (starts the first turn)
//! - `send_message(chat_id, text)`, `answer_question(chat_id, tool_call_id, QuestionAnswer)`,
//!   `retry(chat_id)`, `abort(chat_id)`
//! - `models()`, `settings_summary()`, `set_model_slot(..)`, `set_api_key(..)`
//! - `subscribe() -> broadcast::Receiver<AppEvent>`

pub mod view;

mod app;
mod appearance;
pub use appearance::{Appearance, load_appearance};
pub use lh_core::themes::{ThemeColors, ThemeMode};
mod project;
mod turn;

pub use app::{App, AppConfig, AppError, AppEvent, SettingsSummary};
pub use lh_pi_protocol::ModelInfo;
pub use view::*;
