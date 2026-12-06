//! Tokio runtime bridge for [`lh_server::App`].
//!
//! Runs a multi-threaded Tokio runtime on a dedicated background thread so the
//! GPUI main thread never blocks on Pi sidecar startup, model turns, or
//! provider calls. All backend notifications and async results arrive as
//! [`UiEvent`]s over an unbounded channel polled by GPUI's foreground executor.

use std::sync::{Arc, RwLock};
use std::thread;

use lh_core::question::QuestionAnswer;
use lh_server::{
    App, AppConfig, AppError, AppEvent, Appearance, ChatSummary, ModelInfo, SessionView,
    SettingsSummary,
};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

/// Events delivered from the Tokio backend into GPUI.
#[derive(Debug, Clone)]
pub enum UiEvent {
    /// Backend initialized cleanly.
    Ready {
        chats: Vec<ChatSummary>,
        settings: SettingsSummary,
        appearance: Appearance,
    },
    /// Backend failed to start (e.g., Pi sidecar unavailable).
    StartFailed(String),
    /// Forwarded live event from [`lh_server::App::subscribe`].
    AppEvent(AppEvent),
    /// Broadcast receiver lagged; UI should re-read chat list and active view.
    Resync,
    /// A new chat was created and its first turn started.
    ChatCreated(String),
    /// A user-initiated chat/turn action returned an error.
    ActionError(String),
    /// Model catalog finished loading for Settings / model pickers.
    ModelsLoaded(Result<Vec<ModelInfo>, String>),
    /// Settings changed (model slot or API key saved).
    SettingsUpdated {
        settings: SettingsSummary,
        appearance: Appearance,
        message: String,
    },
    /// Saving settings failed.
    SettingsError(String),
}

/// Thread-safe handle to the background Tokio runtime and in-process [`App`].
#[derive(Clone)]
pub struct BackendBridge {
    handle: tokio::runtime::Handle,
    app: Arc<RwLock<Option<App>>>,
    tx: UnboundedSender<UiEvent>,
    _shutdown: Arc<ShutdownGuard>,
}

struct ShutdownGuard {
    stop_tx: Option<std::sync::mpsc::SyncSender<()>>,
}

impl Drop for ShutdownGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl BackendBridge {
    /// Spawn the background multi-thread Tokio runtime, start [`App::start`],
    /// and return the bridge together with the [`UiEvent`] receiver for GPUI.
    pub fn spawn(config: AppConfig) -> anyhow::Result<(Self, UnboundedReceiver<UiEvent>)> {
        let (handle_tx, handle_rx) =
            std::sync::mpsc::sync_channel::<Result<tokio::runtime::Handle, String>>(1);
        let (stop_tx, stop_rx) = std::sync::mpsc::sync_channel::<()>(1);

        thread::Builder::new()
            .name("lh-tokio-runtime".to_string())
            .spawn(move || {
                match tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .thread_name("lh-tokio-worker")
                    .build()
                {
                    Ok(rt) => {
                        let _ = handle_tx.send(Ok(rt.handle().clone()));
                        let _ = stop_rx.recv();
                        rt.shutdown_background();
                    }
                    Err(err) => {
                        let _ = handle_tx.send(Err(err.to_string()));
                    }
                }
            })?;

        let handle = handle_rx
            .recv()
            .map_err(|e| anyhow::anyhow!("tokio thread failed to start: {e}"))?
            .map_err(|e| anyhow::anyhow!("failed to build tokio runtime: {e}"))?;

        let (tx, rx) = mpsc::unbounded_channel();
        let app_slot: Arc<RwLock<Option<App>>> = Arc::new(RwLock::new(None));

        let bridge = Self {
            handle,
            app: app_slot.clone(),
            tx: tx.clone(),
            _shutdown: Arc::new(ShutdownGuard {
                stop_tx: Some(stop_tx),
            }),
        };

        bridge.handle.spawn(async move {
            match App::start(config).await {
                Ok(app) => {
                    let mut sub = app.subscribe();
                    let chats = app.list_chats().unwrap_or_default();
                    let settings = app.settings_summary();
                    let appearance = app.appearance();

                    if let Ok(mut guard) = app_slot.write() {
                        *guard = Some(app);
                    }

                    let _ = tx.send(UiEvent::Ready {
                        chats,
                        settings,
                        appearance,
                    });

                    loop {
                        match sub.recv().await {
                            Ok(ev) => {
                                if tx.send(UiEvent::AppEvent(ev)).is_err() {
                                    break;
                                }
                            }
                            Err(RecvError::Lagged(_)) => {
                                if tx.send(UiEvent::Resync).is_err() {
                                    break;
                                }
                            }
                            Err(RecvError::Closed) => break,
                        }
                    }
                }
                Err(err) => {
                    tracing::error!(error = %err, "failed to start lh-server App");
                    let _ = tx.send(UiEvent::StartFailed(err.to_string()));
                }
            }
        });

        Ok((bridge, rx))
    }

