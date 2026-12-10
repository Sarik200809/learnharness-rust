//! Tokio runtime bridge for [`lh_server::App`].
//!
//! Runs a multi-threaded Tokio runtime on a dedicated background thread so the
//! GPUI main thread never blocks on Pi sidecar startup, model turns, or
//! provider calls. All backend notifications and async results arrive as
//! [`UiEvent`]s over an unbounded channel polled by GPUI's foreground executor.

use std::sync::{Arc, RwLock};
use std::thread;

use lh_core::question::QuestionAnswer;
use lh_core::settings::Settings;
use lh_server::local_stt::LocalSttStatus;
use lh_server::{
    App, AppConfig, AppError, AppEvent, Appearance, ChatSummary, ModelInfo, SessionView,
    SettingsSummary,
};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

use crate::dictation::{
    parakeet_model_ready, run_deepgram_forwarder, DictationSettleFailure, RecordingSnapshot,
    StreamCmd,
};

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
    /// A dictation run settled (batch transcription STT3a, or Deepgram
    /// streaming finish STT3b). The generation is the recorder run's;
    /// stale generations are discarded by the executor. Failures carry
    /// any finalized transcript a transport failure still delivers.
    DictationSettled {
        generation: u64,
        result: Result<String, DictationSettleFailure>,
    },
    // ─── graph UI (GUI2) ─── `App::graph_view()` fetch finished (Ok =
    // the raw payload `Value`, projected UI-side by
    // `crate::graph_view::project_graph_view`; Err = `AppError` text).
    // parity: `fetch("/api/graph")` (`graph-view.tsx:1113-1124`).
    GraphLoaded(Result<serde_json::Value, String>),
    // ─── STT4row ─── Parakeet model download/remove action finished
    // (Ok = the immediate status echo; Err = the backend `SttError`
    // message, or the oracle action-failure line while the backend is
    // still starting). Status polls are synchronous reads instead
    // (`parakeet_model_status` below), so they never travel this event.
    // parity: `fetch("/api/stt/local/model")`
    // (`components/settings/dictation-settings.tsx:116-132`).
    ParakeetModelLoaded(Result<LocalSttStatus, String>),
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

    /// Fresh recording-time dictation snapshot (STT3a): resolved engine +
    /// language/custom/Groq fields + key presence, read at record-start
    /// exactly like the oracle's `confirmRecordingConfig`
    /// (`components/dictation-preference.ts:108-113`). There is no
    /// `App::dictation_settings()` getter (read-only backend for STT3a),
    /// so the fields are derived from the sanitized record via
    /// `Settings::dictation()` — a first-boot absent record reads as the
    /// factory defaults. Parakeet readiness derives from
    /// `App::parakeet_model_status()` (STT4d gate). `None` while the
    /// backend is still starting.
    pub fn dictation_snapshot(&self) -> Option<RecordingSnapshot> {
        let app = self.current_app()?;
        let engine = app.dictation_engine();
        let summary = app.settings_summary();
        let dictation = match app.settings_record().and_then(|v| v.as_object().cloned()) {
            Some(map) => Settings(map).dictation(),
            None => Settings::default().dictation(),
        };
        let deepgram_key_present = summary.keys_present.iter().any(|k| k == "DEEPGRAM_API_KEY");
        Some(RecordingSnapshot {
            engine,
            language: dictation.language,
            custom_base_url: dictation.custom_base_url,
            custom_model: dictation.custom_model,
            groq_model: dictation.groq_model,
            deepgram_key_present,
            // ─── STT4d gate ───
            parakeet_model_ready: parakeet_model_ready(&app.parakeet_model_status()),
            keys_present: summary.keys_present,
        })
    }

    /// Batch-transcribe one recording asynchronously (STT3a stop path):
    /// `App::transcribe_batch` on the Tokio runtime, settle reported as
    /// [`UiEvent::DictationSettled`] with the TS-exact error message.
    /// The in-process call is not abortable; a cancel during transcription
    /// discards the result generation-side instead (executor law).
    pub fn transcribe_batch(
        &self,
        generation: u64,
        engine_id: String,
        config: serde_json::Value,
        pcm: Vec<u8>,
    ) {
        let tx = self.tx.clone();
        let Some(app) = self.current_app() else {
            let _ = tx.send(UiEvent::DictationSettled {
                generation,
                result: Err(DictationSettleFailure::new("Backend is still starting…")),
            });
            return;
        };
        self.handle.spawn(async move {
            let result = app
                .transcribe_batch(&engine_id, &config, pcm)
                .await
                .map_err(|e| DictationSettleFailure::new(e.message().to_string()));
            let _ = tx.send(UiEvent::DictationSettled { generation, result });
        });
    }

    /// Open a Deepgram streaming session and drive it from `rx` until it
    /// settles (STT3b). The spawn happens here — on the bridge's Tokio
    /// handle, exactly like every other async `App` method above — so
    /// `DeepgramSessionHandle::spawn`'s internal `tokio::spawn` runs
    /// inside the lh-server runtime, never on the GPUI thread. The
    /// forwarder reports the finish settlement once as
    /// [`UiEvent::DictationSettled`]; cancel/close reports nothing (the
    /// executor's generation bump already retired the run).
    pub fn start_deepgram_stream(&self, generation: u64, rx: UnboundedReceiver<StreamCmd>) {
        let tx = self.tx.clone();
        let Some(app) = self.current_app() else {
            let _ = tx.send(UiEvent::DictationSettled {
                generation,
                result: Err(DictationSettleFailure::new("Backend is still starting…")),
            });
            return;
        };
        self.handle.spawn(async move {
            match app.start_deepgram_session() {
                Ok(handle) => {
                    // Drive the concrete backend handle through the
                    // shared forwarder (never blocks the UI thread).
                    let tx2 = tx.clone();
                    run_deepgram_forwarder(rx, handle, move |result| {
                        let _ = tx2.send(UiEvent::DictationSettled { generation, result });
                    })
                    .await;
                }
                Err(e) => {
                    let _ = tx.send(UiEvent::DictationSettled {
                        generation,
                        result: Err(DictationSettleFailure::new(e.message().to_string())),
                    });
                }
            }
        });
    }

    /// Refresh the App-level warm Deepgram token in the background (TS
    /// `warmDeepgram()` after a Deepgram run settles, `dictation.tsx:212`).
    pub fn warm_deepgram(&self) {
        let Some(app) = self.current_app() else {
            return;
        };
        self.handle.spawn(async move {
            lh_server::stt::warm_deepgram_token(&app).await;
        });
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
            if let Err(err) = app
                .set_chat_model(&chat_id, &provider, &id, thinking_level.as_deref())
                .await
            {
                let _ = tx.send(UiEvent::ActionError(err.to_string()));
            }
        });
    }

    /// Fetch the Pi model catalog asynchronously.
    pub fn load_models(&self) {
        let Some(app) = self.current_app() else {
            let _ = self.tx.send(UiEvent::ModelsLoaded(Err(
                "Backend is still starting…".into()
            )));
            return;
        };
        let tx = self.tx.clone();
        self.handle.spawn(async move {
            let res = app.models().await.map_err(|e| e.to_string());
            let _ = tx.send(UiEvent::ModelsLoaded(res));
        });
    }

    // ─── graph UI (GUI2) ─── Fetch the home graph payload
    // (`App::graph_view()`, a fresh store read per call) on the Tokio
    // runtime and report as [`UiEvent::GraphLoaded`] — the same spawn +
    // UiEvent shape as [`Self::load_models`]; the sync store read runs
    // inside the spawned task exactly like the sync `App` calls in
    // `set_model_slot`. parity: `fetch("/api/graph")`
    // (`graph-view.tsx:1115`).
    pub fn fetch_graph(&self) {
        let Some(app) = self.current_app() else {
            let _ = self.tx.send(UiEvent::GraphLoaded(Err(
                "Backend is still starting…".into()
            )));
            return;
        };
        let tx = self.tx.clone();
        self.handle.spawn(async move {
            let res = app.graph_view().map_err(|e| e.to_string());
            let _ = tx.send(UiEvent::GraphLoaded(res));
        });
    }

    // ─── STT4row ─── Parakeet local-model status (sync read) and
    // download/remove actions (async, on this bridge's Tokio handle:
    // both `App` wrappers `tokio::spawn` internally, so neither may run
    // on the GPUI thread). The status read mirrors the oracle's 1 s
    // `GET /api/stt/local` poll (`dictation-settings.tsx:97-115`) over
    // the in-process `App::parakeet_model_status()` — a lock plus four
    // `lstat`s, the same read `dictation_snapshot` already makes
    // synchronously at record-start. `None` while the backend is still
    // starting; the settings poll maps that to the oracle poll-failure
    // line ("Could not check speech model", `:110`).
    // parity: learnharness/components/settings/dictation-settings.tsx:97-115 — spec spike parakeet §1.3
    pub fn parakeet_model_status(&self) -> Option<LocalSttStatus> {
        self.current_app().map(|a| a.parakeet_model_status())
    }

    /// Start the Parakeet model download fire-and-forget (oracle POST
    /// `/api/stt/local/model`, `dictation-settings.tsx:136`): the
    /// immediate status echo (or the `409` removal-in-progress message)
    /// returns as [`UiEvent::ParakeetModelLoaded`]; download failures
    /// themselves surface only in later status polls.
    /// parity: learnharness/components/settings/dictation-settings.tsx:116-125 — spec spike parakeet §1.3
    pub fn download_parakeet_model(&self) {
        let tx = self.tx.clone();
        let Some(app) = self.current_app() else {
            let _ = tx.send(UiEvent::ParakeetModelLoaded(Err(
                "Could not change speech model".into()
            )));
            return;
        };
        self.handle.spawn(async move {
            let res = app
                .parakeet_model_download()
                .map_err(|e| e.message().to_string());
            let _ = tx.send(UiEvent::ParakeetModelLoaded(res));
        });
    }

    /// Remove the Parakeet model — and, while a download runs, cancel
    /// it: the oracle's single button issues DELETE for both the
    /// downloading ("Cancel") and ready ("Remove") states
    /// (`dictation-settings.tsx:136-137`), and the backend removal
    /// aborts the active download (no `lastError` recorded for a user
    /// cancellation). Success echoes the missing status; filesystem
    /// failure carries the TS `500` string.
    /// parity: learnharness/components/settings/dictation-settings.tsx:136-137 — spec spike parakeet §1.3
    pub fn remove_parakeet_model(&self) {
        let tx = self.tx.clone();
        let Some(app) = self.current_app() else {
            let _ = tx.send(UiEvent::ParakeetModelLoaded(Err(
                "Could not change speech model".into()
            )));
            return;
        };
        self.handle.spawn(async move {
            let res = app
                .parakeet_model_remove()
                .await
                .map_err(|e| e.message().to_string());
            let _ = tx.send(UiEvent::ParakeetModelLoaded(res));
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
