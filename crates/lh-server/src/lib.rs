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

pub mod app_h3a;
pub mod app_h3g;
pub mod app_h3s;
pub mod app_h5c;
pub mod app_h5p;
pub mod compaction;
pub mod deletion;
pub mod extraction;
pub mod graph_read;
pub mod plugin_agents;
pub mod plugin_host;
pub mod pricing;
pub mod search;
pub mod side_chat;
pub mod stt;
pub mod turnlog;
pub mod view;

pub use side_chat::{
    PiSideAnswerer, SideAnswerOutcome, SideAnswerOutcomeKind, SideAnswerRequest, SideAnswerer,
    SideAskAttach, SideStreamEvent, SIDE_CONTEXT_BUDGET_ERROR,
};

pub use search::{FetchedPage, SearchHit, SearchProvider, WebFetch};
pub use stt::{DeepgramGrant, ReqwestDeepgramGrant, SttError};

mod app;
mod appearance;
pub mod jobs;
pub mod local_stt;
pub use appearance::{load_appearance, Appearance};
pub use compaction::{CompactionDeps, CompactionKind, Summarize};
pub use lh_core::themes::{ThemeColors, ThemeMode};
mod project;
mod turn;

pub use app::{
    App, AppConfig, AppError, AppEvent, ChatInput, ChatInputOutcome, ChatSettingsOutcome,
    CreatedChat, CustomProviderFailure, KeyInfo, KeyStatusRow, ModelRef, PromptOverrideDelete,
    PromptOverrideError, PromptSegmentInfo, ProviderKeyInfo, SectionWriteError, SettingsSummary,
    SETTINGS_SECTIONS,
};
pub use deletion::{ChatDeleteMode, ChatDeleteOutcome, ChatDeletionStats, SideChatStopper};
pub use extraction::{
    Aborted, AdmissionError, Auditor, ExtractionKind, ExtractionPhase, ExtractionRuntime,
    LayoutSettler, NoopLayoutSettler, PrepareStages, RunExtractionError, RunningExtractionView,
    SessionCoverage, StartOutcome, StubAuditor,
};
pub use lh_pi_protocol::{ModelCost, ModelCostTier, ModelInfo};
pub use plugin_agents::{
    AgentFormatResult, AgentService, AgentToolDef, AgentToolDefKind, PluginAgentDef,
};
pub use plugin_host::{
    noop_cleanup, AgentsStub, AssetData, BackgroundPresentation, BackgroundToolDef,
    BackgroundToolExecutor, CleanupFn, CleanupStack, EngineResolverOverride, EventsService,
    HostError, HostRoots, InferenceFacade, InferenceRequest, LearningFacade, NativePlugin,
    PluginConflict, PluginCtx, PluginHandler, PluginHost, PluginModelSpec, PluginNotification,
    SessionInfo, UnregisterFn, WorkerActivity, WorkerDef, WorkerRegistry, WorkerStartOptions,
    WorkerToolDef, CORE_PLUGIN_IDS,
};
pub use pricing::SessionPricing;
pub use view::*;