    fn current_app(&self) -> Option<App> {
        self.app.read().ok().and_then(|g| g.clone())
    }

    /// Snapshot chat summaries (newest first). Fast local store read.
    pub fn list_chats(&self) -> Result<Vec<ChatSummary>, AppError> {
        let app = self
            .current_app()
            .ok_or_else(|| AppError::Invalid("backend is still starting".into()))?;
        app.list_chats()
    }

    /// Snapshot the UI projection of one chat. Fast local read + runtime state.
    pub fn view(&self, chat_id: &str) -> Result<SessionView, AppError> {
        let app = self
            .current_app()
            .ok_or_else(|| AppError::Invalid("backend is still starting".into()))?;
        app.view(chat_id)
    }

    /// Snapshot the current settings summary.
    pub fn settings_summary(&self) -> SettingsSummary {
        self.current_app()
            .map(|a| a.settings_summary())
            .unwrap_or_default()
    }

    /// Create a new session and launch its opening turn asynchronously.
    pub fn create_chat(&self, practice: bool, first_message: String) {
        let Some(app) = self.current_app() else {
            let _ = self
                .tx
                .send(UiEvent::ActionError("Backend is still starting…".into()));
            return;
        };
        let tx = self.tx.clone();
        self.handle.spawn(async move {
            match app.create_chat(practice, first_message).await {
                Ok(chat_id) => {
                    let _ = tx.send(UiEvent::ChatCreated(chat_id));
                }
                Err(err) => {
                    let _ = tx.send(UiEvent::ActionError(err.to_string()));
                }
            }
        });
    }

    /// Send a learner message to an existing session asynchronously.
    pub fn send_message(&self, chat_id: String, text: String) {
        let Some(app) = self.current_app() else {
            let _ = self
                .tx
                .send(UiEvent::ActionError("Backend is still starting…".into()));
            return;
        };
        let tx = self.tx.clone();
        self.handle.spawn(async move {
            if let Err(err) = app.send_message(&chat_id, text).await {
                let _ = tx.send(UiEvent::ActionError(err.to_string()));
            }
        });
    }

    /// Submit an answer (or skip) to a pending question tool call asynchronously.
    pub fn answer_question(&self, chat_id: String, tool_call_id: String, answer: QuestionAnswer) {
        let Some(app) = self.current_app() else {
            let _ = self
                .tx
                .send(UiEvent::ActionError("Backend is still starting…".into()));
            return;
        };
        let tx = self.tx.clone();
        self.handle.spawn(async move {
            if let Err(err) = app.answer_question(&chat_id, &tool_call_id, answer).await {
                let _ = tx.send(UiEvent::ActionError(err.to_string()));
            }
        });
    }

    /// Retry a failed turn asynchronously.
    pub fn retry(&self, chat_id: String) {
        let Some(app) = self.current_app() else {
            return;
        };
        let tx = self.tx.clone();
        self.handle.spawn(async move {
            if let Err(err) = app.retry(&chat_id).await {
                let _ = tx.send(UiEvent::ActionError(err.to_string()));
            }
        });
    }

    /// Abort the currently running turn for a chat asynchronously.
    pub fn abort(&self, chat_id: String) {
        let Some(app) = self.current_app() else {
            return;
        };
        let tx = self.tx.clone();
        self.handle.spawn(async move {
            if let Err(err) = app.abort(&chat_id).await {
                let _ = tx.send(UiEvent::ActionError(err.to_string()));
            }
        });
    }

    /// Delete a chat from disk asynchronously.
    pub fn delete_chat(&self, chat_id: String) {
        let Some(app) = self.current_app() else {
            return;
        };
        let tx = self.tx.clone();
        self.handle.spawn(async move {
            if let Err(err) = app.delete_chat(&chat_id) {
                let _ = tx.send(UiEvent::ActionError(err.to_string()));
            }
        });
    }

    /// Rename a chat title on disk asynchronously.
    pub fn rename_chat(&self, chat_id: String, title: String) {
        let Some(app) = self.current_app() else {
            return;
        };
        let tx = self.tx.clone();
        self.handle.spawn(async move {
            if let Err(err) = app.rename_chat(&chat_id, &title).await {
                let _ = tx.send(UiEvent::ActionError(err.to_string()));
            }
        });
    }

    /// Update a chat's bound model and thinking level.
    pub fn set_chat_model(
        &self,
        chat_id: String,
        provider: String,
        id: String,
        thinking_level: Option<String>,
    ) {
        let Some(app) = self.current_app() else {
            return;
        };
        let tx = self.tx.clone();
        self.handle.spawn(async move {
            if let Err(err) = app.set_chat_model(&chat_id, &provider, &id, thinking_level.as_deref()).await
            {
                let _ = tx.send(UiEvent::ActionError(err.to_string()));
            }
        });
    }

    /// Fetch the Pi model catalog asynchronously.
    pub fn load_models(&self) {
        let Some(app) = self.current_app() else {
            let _ = self
                .tx
                .send(UiEvent::ModelsLoaded(Err("Backend is still starting…".into())));
            return;
        };
        let tx = self.tx.clone();
        self.handle.spawn(async move {
            let res = app.models().await.map_err(|e| e.to_string());
            let _ = tx.send(UiEvent::ModelsLoaded(res));
        });
    }

    /// Save a model slot (`"strong"`, `"cheap"`, `"vision"`) asynchronously.
    pub fn set_model_slot(
        &self,
        slot: String,
        provider: String,
        id: String,
        thinking_level: Option<String>,
    ) {
        let Some(app) = self.current_app() else {
            let _ = self
                .tx
                .send(UiEvent::SettingsError("Backend is still starting…".into()));
            return;
        };
        let tx = self.tx.clone();
        self.handle.spawn(async move {
            match app.set_model_slot(&slot, &provider, &id, thinking_level.as_deref()) {
                Ok(()) => {
                    let settings = app.settings_summary();
                    let appearance = app.appearance();
                    let _ = tx.send(UiEvent::SettingsUpdated {
                        settings,
                        appearance,
                        message: format!("Saved {slot} model: {provider}/{id}"),
                    });
                }
                Err(err) => {
                    let _ = tx.send(UiEvent::SettingsError(err.to_string()));
                }
            }
        });
    }

    /// Save or clear a provider API key asynchronously and refresh the model list.
    pub fn set_api_key(&self, env_var: String, value: Option<String>) {
        let Some(app) = self.current_app() else {
            let _ = self
                .tx
                .send(UiEvent::SettingsError("Backend is still starting…".into()));
            return;
        };
        let tx = self.tx.clone();
        self.handle.spawn(async move {
            let action = if value.is_some() { "Saved" } else { "Removed" };
            match app.set_api_key(&env_var, value).await {
                Ok(()) => {
                    let settings = app.settings_summary();
                    let appearance = app.appearance();
                    let _ = tx.send(UiEvent::SettingsUpdated {
                        settings,
                        appearance,
                        message: format!("{action} {env_var}"),
                    });
                    let models_res = app.models().await.map_err(|e| e.to_string());
                    let _ = tx.send(UiEvent::ModelsLoaded(models_res));
                }
                Err(err) => {
                    let _ = tx.send(UiEvent::SettingsError(err.to_string()));
                }
            }
        });
    }
}
