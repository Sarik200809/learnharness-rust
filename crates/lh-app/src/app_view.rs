//! Root GPUI view (`LearnHarnessApp`) coordinating sidebar, Home, New Session,
//! Session view (top bar, transcript, floating dock, plan popup), Settings modal,
//! and backend event bridging.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

// ─── pan/zoom stage (PZWIRE) ───
use crate::mermaid_plugin::{
    bump_retry_attempt, new_retry_slot, retry_attempts_snapshot, retry_expanded_snapshot,
    stage_replay_element, toggle_retry_expanded, MermaidRetryCallback, MermaidRetryGlobal,
    MermaidRetrySlot, MermaidSourceToggleCallback,
};
use crate::stage::{
    bounds_snapshot, new_bounds_slot, stage_element, StageBoundsSlot, StageCallbacks, StageContent,
    StageKind, StageOpen, StageOpenCallback, StageOpenRequest,
};

// ─── planDAG ─── popup plan stage state + measure helpers.
use crate::plan_view::{popup_paint, GpuiLabelMeasure, PlanStage};

// ─── graph UI (GUI2) ───
use crate::graph_view::{project_graph_view, GraphCameraState, GraphScene}; // GCAM: camera state type
use serde_json::Value;

use gpui_kit::component::{
    h_flex,
    input::{InputEvent, InputState, TextareaState},
    v_flex,
};
use gpui_kit::{prelude::FluentBuilder as _, *};
use lh_server::{AppConfig, AppEvent, ChatSummary, ModelInfo, SessionView, SettingsSummary};

use crate::composer::render_session_dock_overlay;
use crate::dictation::DictationExecutor;
use crate::home::{render_home_screen, render_new_session_screen};
use crate::question_card::QuestionDraft;
use crate::runtime::{BackendBridge, UiEvent};
use crate::settings::{render_settings_modal, SettingsSection, SettingsView};
use crate::sidebar::render_sidebar;
use crate::theme::{sync_appearance, LhTheme};
use crate::transcript::{
    latest_unanswered_question, render_plan_popup, render_session_header, render_transcript,
};

/// Startup status of the in-process [`lh_server::App`].
#[derive(Debug, Clone)]
pub enum BackendStatus {
    Starting,
    Ready,
    Failed(String),
}

/// Active screen inside the main content pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    Home,
    NewSession { practice: bool },
    Chat(String),
}

/// Sidebar segmented session filter (`TEACHING | PRACTICE | ALL`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionKindFilter {
    Teach,
    Practice,
    All,
}

/// Startup options passed from CLI flags (used for `--smoke` and the screenshot harness).
#[derive(Debug, Clone, Default)]
pub struct LaunchOptions {
    pub smoke: bool,
    pub open_chat: Option<String>,
    pub new_session: Option<bool>, // Some(false)=teach, Some(true)=practice
    pub open_settings: bool,
    pub settings_section: Option<SettingsSection>,
}

const THINKING_CYCLE: &[&str] = &["off", "minimal", "low", "medium", "high"];

/// Top-level LearnHarness desktop view.
/// Mirrors `learnharness/components/sidebar.tsx` (`AppShell`) + `home.tsx` + `new-session.tsx` + `chat.tsx`.
pub struct LearnHarnessApp {
    pub bridge: BackendBridge,
    pub backend_status: BackendStatus,
    pub route: Route,
    pub sidebar_open: bool,
    pub sidebar_filter: SessionKindFilter,
    pub sidebar_search: Entity<InputState>,
    pub renaming_chat_id: Option<String>,
    pub rename_input: Entity<InputState>,
    pub home_practice_mode: bool,
    pub chats: Vec<ChatSummary>,
    pub session_view: Option<SessionView>,
    pub settings: SettingsSummary,
    pub cached_models: Vec<ModelInfo>,
    pub models_loading: bool,
    pub settings_view: Option<Entity<SettingsView>>,
    pub plan_popup_open: bool,
    // ─── planDAG ─── live popup pan/zoom stage (viewport + measured
    // bounds slot); None = closed or no plan. Oracle: `PlanPopup`
    // mount state (`plan-block.tsx:606-708`) — a fresh fit on every
    // open, refit on box change unless user-adjusted.
    pub plan_stage: Option<PlanStage>,
    // ─── pan/zoom stage (PZWIRE) ─── live stage state (viewport +
    // content + measured-bounds slot); None = closed. Oracle:
    // chat-page-owned overlay state (`session-overlay.tsx:24-28`).
    pub stage_open: Option<StageOpen>,
    // ─── polishD105 ─── mermaid error-card state, keyed by source hash
    // (`mermaid_plugin::source_hash`): Retry attempt counts (oracle
    // `setAttempt(a => a + 1)`, `md-blocks.tsx:149,176`) and expanded
    // source disclosures (oracle `<details>`, `mermaid-error.tsx:37-44`).
    // The state lives in a shared slot also registered as a gpui Global
    // at construction (`MermaidRetryGlobal::install` in `new`): plugin
    // construction runs during this view's render, where reading the
    // view entity panics — sites snapshot the Global slot instead
    // (see the polishD105 impl region below).
    pub mermaid_retry_state: MermaidRetrySlot,
    // ─── graph UI (GUI2) ─── phase-1 home graph canvas state (oracle:
    // `GraphView` mounted by `Home`, `components/home.tsx:192-199`;
    // snapshot state `graph-view.tsx:991`). `graph_scene` is the
    // `project_graph_view` projection of the last `GraphLoaded` Ok;
    // `graph_click_slot` carries node clicks from the component's
    // plain `Fn(String)` callback (no `&mut App` — see
    // `drain_graph_click`) to the ancestor `cx.listener` in `home.rs`.
    pub graph_scene: Option<GraphScene>,
    pub graph_selected: Option<String>,
    pub graph_error: Option<String>,
    pub graph_loading: bool,
    pub graph_click_slot: Arc<Mutex<Option<String>>>,
    /// Measured home-area bounds slot (stage measuring-canvas idiom,
    /// `crate::stage::StageBoundsSlot`) sizing the graph box.
    pub graph_bounds: StageBoundsSlot,
    // ─── graph camera (GCAM) ─── app-owned camera state (oracle:
    // renderer-held transform + `hasFit`, `graph-canvas.ts:591-603`)
    // and the graph container's own measured-bounds slot (wheel
    // focus + resize sync, stage measuring-canvas idiom). The camera
    // is transient per app session: the oracle persists per-device in
    // localStorage (`graph-view.tsx:128,1334-1337`) and lh-app has no
    // per-device KV seam yet (recorded deviation candidate).
    pub graph_camera: GraphCameraState,
    pub graph_canvas_bounds: StageBoundsSlot,
    pub composer_input: Entity<TextareaState>,
    /// STT3a dictation executor (RecorderMachine + capture + batch job);
    /// logic lives in `crate::dictation`, state lives here as the single
    /// window-wide owner (assessment §5 / spec 06 DictationService row).
    pub dictation: DictationExecutor,
    pub question_draft: Option<QuestionDraft>,
    pub action_error: Option<String>,
    pub transcript_scroll: ScrollHandle,
    /// Remaining frames to re-apply `scroll_to_bottom` after layout settles.
    scroll_bottom_frames: u8,
    // ─── dockG11 ─── dock fold machine + reserve + measured geometry.
    // Pure law in lh-core `dock_state`; this state is GPUI-side timing
    // (oracle `DockOverlay`, chat.tsx:2525-2885). `dock_folded` is the
    // fold bar state; stamps are ms on `dock_epoch`.
    pub dock_folded: bool,
    pub dock_epoch: std::time::Instant,
    pub dock_prev_question_key: Option<String>,
    pub dock_geometry_at_ms: Option<u64>,
    pub dock_growth_at_ms: Option<u64>,
    pub dock_expand_intent_at_ms: Option<u64>,
    /// Offered transcript reserve (block + 96, sticky while a question
    /// owns the dock); 0 = not yet measured (transcript falls back).
    pub dock_reserve_px: f64,
    /// Last block width/height read from the measuring slot (change
    /// stamps) and the monotonic transcript-content proxy for growth.
    pub dock_prev_block_w: f64,
    pub dock_prev_content_max: f64,
    /// Measuring-canvas slots (stage idiom): the session column
    /// (transcript viewport region) and the dock's solid block.
    pub dock_column_bounds: StageBoundsSlot,
    pub dock_block_bounds: StageBoundsSlot,
    // ─── /dockG11 ───
    // ─── QGW ─── adaptive question-layout measure cache (oracle
    // `measured` map, use-question-layout.ts:54-61): per-question
    // content measures reused only for the same content fingerprint;
    // the layout decision itself is recomputed arithmetically per frame
    // from the cached numbers. Interior mutex (stage-slot idiom) so the
    // render-time solve in composer can store on a miss.
    pub question_layout_cache: Arc<Mutex<crate::question_layout_gpui::QgwCache>>,
    /// Per-message agent thinking toggles (XORed with `LhTheme::expand_agent_thinking`).
    pub toggled_agent_thinking: HashSet<String>,
    /// Per-block user thinking toggles (XORed with `LhTheme::expand_user_thinking`).
    pub toggled_user_thinking: HashSet<String>,
    /// Answered quiz cards whose "Why" explanation is open.
    pub open_why: HashSet<String>,
    launch: LaunchOptions,
    launch_applied: bool,
    _subscriptions: Vec<Subscription>,
    _tasks: Vec<Task<()>>,
}

impl LearnHarnessApp {
    pub fn new(launch: LaunchOptions, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let config = AppConfig::from_env();
        let (bridge, mut event_rx) =
            BackendBridge::spawn(config).expect("failed to start Tokio runtime thread");

        let initial_route = if let Some(practice) = launch.new_session {
            Route::NewSession { practice }
        } else if let Some(chat_id) = launch.open_chat.clone() {
            Route::Chat(chat_id)
        } else {
            Route::Home
        };

        let placeholder = composer_placeholder_for(&initial_route, false, false);
        let composer_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(placeholder)
                .auto_grow(1, 6)
                .submit_on_enter(true)
        });

        let sidebar_search = cx.new(|cx| InputState::new(window, cx).placeholder("Search…"));
        let rename_input = cx.new(|cx| InputState::new(window, cx));

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe_in(
            &composer_input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { shift: false, .. } => {
                    this.handle_composer_enter(window, cx);
                }
                InputEvent::Change => cx.notify(),
                _ => {}
            },
        ));
        subscriptions.push(
            cx.subscribe(&sidebar_search, |_this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        );
        subscriptions.push(cx.subscribe_in(
            &rename_input,
            window,
            |this, _, event: &InputEvent, _window, cx| match event {
                InputEvent::PressEnter { .. } | InputEvent::Blur => {
                    this.commit_rename_chat(cx);
                }
                _ => {}
            },
        ));

        let mut tasks = Vec::new();

        // Poll backend UiEvents on GPUI's foreground executor without blocking UI.
        tasks.push(cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = event_rx.recv().await {
                let alive = this.update_in(cx, |app, window, cx| {
                    app.handle_ui_event(event, window, cx);
                });
                if alive.is_err() {
                    break;
                }
            }
        }));

        // Optional headless CI smoke mode: wait ~2s, report chat count, and exit.
        if launch.smoke {
            tasks.push(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(2)).await;

                for _ in 0..80 {
                    let settled = this
                        .read_with(cx, |app, _| {
                            !matches!(app.backend_status, BackendStatus::Starting)
                        })
                        .unwrap_or(true);
                    if settled {
                        break;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(100))
                        .await;
                }

                let outcome = this.read_with(cx, |app, _| match &app.backend_status {
                    BackendStatus::Ready => Ok(app.chats.len()),
                    BackendStatus::Failed(err) => Err(err.clone()),
                    BackendStatus::Starting => {
                        Err("timed out waiting for backend startup".to_string())
                    }
                });

                match outcome {
                    Ok(Ok(n)) => {
                        println!("SMOKE OK {n} chats");
                        let _ = cx.update(|cx| cx.quit());
                    }
                    Ok(Err(err)) => {
                        eprintln!("SMOKE ERR {err}");
                        std::process::exit(1);
                    }
                    Err(_) => {
                        std::process::exit(1);
                    }
                }
            }));
        }

        let mut app = Self {
            bridge,
            backend_status: BackendStatus::Starting,
            route: initial_route,
            sidebar_open: true,
            sidebar_filter: SessionKindFilter::All,
            sidebar_search,
            renaming_chat_id: None,
            rename_input,
            home_practice_mode: false,
            chats: Vec::new(),
            session_view: None,
            settings: SettingsSummary::default(),
            cached_models: Vec::new(),
            models_loading: false,
            settings_view: None,
            plan_popup_open: false,
            plan_stage: None,                      // ─── planDAG ───
            stage_open: None,                      // ─── pan/zoom stage (PZWIRE) ───
            mermaid_retry_state: new_retry_slot(), // ─── polishD105 ───
            // ─── graph UI (GUI2) ───
            graph_scene: None,
            graph_selected: None,
            graph_error: None,
            graph_loading: false,
            graph_click_slot: Arc::new(Mutex::new(None)),
            graph_bounds: new_bounds_slot(),
            // ─── graph camera (GCAM) ───
            graph_camera: GraphCameraState::new(),
            graph_canvas_bounds: new_bounds_slot(),
            composer_input,
            dictation: DictationExecutor::new(),
            question_draft: None,
            action_error: None,
            transcript_scroll: ScrollHandle::new(),
            scroll_bottom_frames: 0,
            // ─── dockG11 ───
            dock_folded: false,
            dock_epoch: std::time::Instant::now(),
            dock_prev_question_key: None,
            dock_geometry_at_ms: None,
            dock_growth_at_ms: None,
            dock_expand_intent_at_ms: None,
            dock_reserve_px: 0.0,
            dock_prev_block_w: 0.0,
            dock_prev_content_max: 0.0,
            dock_column_bounds: new_bounds_slot(),
            dock_block_bounds: new_bounds_slot(),
            // ─── /dockG11 ───
            question_layout_cache: Arc::new(Mutex::new(
                crate::question_layout_gpui::QgwCache::new(),
            )), // ─── QGW ───
            toggled_agent_thinking: HashSet::new(),
            toggled_user_thinking: HashSet::new(),
            open_why: HashSet::new(),
            launch,
            launch_applied: false,
            _subscriptions: subscriptions,
            _tasks: tasks,
        };

        // ─── polishD105 ─── register this app's retry slot as the
        // process-wide Global before any render can snapshot it
        // (install-once; see MermaidRetryGlobal).
        MermaidRetryGlobal::install(cx, app.mermaid_retry_state.clone());

        if app.launch.open_settings {
            let section = app
                .launch
                .settings_section
                .unwrap_or(SettingsSection::Providers);
            app.open_settings_section(section, window, cx);
        }

        app
    }

    fn active_chat_id(&self) -> Option<&str> {
        match &self.route {
            Route::Chat(id) => Some(id.as_str()),
            _ => None,
        }
    }

    fn handle_ui_event(&mut self, event: UiEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            UiEvent::Ready {
                chats,
                settings,
                appearance,
            } => {
                self.backend_status = BackendStatus::Ready;
                self.chats = chats;
                self.settings = settings.clone();
                sync_appearance(&appearance, cx);

                if let Some(sv) = self.settings_view.as_ref() {
                    sv.update(cx, |view, cx| {
                        view.set_settings_updated(settings, String::new(), cx);
                    });
                }

                if !self.launch_applied {
                    self.launch_applied = true;
                    if let Route::Chat(chat_id) = self.route.clone() {
                        self.select_chat(chat_id, window, cx);
                    }
                    if self.launch.open_settings {
                        self.models_loading = true;
                        self.bridge.load_models();
                    }
                }
                // ─── graph UI (GUI2) ─── oracle fetches the graph on
                // mount (`graph-view.tsx:1113-1124`); when Home is the
                // initial route, Ready is this app's mount.
                if matches!(self.route, Route::Home) {
                    self.request_graph_fetch(cx);
                }
                cx.notify();
            }
            UiEvent::StartFailed(err) => {
                self.backend_status = BackendStatus::Failed(err);
                cx.notify();
            }
            UiEvent::AppEvent(app_event) => match app_event {
                AppEvent::ChatsChanged => {
                    self.refresh_chat_list(window, cx);
                    // ─── graph UI (GUI2) ─── deletion seam: Rust
                    // deletions emit `ChatsChanged` (`deletion.rs`);
                    // the oracle's analogue is the `lh:graph-revision`
                    // announcement refetching the snapshot
                    // (`graph-view.tsx:1226-1233`). Home-only; a
                    // redundant fetch is free (oracle doctrine there).
                    if matches!(self.route, Route::Home) {
                        self.request_graph_fetch(cx);
                    }
                }
                AppEvent::TurnStarted { chat_id } => {
                    if self.active_chat_id() == Some(chat_id.as_str()) {
                        self.refresh_active_view(window, cx);
                    }
                }
                AppEvent::Streaming { chat_id, text } => {
                    if self.active_chat_id() == Some(chat_id.as_str()) {
                        if let Some(view) = self.session_view.as_mut() {
                            view.running = true;
                            view.streaming = Some(text);
                            cx.notify();
                        } else {
                            self.refresh_active_view(window, cx);
                        }
                    }
                }
                AppEvent::Updated { chat_id } | AppEvent::RecordChanged { chat_id } => {
                    if self.active_chat_id() == Some(chat_id.as_str()) {
                        self.refresh_active_view(window, cx);
                    }
                }
                AppEvent::TurnSettled { chat_id, error: _ } => {
                    self.refresh_chat_list(window, cx);
                    if self.active_chat_id() == Some(chat_id.as_str()) {
                        self.refresh_active_view(window, cx);
                    }
                }
                AppEvent::CompactionChanged { chat_id, .. } => {
                    if self.active_chat_id() == Some(chat_id.as_str()) {
                        self.refresh_active_view(window, cx);
                    }
                }
                AppEvent::JobsChanged { chat_id } => {
                    if self.active_chat_id() == Some(chat_id.as_str()) {
                        self.refresh_active_view(window, cx);
                    }
                }
                AppEvent::ExtractionChanged { chat_id, running } => {
                    if self.active_chat_id() == Some(chat_id.as_str()) {
                        self.refresh_active_view(window, cx);
                    }
                    // ─── graph UI (GUI2) ─── a finished extraction run
                    // is the oracle's "run left the feed ⇒ refetch"
                    // (`graph-view.tsx:1143-1168`, pushed via
                    // `activity-changed` since the 2s poll retired);
                    // `ExtractionChanged{running:false}` is that
                    // finish. Home-only: entering Home refetches anyway.
                    if !running && matches!(self.route, Route::Home) {
                        self.request_graph_fetch(cx);
                    }
                }
                AppEvent::SideChatsChanged { chat_id } => {
                    if self.active_chat_id() == Some(chat_id.as_str()) {
                        self.refresh_active_view(window, cx);
                    }
                }
                // ─── graph UI (GUI2) ─── `sources-changed` /
                // plugin-worker `activity-changed` (TS bus parity):
                // the oracle refetches the source directory / dock;
                // here the Home graph snapshot carries both. Home-only.
                AppEvent::SourcesChanged | AppEvent::ActivityChanged => {
                    if matches!(self.route, Route::Home) {
                        self.request_graph_fetch(cx);
                    }
                }
            },
            UiEvent::Resync => {
                self.refresh_chat_list(window, cx);
                self.refresh_active_view(window, cx);
                // ─── graph UI (GUI2) ─── resync heals missed events
                // (oracle `useServerResync` re-reads pipeline status,
                // `graph-view.tsx:1184`); on Home, re-read the graph too.
                if matches!(self.route, Route::Home) {
                    self.request_graph_fetch(cx);
                }
            }
            UiEvent::ChatCreated(chat_id) => {
                self.action_error = None;
                self.refresh_chat_list(window, cx);
                self.select_chat(chat_id, window, cx);
            }
            UiEvent::ActionError(err) => {
                self.action_error = Some(err);
                if let Some(draft) = self.question_draft.as_mut() {
                    draft.submitting = false;
                }
                cx.notify();
            }
            UiEvent::ModelsLoaded(result) => {
                self.models_loading = false;
                if let Ok(list) = &result {
                    self.cached_models = list.clone();
                }
                if let Some(sv) = self.settings_view.as_ref() {
                    sv.update(cx, |view, cx| {
                        view.set_models(result, cx);
                    });
                }
                cx.notify();
            }
            UiEvent::SettingsUpdated {
                settings,
                appearance,
                message,
            } => {
                self.settings = settings.clone();
                sync_appearance(&appearance, cx);
                if let Some(sv) = self.settings_view.as_ref() {
                    sv.update(cx, |view, cx| {
                        view.set_settings_updated(settings, message, cx);
                    });
                }
                cx.notify();
            }
            UiEvent::SettingsError(err) => {
                if let Some(sv) = self.settings_view.as_ref() {
                    sv.update(cx, |view, cx| {
                        view.set_settings_error(err, cx);
                    });
                }
                cx.notify();
            }
            UiEvent::DictationSettled { generation, result } => {
                self.handle_dictation_settled(generation, result, window, cx);
            }
            // ─── STT4row ─── Parakeet download/remove action result:
            // forward to the settings view (the poll's home), mirroring
            // `ModelsLoaded`. parity:
            // learnharness/components/settings/dictation-settings.tsx:125
            UiEvent::ParakeetModelLoaded(result) => {
                if let Some(sv) = self.settings_view.as_ref() {
                    sv.update(cx, |view, cx| {
                        view.set_parakeet_model(result, cx);
                    });
                }
                cx.notify();
            }
            // ─── graph UI (GUI2) ─── apply the fetch result (pure
            // transition in `graph_apply_loaded`); notify so Home
            // repaints the scene / empty-state / error line.
            UiEvent::GraphLoaded(result) => {
                graph_apply_loaded(
                    &mut self.graph_scene,
                    &mut self.graph_selected,
                    &mut self.graph_error,
                    &mut self.graph_loading,
                    result,
                );
                cx.notify();
            }
        }
    }

    fn sync_composer_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let practice_pause = self
            .session_view
            .as_ref()
            .map(|v| v.practice_pause)
            .unwrap_or(false);
        let ph = composer_placeholder_for(&self.route, self.home_practice_mode, practice_pause);
        self.composer_input.update(cx, |input, cx| {
            input.set_placeholder(ph, window, cx);
        });
    }

    fn refresh_chat_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Ok(list) = self.bridge.list_chats() {
            self.chats = list;
            if let Some(active) = self.active_chat_id().map(str::to_string) {
                if !self.chats.iter().any(|c| c.id == active) {
                    self.route = Route::Home;
                    self.session_view = None;
                    self.question_draft = None;
                    self.plan_popup_open = false;
                }
            }
            self.sync_question_draft(window, cx);
            cx.notify();
        }
    }

    fn refresh_active_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chat_id) = self.active_chat_id().map(str::to_string) else {
            return;
        };
        match self.bridge.view(&chat_id) {
            Ok(view) => {
                self.session_view = Some(view);
                self.sync_question_draft(window, cx);
                self.sync_composer_placeholder(window, cx);
                self.scroll_bottom_frames = 3;
                self.transcript_scroll.scroll_to_bottom();
                cx.notify();
            }
            Err(err) => {
                tracing::warn!(chat_id = %chat_id, error = %err, "failed to load session view");
            }
        }
    }

    fn sync_question_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let latest = self
            .session_view
            .as_ref()
            .and_then(latest_unanswered_question)
            .cloned();

        match latest {
            Some(q) => {
                let needs_new = self
                    .question_draft
                    .as_ref()
                    .map(|d| d.tool_call_id != q.tool_call_id)
                    .unwrap_or(true);
                if needs_new {
                    // ─── C5 reveal (C5R) ─── arrival law inputs
                    // (chat.tsx:2564-2570): a draft replaced while a
                    // previous question draft existed = the new check
                    // queued behind a question (arrives open+revealed);
                    // phase = the session's current phase, the pending
                    // question's phase (chat.tsx:647-650).
                    let was_question = self.question_draft.is_some();
                    let phase = self
                        .session_view
                        .as_ref()
                        .map(|v| v.phase)
                        .unwrap_or("probe");
                    self.question_draft = Some(QuestionDraft::new(
                        q.tool_call_id.clone(),
                        &q,
                        phase,
                        was_question,
                        window,
                        cx,
                    ));
                }
            }
            None => {
                self.question_draft = None;
            }
        }
    }

    /// Navigate to Home (`/`).
    pub fn go_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Navigation cancels dictation without appending elsewhere.
        self.dictation.cancel();
        self.route = Route::Home;
        self.session_view = None;
        self.question_draft = None;
        self.plan_popup_open = false;
        self.action_error = None;
        // ─── graph UI (GUI2) ─── entering Home refetches the graph
        // (oracle mounts `GraphView` fresh per Home visit,
        // `home.tsx:192-199` + fetch effect `graph-view.tsx:1113`).
        self.request_graph_fetch(cx);
        self.sync_composer_placeholder(window, cx);
        cx.notify();
    }

    /// Navigate to New Session draft (`/chat/new` or `/chat/new?mode=practice`).
    pub fn open_new_session(
        &mut self,
        practice: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dictation.cancel();
        self.route = Route::NewSession { practice };
        self.session_view = None;
        self.question_draft = None;
        self.plan_popup_open = false;
        self.action_error = None;
        self.sync_composer_placeholder(window, cx);
        self.composer_input.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Switch the Home screen's `TEACH | PRACTICE` mode pill.
    pub fn set_home_practice_mode(
        &mut self,
        practice: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.home_practice_mode = practice;
        self.sync_composer_placeholder(window, cx);
        cx.notify();
    }

    /// Open an existing session from the sidebar.
    pub fn select_chat(&mut self, chat_id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.dictation.cancel();
        self.route = Route::Chat(chat_id);
        self.plan_popup_open = false;
        self.action_error = None;
        self.refresh_active_view(window, cx);
    }

    /// Start inline renaming of a sidebar session row.
    pub fn begin_rename_chat(
        &mut self,
        chat_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_title = self
            .chats
            .iter()
            .find(|c| c.id == chat_id)
            .map(|c| c.title.clone())
            .unwrap_or_default();
        self.renaming_chat_id = Some(chat_id);
        self.rename_input.update(cx, |input, cx| {
            input.set_value(current_title, window, cx);
        });
        self.rename_input.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Commit inline sidebar rename.
    pub fn commit_rename_chat(&mut self, cx: &mut Context<Self>) {
        let Some(chat_id) = self.renaming_chat_id.take() else {
            return;
        };
        let next = self.rename_input.read(cx).value().trim().to_string();
        if !next.is_empty() {
            self.bridge.rename_chat(chat_id, next);
        }
        cx.notify();
    }

    /// Delete a session via sidebar context menu.
    pub fn delete_chat(&mut self, chat_id: String, cx: &mut Context<Self>) {
        self.action_error = None;
        if self.active_chat_id() == Some(chat_id.as_str()) {
            self.dictation.cancel();
            self.route = Route::Home;
            self.session_view = None;
            self.question_draft = None;
            self.plan_popup_open = false;
        }
        self.bridge.delete_chat(chat_id);
        cx.notify();
    }

    /// Enter in composer: send text, or in practice pause with empty composer request next problem.
    pub fn handle_composer_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text_empty = self.composer_input.read(cx).value().trim().is_empty();
        let practice_pause = self
            .session_view
            .as_ref()
            .map(|v| v.practice_pause && !v.running)
            .unwrap_or(false);
        if text_empty && practice_pause && matches!(self.route, Route::Chat(_)) {
            self.send_next_problem(window, cx);
        } else {
            self.submit_composer(window, cx);
        }
    }

    /// Practice pause: ask the practice agent for the next problem.
    pub fn send_next_problem(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(chat_id) = self.active_chat_id().map(str::to_string) {
            self.action_error = None;
            self.bridge
                .send_message(chat_id, "Next problem".to_string());
            cx.notify();
        }
    }

    /// Submit text from the bottom composer (creates a chat or appends a
    /// turn). Finish-before-submit (STT3b): while a dictation run for the
    /// composer is active, the submit waits for its settle — the
    /// transcript lands in the field first, then the settle handler
    /// re-enters here and this reads the updated value (oracle
    /// `finishFor`, `dictation.tsx:315`; continuations tests). A failed
    /// settle aborts the gated submit and retains the draft.
    pub fn submit_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.backend_status, BackendStatus::Ready) {
            return;
        }
        if self
            .session_view
            .as_ref()
            .and_then(latest_unanswered_question)
            .is_some()
        {
            return;
        }
        match self.dictation.begin_finish_for_submit() {
            crate::dictation::SubmitGate::Proceed => {
                self.submit_composer_now(window, cx);
            }
            crate::dictation::SubmitGate::Wait(job) => {
                if let Some(job) = job {
                    self.dispatch_batch_job(job);
                }
                cx.notify();
            }
        }
    }

    /// The actual send, guards already checked by [`Self::submit_composer`]
    /// (dictation idle — either it never ran or its settle landed and any
    /// transcript is already in the field).
    fn submit_composer_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.composer_input.read(cx).value().to_string();
        let text = raw.trim().to_string();
        if text.is_empty() {
            return;
        }

        self.action_error = None;
        self.composer_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });

        match &self.route {
            Route::Chat(chat_id) => {
                self.bridge.send_message(chat_id.clone(), text);
            }
            Route::NewSession { practice } => {
                self.bridge.create_chat(*practice, text);
            }
            Route::Home => {
                self.bridge.create_chat(self.home_practice_mode, text);
            }
        }
        cx.notify();
    }

    /// Cycle thinking level on the stats bar pill (session settings or Strong slot).
    pub fn cycle_thinking_level(&mut self, cx: &mut Context<Self>) {
        let active_chat = self.active_chat_id().map(str::to_string);
        let current = self
            .session_view
            .as_ref()
            .and_then(|v| v.session_model.clone())
            .or_else(|| self.settings.strong.clone());
        let Some((provider, id, level)) = current else {
            return;
        };
        let cur = level.as_deref().unwrap_or("off");
        let idx = THINKING_CYCLE.iter().position(|&l| l == cur).unwrap_or(0);
        let next = THINKING_CYCLE[(idx + 1) % THINKING_CYCLE.len()].to_string();
        if let Some(chat_id) = active_chat {
            self.bridge
                .set_chat_model(chat_id, provider, id, Some(next));
        } else {
            self.bridge
                .set_model_slot("strong".into(), provider, id, Some(next));
        }
        cx.notify();
    }

    /// Abort the active chat's running turn.
    pub fn abort_active_chat(&mut self, cx: &mut Context<Self>) {
        if let Some(chat_id) = self.active_chat_id().map(str::to_string) {
            self.bridge.abort(chat_id);
            cx.notify();
        }
    }

    /// Retry the active chat's last failed turn.
    pub fn retry_active_chat(&mut self, cx: &mut Context<Self>) {
        if let Some(chat_id) = self.active_chat_id().map(str::to_string) {
            self.action_error = None;
            self.bridge.retry(chat_id);
            cx.notify();
        }
    }

    /// Toggle an option on the active question card.
    pub fn toggle_question_option(
        &mut self,
        opt_index: usize,
        multi_select: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.question_draft.as_mut() else {
            return;
        };
        if draft.submitting {
            return;
        }
        draft.dont_know = false;
        if multi_select {
            if let Some(pos) = draft.selected.iter().position(|&i| i == opt_index) {
                draft.selected.remove(pos);
            } else {
                draft.selected.push(opt_index);
                draft.selected.sort_unstable();
            }
        } else {
            draft.other_selected = false;
            draft.selected = vec![opt_index];
        }
        cx.notify();
    }

    /// Toggle "I don't know" on the active question card.
    pub fn toggle_question_dont_know(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.question_draft.as_mut() else {
            return;
        };
        if draft.submitting {
            return;
        }
        draft.dont_know = !draft.dont_know;
        if draft.dont_know {
            draft.selected.clear();
            draft.other_selected = false;
        }
        cx.notify();
    }

    /// Submit the active unanswered question.
    pub fn submit_active_question(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(chat_id) = self.active_chat_id().map(str::to_string) else {
            return;
        };
        let Some(q) = self
            .session_view
            .as_ref()
            .and_then(latest_unanswered_question)
            .cloned()
        else {
            return;
        };
        let Some(draft) = self.question_draft.as_mut() else {
            return;
        };
        if !draft.can_submit(&q, cx) {
            return;
        }
        // ─── DICTDOCK ─── finish-before-submit for the dock
        // destination (question-dock.tsx:547-559): a dictation run
        // targeting this draft's thinking/answer field finishes
        // first — the settle appends, then re-enters here and the
        // answer is built from the flushed field. Wrong-destination
        // runs (composer/reading) proceed at once, untouched
        // (`finishFor` law, dictation.tsx:315).
        let dock_destination = crate::dictation::destination_for_question_state(
            draft.reveal_pending(),
            draft.text_mode,
        );
        match self
            .dictation
            .begin_finish_for_question_submit(dock_destination)
        {
            crate::dictation::SubmitGate::Proceed => {}
            crate::dictation::SubmitGate::Wait(job) => {
                if let Some(job) = job {
                    self.dispatch_batch_job(job);
                }
                cx.notify();
                return;
            }
        }
        let answer = draft.build_answer(&q, cx);
        draft.submitting = true;
        self.action_error = None;
        self.bridge.answer_question(chat_id, q.tool_call_id, answer);
        cx.notify();
    }

    /// Open the Settings modal on the default (Providers) section.
    pub fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings_section(SettingsSection::Providers, window, cx);
    }

    /// Open the Settings modal on a specific section.
    pub fn open_settings_section(
        &mut self,
        section: SettingsSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings = self.bridge.settings_summary();
        if matches!(self.backend_status, BackendStatus::Ready) {
            self.models_loading = true;
            self.bridge.load_models();
        }
        let bridge = self.bridge.clone();
        let settings = self.settings.clone();
        let models = self.cached_models.clone();
        let loading = self.models_loading;
        let entity =
            cx.new(|cx| SettingsView::new(bridge, section, settings, models, loading, window, cx));
        self.settings_view = Some(entity);
        cx.notify();
    }

    /// Close the Settings modal.
    pub fn close_settings(&mut self, cx: &mut Context<Self>) {
        self.settings_view = None;
        cx.notify();
    }
}

fn composer_placeholder_for(
    route: &Route,
    home_practice: bool,
    practice_pause: bool,
) -> &'static str {
    match route {
        Route::Home => {
            if home_practice {
                "What do you want to practice?"
            } else {
                "What do you want to learn?"
            }
        }
        Route::NewSession { practice } => {
            if *practice {
                "What do you want to practice?"
            } else {
                "What do you want to learn?"
            }
        }
        Route::Chat(_) => {
            if practice_pause {
                "Ask anything, or press Enter for the next one."
            } else {
                "Ask, answer, or steer the lesson…"
            }
        }
    }
}

// ─── pan/zoom stage (PZWIRE) ────────────────────────────────────────
// Live wiring for `crate::stage`: open/close state, the WeakEntity
// callback injected into every mermaid plugin, and the overlay
// element. Oracle: `components/session-overlay.tsx` (chat page owns
// open state, `:24-28`; Esc/X close via interaction layer,
// `:145-148`; wheel `:185-194`; drag `:200-225`; step/fit `:226-234`).
impl LearnHarnessApp {
    /// Stage-open callback for mermaid plugin construction sites:
    /// updates this view from the plugin's `&mut App` (plugin render
    /// has no view Context — deviation D105 seam).
    pub fn stage_open_callback(cx: &Context<Self>) -> StageOpenCallback {
        let weak = cx.entity().downgrade();
        Arc::new(move |request, app| {
            let _ = weak.update(app, |this, cx| this.open_stage(request, cx));
        })
    }

    /// Open the stage on a request (degenerate boxes refused by
    /// `StageOpen::from_request`, no-op otherwise).
    pub fn open_stage(&mut self, request: StageOpenRequest, cx: &mut Context<Self>) {
        if let Some(open) = StageOpen::from_request(request) {
            self.stage_open = Some(open);
            cx.notify();
        }
    }

    /// Close the stage (X button / Esc while dictation idle).
    /// TS: `onClose` (`session-overlay.tsx:129,257`).
    pub fn close_stage(&mut self, cx: &mut Context<Self>) {
        if self.stage_open.take().is_some() {
            cx.notify();
        }
    }

    /// Feed measured bounds into the viewport (ResizeObserver →
    /// refit unless user-adjusted, `session-overlay.tsx:153-180`).
    fn sync_stage_size(&mut self) {
        if let Some(open) = self.stage_open.as_mut() {
            open.sync_size();
        }
    }

    // ─── polishD105 ─── mermaid error-card Retry + source disclosure.
    // The plugin's `render` sees only `&mut App` (deviation D105 seam,
    // discharged here by the StageOpenCallback injection pattern):
    // construction sites in transcript.rs/question_card.rs call
    // `mermaid_retry_callback(cx)` + `mermaid_retry_attempts_snapshot(cx)`
    // (+ the source-toggle pair) and chain them via
    // `MermaidPlugin::with_retry` / `with_source_toggle`. The callbacks
    // carry the diagram's source hash.
    //
    // Render-safety (production panic fix): plugin construction runs
    // *during* this view's render, when GPUI forbids reading the view
    // entity ("cannot read LearnHarnessApp while it is already being
    // updated"). So no snapshot path touches the entity: the counts/set
    // live in the shared [`MermaidRetrySlot`] registered once as a gpui
    // Global at construction (`MermaidRetryGlobal::install` in `new`),
    // snapshots clone from that slot (LhTheme::global precedent,
    // `theme.rs:75-81`), and the click callbacks bump the slot then
    // notify through the captured WeakEntity (deferred update, the
    // stage-callback pattern — dispatch-time, never render-time).
    // parity: oracle `retry={() => setAttempt((a) => a + 1)}`
    // (`components/md-blocks.tsx:176`, overlay twin
    // `session-overlay.tsx:279`) re-executes the render memo
    // (`md-blocks.tsx:153-158`); `<details>` disclosure
    // (`components/mermaid-error.tsx:37-44`).

    /// The slot render-time snapshots and click bumps both target: the
    /// registered Global slot when present (the common case — same Arc
    /// as `self.mermaid_retry_state`), else this app's own slot.
    fn mermaid_retry_slot(&self, cx: &App) -> MermaidRetrySlot {
        MermaidRetryGlobal::slot(cx).unwrap_or_else(|| self.mermaid_retry_state.clone())
    }

    /// Retry callback for mermaid plugin construction sites: bumps the
    /// attempt count for the clicked diagram's source hash and notifies
    /// (the next frame's plugin snapshot re-attempts the render,
    /// bypassing the wrapper cache — see `mermaid_plugin`).
    /// `cx.entity().downgrade()` at construction is render-safe (handle
    /// clone only — stage_open_callback precedent at the same sites);
    /// the update itself runs at click dispatch, never during render.
    pub fn mermaid_retry_callback(cx: &Context<Self>) -> MermaidRetryCallback {
        let weak = cx.entity().downgrade();
        Arc::new(move |hash, app| {
            let _ = weak.update(app, |this, cx| this.bump_mermaid_retry(hash, cx));
        })
    }

    /// One Retry bump (oracle `setAttempt((a) => a + 1)`): increments
    /// the shared slot render-time snapshots read from.
    pub fn bump_mermaid_retry(&mut self, hash: u64, cx: &mut Context<Self>) {
        let slot = self.mermaid_retry_slot(cx);
        bump_retry_attempt(&slot, hash);
        cx.notify();
    }

    /// Snapshot of current attempt counts for plugin construction.
    /// Render-safe: reads the registered Global slot only — never the
    /// view entity (which is being updated while sites construct
    /// plugins). Empty when no slot is registered (pre-construction).
    pub fn mermaid_retry_attempts_snapshot(cx: &Context<Self>) -> HashMap<u64, u32> {
        MermaidRetryGlobal::slot(cx)
            .map(|slot| retry_attempts_snapshot(&slot))
            .unwrap_or_default()
    }

    /// Source-disclosure toggle callback (oracle `<details>` summary):
    /// flips the clicked diagram's hash in the expanded set and notifies.
    pub fn mermaid_source_toggle_callback(cx: &Context<Self>) -> MermaidSourceToggleCallback {
        let weak = cx.entity().downgrade();
        Arc::new(move |hash, app| {
            let _ = weak.update(app, |this, cx| this.toggle_mermaid_source(hash, cx));
        })
    }

    /// Flip one source's disclosure state in the shared slot.
    pub fn toggle_mermaid_source(&mut self, hash: u64, cx: &mut Context<Self>) {
        let slot = self.mermaid_retry_slot(cx);
        toggle_retry_expanded(&slot, hash);
        cx.notify();
    }

    /// Snapshot of expanded-source hashes for plugin construction.
    /// Render-safe for the same reason as the attempts snapshot.
    pub fn mermaid_expanded_sources_snapshot(cx: &Context<Self>) -> HashSet<u64> {
        MermaidRetryGlobal::slot(cx)
            .map(|slot| retry_expanded_snapshot(&slot))
            .unwrap_or_default()
    }

    /// Build the overlay element from live state, syncing measured
    /// size first (the measuring canvas scheduled this render via a
    /// deferred one-frame notify; see `stage_element` docs).
    fn render_stage_overlay(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let lh = LhTheme::global(cx).clone();
        let open = self.stage_open.as_mut()?;
        open.sync_size();

        let weak = cx.entity().downgrade();
        let close_weak = weak.clone();
        let step_weak = weak.clone();
        let fit_weak = weak.clone();
        let wheel_weak = weak.clone();
        let down_weak = weak.clone();
        let move_weak = weak.clone();
        let end_weak = weak.clone();
        let measure_weak = weak.clone();
        let callbacks = StageCallbacks {
            on_close: Arc::new(move |app| {
                let _ = close_weak.update(app, |this, cx| this.close_stage(cx));
            }),
            on_step: Arc::new(move |factor, app| {
                let _ = step_weak.update(app, |this, cx| {
                    if let Some(open) = this.stage_open.as_mut() {
                        open.viewport.step_zoom(factor);
                    }
                    cx.notify();
                });
            }),
            on_fit: Arc::new(move |app| {
                let _ = fit_weak.update(app, |this, cx| {
                    if let Some(open) = this.stage_open.as_mut() {
                        open.viewport.fit();
                    }
                    cx.notify();
                });
            }),
            on_wheel: Arc::new(move |fx, fy, dy, line_mode, app| {
                let _ = wheel_weak.update(app, |this, cx| {
                    this.sync_stage_size();
                    if let Some(open) = this.stage_open.as_mut() {
                        open.viewport.on_wheel_delta(fx, fy, dy, line_mode);
                    }
                    cx.notify();
                });
            }),
            on_drag_start: Arc::new(move |x, y, app| {
                let _ = down_weak.update(app, |this, cx| {
                    let started = this
                        .stage_open
                        .as_mut()
                        .map(|open| open.viewport.drag_start(x, y))
                        .unwrap_or(false);
                    if started {
                        cx.notify();
                    }
                });
            }),
            on_drag_move: Arc::new(move |x, y, app| {
                let _ = move_weak.update(app, |this, cx| {
                    if let Some(open) = this.stage_open.as_mut() {
                        if open.viewport.is_panning() {
                            open.viewport.drag_move(x, y);
                            cx.notify();
                        }
                    }
                });
            }),
            on_drag_end: Arc::new(move |app| {
                let _ = end_weak.update(app, |this, cx| {
                    if let Some(open) = this.stage_open.as_mut() {
                        if open.viewport.is_panning() {
                            open.viewport.drag_end();
                            cx.notify();
                        }
                    }
                });
            }),
            measure_bounds: Some(open.bounds.clone()),
            // Bounds changed during prepaint: defer the notify to
            // after the frame (never notify mid-paint), exactly once
            // per change — the next prepaint sees equal bounds and
            // stays silent, so size feedback converges.
            on_measure_changed: Arc::new(move |window, _app| {
                let weak = measure_weak.clone();
                window.on_next_frame(move |_, cx| {
                    let _ = weak.update(cx, |_, cx| cx.notify());
                });
            }),
        };

        let child = match &open.content {
            StageContent::Diagram { plan, prose_font } => {
                stage_replay_element(plan, prose_font.clone())
            }
        };
        Some(stage_element(
            child,
            &open.viewport,
            StageKind::Diagram,
            &lh,
            &callbacks,
        ))
    }
}

// ─── planDAG ────────────────────────────────────────────────────────
// Live popup pan/zoom wiring for crate::plan_view: stage sync (fresh
// fit per open, refit on box change, measured-size feedback) and the
// WeakEntity-backed viewport callbacks transcript.rs invokes. Oracle:
// `PlanPopup` pan/zoom (`plan-block.tsx:606-708`) over the shared
// fit-floor law in lh_core::pan_zoom (ZOOM_MAX=4 included).
impl LearnHarnessApp {
    /// Sync the popup stage with the render's plan/box + measured
    /// size. Closed popup (or a plan-less session) drops the stage,
    /// so every open starts from the oracle's fresh fit
    /// (`plan-block.tsx:630-650`); an open popup refits on box change
    /// unless the user adjusted (`StageViewport::set_box`).
    fn sync_plan_popup_stage(&mut self, cx: &mut Context<Self>) {
        if !self.plan_popup_open {
            self.plan_stage = None;
            return;
        }
        let Some(view) = self.session_view.as_ref() else {
            self.plan_stage = None;
            return;
        };
        if view.plan_nodes.is_empty() {
            self.plan_stage = None;
            return;
        }
        let lh = LhTheme::global(cx).clone();
        let measure = GpuiLabelMeasure::new(cx, &lh.prose_font);
        let paint = popup_paint(view, &measure);
        let box_size = lh_core::pan_zoom::Size {
            w: paint.box_w,
            h: paint.box_h,
        };
        match self.plan_stage.as_mut() {
            Some(stage) => {
                if stage.viewport.box_size() != box_size {
                    stage.viewport.set_box(box_size);
                }
                stage.sync_size();
            }
            None => {
                let mut stage = PlanStage::new(box_size);
                stage.sync_size();
                self.plan_stage = Some(stage);
            }
        }
    }

    /// Feed measured bounds into the popup viewport only (wheel path:
    /// sync size before applying, `stage.rs` precedent).
    fn sync_plan_stage_size(&mut self) {
        if let Some(stage) = self.plan_stage.as_mut() {
            stage.sync_size();
        }
    }

    /// Wheel zoom-to-cursor (oracle `plan-block.tsx:652-667`).
    pub fn plan_stage_apply_wheel(
        &mut self,
        fx: f64,
        fy: f64,
        dy: f64,
        line_mode: bool,
        cx: &mut Context<Self>,
    ) {
        self.sync_plan_stage_size();
        if let Some(stage) = self.plan_stage.as_mut() {
            stage.viewport.on_wheel_delta(fx, fy, dy, line_mode);
        }
        cx.notify();
    }

    /// Step zoom about the center ×/÷1.25 (oracle :700-703,792,813).
    pub fn plan_stage_apply_step(&mut self, factor: f64, cx: &mut Context<Self>) {
        if let Some(stage) = self.plan_stage.as_mut() {
            stage.viewport.step_zoom(factor);
        }
        cx.notify();
    }

    /// Fit button (oracle :704-708; tooltip "Fit plan to screen" :798).
    pub fn plan_stage_apply_fit(&mut self, cx: &mut Context<Self>) {
        if let Some(stage) = self.plan_stage.as_mut() {
            stage.viewport.fit();
        }
        cx.notify();
    }

    /// Drag pan start at a window point (oracle :674-682; floor
    /// guard in `StageViewport::drag_start`).
    pub fn plan_stage_drag_start(&mut self, x: f64, y: f64, cx: &mut Context<Self>) {
        let started = self
            .plan_stage
            .as_mut()
            .map(|stage| stage.viewport.drag_start(x, y))
            .unwrap_or(false);
        if started {
            cx.notify();
        }
    }

    /// Drag pan move (oracle :683-690).
    pub fn plan_stage_drag_move(&mut self, x: f64, y: f64, cx: &mut Context<Self>) {
        if let Some(stage) = self.plan_stage.as_mut() {
            if stage.viewport.is_panning() {
                stage.viewport.drag_move(x, y);
                cx.notify();
            }
        }
    }

    /// Drag pan end (oracle :691-699): user-adjusted only when moved.
    pub fn plan_stage_drag_end(&mut self, cx: &mut Context<Self>) {
        if let Some(stage) = self.plan_stage.as_mut() {
            if stage.viewport.is_panning() {
                stage.viewport.drag_end();
                cx.notify();
            }
        }
    }
}

// ─── graph UI (GUI2) ────────────────────────────────────────────────
// Phase-1 home graph wiring: fetch lifecycle + node-click selection.
// Oracle refresh law (`graph-view.tsx`): fetch on mount (`:1113-1124`),
// refetch when a pipeline run LEAVES the status feed (`:1158-1168` —
// push via `activity-changed`, 250ms debounce, `:1177-1184`; the old
// standing 2s poll is retired), and refetch on deletion revision
// (`lh:graph-revision`, `:1226-1233`). Rust mapping here: Ready-mount +
// Home entry + `ExtractionChanged{running:false}` + `ChatsChanged`
// (deletion) + `Resync`, each Home-only via `request_graph_fetch`.
// Detail card, camera/pan-zoom stage for the graph, search/filter and
// cost pill are phase 3 (out of GUI2 scope).
impl LearnHarnessApp {
    /// Start a graph fetch if the backend is Ready (no-op while
    /// Starting/Failed — Ready itself re-requests on mount).
    fn request_graph_fetch(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.backend_status, BackendStatus::Ready) {
            return;
        }
        self.graph_loading = true;
        self.bridge.fetch_graph();
        cx.notify();
    }

    /// Drain a pending node click written by the graph component's
    /// `on_node_click` closure into the selection, notifying on change.
    ///
    /// Why a slot: `GraphCallbacks::on_node_click` is a plain
    /// `Fn(String)` invoked from the component's hit-div handler with
    /// no `&mut App` (it discards the handler's `cx`), so unlike
    /// `StageOpenCallback` (`Fn(StageOpenRequest, &mut App)`, see
    /// `stage_open_callback`) a `WeakEntity` wrap cannot compile
    /// there. The closure in `home.rs` therefore records the id in
    /// `graph_click_slot`, and the ancestor `cx.listener` on the graph
    /// region (clicks bubble hit-div → container) drains it here with
    /// a real view `Context`. Phase-3 candidate: change the callback
    /// to `Fn(String, &mut App)` mirroring the stage seam.
    pub fn drain_graph_click(&mut self, cx: &mut Context<Self>) {
        if graph_take_click(
            &self.graph_click_slot,
            &self.graph_scene,
            &mut self.graph_selected,
        ) {
            cx.notify();
        }
    }
}

// ─── graph detail (GUI3) ──────────────────────────────────────────────
// Detail-card close wiring. The oracle card dismisses on empty-stage
// click / camera move (`graph-view.tsx:1382,1400-1404`); the phase-3a
// corner-mounted card closes via its X button, whose callback (built
// in `home.rs`) lands here through the stage-style WeakEntity seam.
// GUI3B adds the empty-stage click (`on_stage_click`, same clear),
// chat-only session deep-links, and the Esc close below — camera
// move dismissal landed with GCAM (see the GCAM impl block below).
impl LearnHarnessApp {
    /// Clear the graph node selection (detail-card close), notifying
    /// only on change.
    pub fn clear_graph_selection(&mut self, cx: &mut Context<Self>) {
        if graph_clear_selection(&mut self.graph_selected) {
            cx.notify();
        }
    }
}

// ─── graph camera (GCAM) ──────────────────────────────────────────────
// Camera lifecycle + user-move dismissal for the home graph. parity:
// the oracle renderer's `hasFit`/fit/resize law and `onCameraMove`
// (`graph-canvas.ts:740-768,895-907`; `graph-view.tsx:1400-1404` —
// selection dismissal; the oracle also closes its ctx-node menu here,
// which Rust does not have yet). Every applied camera change — user
// wheel/pan AND the resize fit/center-anchor, which the oracle
// applies through d3-zoom — clears the selection. The camera itself
// is transient per session (module note on the fields above).
impl LearnHarnessApp {
    /// Materialize the fit camera from the current scene/box when the
    /// state is still unfit (the oracle fits on first non-empty
    /// `setData`, `graph-canvas.ts:789`), so a user wheel/pan starts
    /// from the painted fit transform rather than nothing.
    fn graph_camera_ensure_fit(&mut self) {
        let Some(bounds) = self.graph_scene.as_ref().and_then(|s| s.world_bounds()) else {
            return;
        };
        let canvas_bounds = bounds_snapshot(&self.graph_canvas_bounds);
        let (w, h) = if canvas_bounds.w >= 10.0 && canvas_bounds.h >= 10.0 {
            (canvas_bounds.w, canvas_bounds.h)
        } else {
            let region = bounds_snapshot(&self.graph_bounds);
            let (w, h) = crate::home::graph_box_size(region.w as f32, region.h as f32);
            (f64::from(w), f64::from(h))
        };
        self.graph_camera.ensure_fit(bounds, w, h);
    }

    /// Resize sync from the measuring canvas (deferred notify, stage
    /// precedent): fit once on the first real size, center-anchor
    /// after — never refit a fitted/user camera. Applied transforms
    /// dismiss the selection (oracle `onCameraMove` via d3-zoom,
    /// `graph-canvas.ts:703,754-755`).
    pub fn sync_graph_camera_size(&mut self, cx: &mut Context<Self>) {
        let bounds = bounds_snapshot(&self.graph_canvas_bounds);
        let world = self.graph_scene.as_ref().and_then(|s| s.world_bounds());
        let outcome = self.graph_camera.on_resize(bounds.w, bounds.h, world);
        if outcome.camera_move_fires() {
            let _ = graph_clear_selection(&mut self.graph_selected);
            cx.notify();
        }
    }

    /// Wheel zoom-to-cursor (focus already viewport-local via the
    /// bounds slot). parity: `graph-canvas.ts:940-951`.
    pub fn graph_camera_wheel(
        &mut self,
        focus_x: f64,
        focus_y: f64,
        delta_y: f64,
        line_mode: bool,
        cx: &mut Context<Self>,
    ) {
        self.graph_camera_ensure_fit();
        if self
            .graph_camera
            .wheel((focus_x, focus_y), delta_y, line_mode)
        {
            let _ = graph_clear_selection(&mut self.graph_selected);
            cx.notify();
        }
    }

    /// Background drag press (window point): start a pan. Node
    /// presses never reach here (hit-div mousedown guard).
    pub fn graph_drag_start(&mut self, x: f64, y: f64, cx: &mut Context<Self>) {
        self.graph_camera_ensure_fit();
        self.graph_camera.drag_start(x, y);
        cx.notify(); // grabbing cursor
    }

    /// Background drag move: pan 1:1; any applied pan dismisses the
    /// selection (oracle d3-zoom pan → `onCameraMove`).
    pub fn graph_drag_move(&mut self, x: f64, y: f64, cx: &mut Context<Self>) {
        if self.graph_camera.drag_move(x, y) {
            let _ = graph_clear_selection(&mut self.graph_selected);
            cx.notify();
        }
    }

    /// Background drag release (incl. release-out): end the pan.
    pub fn graph_drag_end(&mut self, cx: &mut Context<Self>) {
        let was_dragging = self.graph_camera.is_dragging();
        let _ = self.graph_camera.drag_end();
        if was_dragging {
            cx.notify();
        }
    }
}

/// Pure selection-clear transition: drops the selection, returning
/// true when one was present (the notify signal).
fn graph_clear_selection(selected: &mut Option<String>) -> bool {
    selected.take().is_some()
}

/// ─── graph detail (GUI3B) ─── Esc-close predicate for the detail
/// card: true only when Esc should clear the graph selection. The
/// oracle card has NO Esc handler (it dismisses on empty-stage click
/// / camera move, `graph-view.tsx:1382,1400-1404`), so this is a
/// Rust-only accessibility addition, deliberately last in the root
/// key chain: dictation cancel (active) and the pan/zoom stage both
/// claim Esc first, settings keeps its own Esc while open, and the
/// card only exists on Home — elsewhere Esc is left untouched.
fn graph_detail_esc_closes(
    is_escape: bool,
    dictation_active: bool,
    stage_open: bool,
    settings_open: bool,
    is_home_route: bool,
    has_graph_selection: bool,
) -> bool {
    is_escape
        && has_graph_selection
        && is_home_route
        && !dictation_active
        && !stage_open
        && !settings_open
}

/// Pure `GraphLoaded` transition over the GUI2 fields: Ok projects the
/// payload (clearing any error) and drops a selection the new scene no
/// longer contains; Err records the error and clears the scene (Home
/// shows the error line over an empty canvas). Loading clears either
/// way. parity: oracle snapshot replacement on fetch resolve
/// (`graph-view.tsx:1117-1120` — a failed fetch there only logs; the
/// Rust home surfaces it via `graph_error`, phase-1 caller law from
/// `graph_view.rs` module docs).
fn graph_apply_loaded(
    scene: &mut Option<GraphScene>,
    selected: &mut Option<String>,
    error: &mut Option<String>,
    loading: &mut bool,
    result: Result<Value, String>,
) {
    *loading = false;
    match result {
        Ok(payload) => {
            let next = project_graph_view(&payload);
            if let Some(id) = selected.as_deref() {
                let still_valid = next.node(id).map(|n| !n.is_implication).unwrap_or(false);
                if !still_valid {
                    *selected = None;
                }
            }
            *scene = Some(next);
            *error = None;
        }
        Err(err) => {
            *scene = None;
            *selected = None;
            *error = Some(err);
        }
    }
}

/// Take the pending click id out of `slot`; when it names a
/// proposition node in `scene`, make it the selection. Returns true
/// when the selection changed. Phantom/implication ids (the component
/// never emits them) are dropped without a change.
fn graph_take_click(
    slot: &Arc<Mutex<Option<String>>>,
    scene: &Option<GraphScene>,
    selected: &mut Option<String>,
) -> bool {
    let pending = {
        let mut guard = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.take()
    };
    let Some(id) = pending else {
        return false;
    };
    let valid = scene
        .as_ref()
        .and_then(|s| s.node(&id))
        .map(|n| !n.is_implication)
        .unwrap_or(false);
    if valid && selected.as_deref() != Some(id.as_str()) {
        *selected = Some(id);
        true
    } else {
        false
    }
}

// ─── dockG11 ─── fold machine + reserve evaluation ───
// Pure law: lh-core `dock_state` (fold_after_scroll, next_reserve,
// mutes). Timing/geometry are GPUI-side: stamps are ms on
// `dock_epoch`; distances come from the transcript ScrollHandle
// (`offset.y` is −scrollTop, `max_offset.y` is scrollHeight−client,
// so distance-from-bottom = max + offset — the GPUI twin of
// chat.tsx:2868). GPUI's scrollable div notifies the view on scroll,
// so render-time evaluation tracks scroll without a listener seam.
// `at_bottom` proxy: GPUI has no stick-to-bottom library, so
// "following the bottom" reads as distance ≤ EXPAND_DIST (the app
// force-scrolls on refresh via scroll_bottom_frames).
impl LearnHarnessApp {
    pub fn dock_now_ms(&self) -> u64 {
        u64::try_from(self.dock_epoch.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Bar click (oracle `expandAndReveal`, chat.tsx:2816-2820):
    /// expand, stamp the 2000ms intent suppress, scroll to bottom.
    pub fn dock_g11_expand_on_click(&mut self, cx: &mut Context<Self>) {
        self.dock_folded = false;
        self.dock_expand_intent_at_ms = Some(self.dock_now_ms());
        self.transcript_scroll.scroll_to_bottom();
        cx.notify();
    }

    fn dock_g11_evaluate(&mut self, _cx: &mut Context<Self>) {
        use lh_core::dock_state::{
            arrival_expanded, block_width_changed, expand_intent_active, fold_after_scroll,
            mute_active, next_reserve, should_stamp_geometry_mute, transcript_grew, FoldInput,
            FoldState, EXPAND_DIST,
        };
        let now = self.dock_now_ms();
        // Geometry stamp: measured block width moved >1px (chat.tsx:2671).
        let block = bounds_snapshot(&self.dock_block_bounds);
        if self.dock_prev_block_w > 0.0 && block_width_changed(self.dock_prev_block_w, block.w) {
            self.dock_geometry_at_ms = Some(now);
        }
        if block.w > 0.0 {
            self.dock_prev_block_w = block.w;
        }
        // Growth stamp proxy: transcript content (max_offset) grew
        // >0.5px since last evaluation (chat.tsx:2771); monotonic
        // max mirrors `prevH = Math.max(prevH, h)` (:2772).
        let max_off = f64::from(self.transcript_scroll.max_offset().y);
        if transcript_grew(self.dock_prev_content_max, max_off) {
            self.dock_growth_at_ms = Some(now);
        }
        if max_off > self.dock_prev_content_max {
            self.dock_prev_content_max = max_off;
        }
        let pending = self.session_view.as_ref().and_then(|view| {
            latest_unanswered_question(view).map(|q| format!("{}:{}", view.chat_id, q.tool_call_id))
        });
        let owns_dock = pending.is_some();
        // Reserve offer from the measured solid block (chat.tsx:2718).
        if block.h > 0.0 {
            if let Some(next) = next_reserve(self.dock_reserve_px, block.h, owns_dock) {
                if should_stamp_geometry_mute(next, self.dock_reserve_px, owns_dock) {
                    self.dock_geometry_at_ms = Some(now);
                }
                self.dock_reserve_px = next;
            }
        }
        let Some(key) = pending else {
            self.dock_folded = false;
            self.dock_prev_question_key = None;
            return;
        };
        let offset_y = f64::from(self.transcript_scroll.offset().y);
        let distance = (max_off + offset_y).max(0.0);
        let at_bottom = distance <= EXPAND_DIST;
        // Arrival (chat.tsx:2564-2576): decided on the key change, in
        // this render — no stale-open frame. A teach check stays
        // behind its reveal (draft.revealed carries C5 arrival).
        if self.dock_prev_question_key.as_deref() != Some(key.as_str()) {
            let was_question = self.dock_prev_question_key.as_ref().is_some_and(|prev| {
                prev.rsplit(':').next() != key.rsplit(':').next()
                    && prev.starts_with(key.split(':').next().unwrap_or(""))
            });
            let requires_reveal = self
                .question_draft
                .as_ref()
                .map(|d| d.requires_reveal)
                .unwrap_or(false);
            self.dock_folded = !arrival_expanded(requires_reveal, was_question, at_bottom);
            if !self.dock_folded {
                self.dock_expand_intent_at_ms = Some(now);
            }
            self.dock_prev_question_key = Some(key);
            return;
        }
        let (requires_reveal, revealed) = match self.question_draft.as_ref() {
            Some(d) => (d.requires_reveal, d.revealed),
            None => (false, true),
        };
        let muted =
            mute_active(now, self.dock_geometry_at_ms) || mute_active(now, self.dock_growth_at_ms);
        let prev_folded = self.dock_folded;
        self.dock_folded = fold_after_scroll(&FoldInput {
            expanded: !prev_folded,
            distance_from_bottom: distance,
            at_bottom,
            expand_intent: expand_intent_active(now, self.dock_expand_intent_at_ms),
            requires_reveal,
            revealed,
            muted,
        }) == FoldState::Collapsed;
        // Auto-expand at the bottom scrolls to the bottom (chat.tsx:2879-2880).
        if prev_folded && !self.dock_folded {
            self.transcript_scroll.scroll_to_bottom();
        }
    }
}
// ─── /dockG11 ───

impl Render for LearnHarnessApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.scroll_bottom_frames > 0 {
            self.scroll_bottom_frames -= 1;
            let scroll = self.transcript_scroll.clone();
            let entity = cx.entity().clone();
            window.on_next_frame(move |_, cx| {
                scroll.scroll_to_bottom();
                entity.update(cx, |_, cx| cx.notify());
            });
        }
        let lh = LhTheme::global(cx).clone();

        // ─── STT3c keys (STT3C) ───────────────────────────────────────────
        // Meter tick loop lives only while a dictation run is active;
        // ensure is idempotent and self-terminating at idle.
        if self.dictation.phase() != lh_core::dictation::RecorderPhase::Idle {
            self.ensure_meter_tick(cx);
        }

        // ─── pan/zoom stage (PZWIRE) ─── the stage is session-scoped
        // (oracle `session-overlay.tsx:13-28`): only mounted inside
        // the chat session area; leaving the chat route closes it.
        if !matches!(self.route, Route::Chat(_)) {
            self.stage_open = None;
        }
        let stage_overlay = self.render_stage_overlay(cx);
        // ─── planDAG ─── sync the popup plan stage (fresh fit per
        // open; cleared while closed) before the popup renders.
        self.sync_plan_popup_stage(cx);
        // ─── dockG11 ─── fold/reserve evaluation before dock +
        // transcript render (reserve feeds this frame's padding).
        self.dock_g11_evaluate(cx);
        // Measuring canvas (stage idiom, home.rs graph_bounds): the
        // session column bounds for the dock height budget;
        // change-only notify guard via StageBounds::record.
        let dock_measure_slot = self.dock_column_bounds.clone();
        let dock_measure_weak = cx.entity().downgrade();
        let dock_measure_el = div()
            .absolute()
            .left(px(0.0))
            .top(px(0.0))
            .right(px(0.0))
            .bottom(px(0.0))
            .child(
                canvas(
                    move |bounds, window, _cx| {
                        let changed = {
                            let mut guard =
                                dock_measure_slot.lock().unwrap_or_else(|p| p.into_inner());
                            guard.record(
                                f32::from(bounds.origin.x) as f64,
                                f32::from(bounds.origin.y) as f64,
                                f32::from(bounds.size.width) as f64,
                                f32::from(bounds.size.height) as f64,
                            )
                        };
                        if changed {
                            let weak = dock_measure_weak.clone();
                            window.on_next_frame(move |_, cx| {
                                let _ = weak.update(cx, |_, cx| cx.notify());
                            });
                        }
                    },
                    |_, _, _, _| {},
                )
                .w_full()
                .h_full(),
            )
            .into_any_element();
        // ─── /dockG11 ───

        let main_pane: AnyElement = match &self.route {
            Route::Home => render_home_screen(self, cx).into_any_element(),
            Route::NewSession { practice } => {
                render_new_session_screen(self, *practice, cx).into_any_element()
            }
            Route::Chat(_) => {
                if let Some(view) = self.session_view.as_ref() {
                    v_flex()
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .bg(lh.background)
                        .child(render_session_header(self, view, cx))
                        .child(
                            div()
                                .relative()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .child(render_transcript(self, view, cx))
                                .child(render_session_dock_overlay(self, cx))
                                // ─── dockG11 ─── passive column measure
                                .child(dock_measure_el)
                                // ─── pan/zoom stage (PZWIRE) ─── session-scoped
                                // overlay: absolute sibling of the transcript
                                // inside the session area (never covers the
                                // top bar/sidebar — oracle `:241-245`).
                                .when_some(stage_overlay, |el, s| {
                                    el.child(div().absolute().inset_0().child(s))
                                }),
                        )
                        .when(self.plan_popup_open, |el| {
                            el.child(render_plan_popup(self, view, cx))
                        })
                        .into_any_element()
                } else {
                    // Loading chat placeholder while backend initializes
                    div()
                        .flex()
                        .flex_1()
                        .h_full()
                        .items_center()
                        .justify_center()
                        .bg(lh.background)
                        .font_family(lh.mono_font.clone())
                        .text_size(px(12.5))
                        .text_color(lh.text_muted)
                        .child("Loading session…")
                        .into_any_element()
                }
            }
        };

        div()
            .relative()
            .size_full()
            .bg(lh.background)
            .text_color(lh.text)
            // ─── STT3c keys (STT3C) ───────────────────────────────────────
            // Mod+D toggles dictation (even while typing — oracle exempts
            // mod chords from the typing swallow); Esc cancels dictation
            // only while active, and is left untouched otherwise so other
            // Esc owners (settings close, inputs) keep working.
            // parity: learnharness/src/core/keyboard.ts:62 — spec 06 §2.10
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let action = crate::dictation::dictation_key_action(
                    &event.keystroke.key,
                    event.keystroke.modifiers.control,
                    event.keystroke.modifiers.platform,
                    this.dictation.phase() != lh_core::dictation::RecorderPhase::Idle,
                );
                match action {
                    crate::dictation::DictationKeyAction::Toggle => {
                        cx.stop_propagation();
                        this.toggle_dictation(window, cx);
                    }
                    crate::dictation::DictationKeyAction::Cancel => {
                        cx.stop_propagation();
                        this.cancel_dictation(cx);
                    }
                    crate::dictation::DictationKeyAction::None => {}
                }
            }))
            // ─── pan/zoom stage (PZWIRE) ─── Esc closes the stage
            // only while dictation is idle (dictation cancel wins
            // while active — its handler above claims Esc first in
            // that state; this handler independently rechecks).
            // TS: interaction-layer Esc close
            // (`session-overlay.tsx:145-148`, onClose at `:147`).
            // No backdrop-click close: the oracle overlay root has
            // no click handler (`:236-250`) — X/Esc only.
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                let key = &event.keystroke.key;
                let is_escape =
                    key.eq_ignore_ascii_case("escape") || key.eq_ignore_ascii_case("esc");
                let dictation_active =
                    this.dictation.phase() != lh_core::dictation::RecorderPhase::Idle;
                if is_escape && !dictation_active && this.stage_open.is_some() {
                    cx.stop_propagation();
                    this.close_stage(cx);
                }
            }))
            // ─── graph detail (GUI3B) ─── Esc closes the node detail
            // card only when nothing with a stronger Esc claim took it:
            // dictation idle (its handler above claims Esc while
            // active), stage closed (its handler above claims Esc
            // while open), settings closed (keeps its own Esc), on
            // Home (the card's only route) with a selection present.
            // The oracle card has no Esc (`graph-view.tsx:1382,
            // 1400-1404` dismissals only) — Rust a11y addition, see
            // `graph_detail_esc_closes`.
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                let key = &event.keystroke.key;
                let is_escape =
                    key.eq_ignore_ascii_case("escape") || key.eq_ignore_ascii_case("esc");
                let dictation_active =
                    this.dictation.phase() != lh_core::dictation::RecorderPhase::Idle;
                if graph_detail_esc_closes(
                    is_escape,
                    dictation_active,
                    this.stage_open.is_some(),
                    this.settings_view.is_some(),
                    matches!(this.route, Route::Home),
                    this.graph_selected.is_some(),
                ) {
                    cx.stop_propagation();
                    this.clear_graph_selection(cx);
                }
            }))
            .child(
                h_flex()
                    .size_full()
                    .child(render_sidebar(self, cx))
                    .child(main_pane),
            )
            .when_some(self.settings_view.as_ref(), |el, sv| {
                el.child(render_settings_modal(sv, cx))
            })
    }
}

// ─── graph UI (GUI2) tests ──────────────────────────────────────────
// Pure transitions only (no headless GPUI render tests exist in this
// crate — precedent: `graph_view.rs` projection/fit unit tests).
#[cfg(test)]
mod graph_ui_tests {
    use super::{
        graph_apply_loaded, graph_clear_selection, graph_detail_esc_closes, graph_take_click,
        GraphScene,
    };
    use crate::graph_view::project_graph_view;
    use serde_json::Value;
    use std::sync::{Arc, Mutex};

    fn payload(text: &str) -> Value {
        serde_json::from_str(text).expect("fixture parses")
    }

    fn two_node_payload() -> Value {
        payload(
            r#"{"nodes":[
                {"id":"n_a","name":"Alpha"},
                {"id":"n_b","name":"Beta"},
                {"id":"arg_x","name":"⟹"}
            ]}"#,
        )
    }

    #[test]
    fn graph_apply_ok_projects_and_keeps_valid_selection() {
        let mut scene: Option<GraphScene> = None;
        let mut selected = Some("n_a".to_string());
        let mut error = Some("stale".to_string());
        let mut loading = true;
        graph_apply_loaded(
            &mut scene,
            &mut selected,
            &mut error,
            &mut loading,
            Ok(two_node_payload()),
        );
        assert!(!loading);
        assert_eq!(error, None);
        let scene = scene.expect("scene projected");
        assert_eq!(scene.nodes.len(), 3);
        assert_eq!(selected.as_deref(), Some("n_a"));
    }

    #[test]
    fn graph_apply_ok_drops_stale_or_implication_selection() {
        // Deleted node: selection cannot outlive its scene.
        let mut scene = Some(project_graph_view(&two_node_payload()));
        let mut selected = Some("n_gone".to_string());
        let mut error = None;
        let mut loading = true;
        graph_apply_loaded(
            &mut scene,
            &mut selected,
            &mut error,
            &mut loading,
            Ok(payload(r#"{"nodes":[{"id":"n_a","name":"Alpha"}]}"#)),
        );
        assert_eq!(selected, None);
        // Implication ids are never selectable (oracle never picks them).
        selected = Some("arg_x".to_string());
        graph_apply_loaded(
            &mut scene,
            &mut selected,
            &mut error,
            &mut loading,
            Ok(two_node_payload()),
        );
        assert_eq!(selected, None);
    }

    #[test]
    fn graph_apply_err_clears_scene_and_selection() {
        let mut scene = Some(project_graph_view(&two_node_payload()));
        let mut selected = Some("n_a".to_string());
        let mut error: Option<String> = None;
        let mut loading = true;
        graph_apply_loaded(
            &mut scene,
            &mut selected,
            &mut error,
            &mut loading,
            Err("Backend is still starting…".to_string()),
        );
        assert!(!loading);
        assert_eq!(scene, None);
        assert_eq!(selected, None);
        assert_eq!(error.as_deref(), Some("Backend is still starting…"));
    }

    #[test]
    fn graph_take_click_selects_only_known_propositions() {
        let scene = Some(project_graph_view(&two_node_payload()));
        let slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let mut selected: Option<String> = None;

        // Empty slot: no change.
        assert!(!graph_take_click(&slot, &scene, &mut selected));
        // Known proposition: selects, slot drained.
        *slot.lock().unwrap() = Some("n_b".to_string());
        assert!(graph_take_click(&slot, &scene, &mut selected));
        assert_eq!(selected.as_deref(), Some("n_b"));
        assert_eq!(*slot.lock().unwrap(), None);
        // Same id again: no change signal.
        *slot.lock().unwrap() = Some("n_b".to_string());
        assert!(!graph_take_click(&slot, &scene, &mut selected));
        // Implication and phantom ids are dropped, selection kept.
        for bad in ["arg_x", "n_ghost"] {
            *slot.lock().unwrap() = Some(bad.to_string());
            assert!(!graph_take_click(&slot, &scene, &mut selected), "{bad}");
            assert_eq!(selected.as_deref(), Some("n_b"));
        }
        // No scene yet: click dropped.
        *slot.lock().unwrap() = Some("n_a".to_string());
        assert!(!graph_take_click(&slot, &None, &mut selected));
        assert_eq!(selected.as_deref(), Some("n_b"));
    }

    // ─── graph detail (GUI3B) ───
    #[test]
    fn graph_detail_esc_closes_only_when_unclaimed() {
        // (is_escape, dictation, stage, settings, home, selection)
        // The one closing case: Esc on Home with a card open and no
        // stronger Esc owner.
        assert!(graph_detail_esc_closes(
            true, false, false, false, true, true
        ));
        // Every stronger claim / absence vetoes it.
        assert!(!graph_detail_esc_closes(
            false, false, false, false, true, true
        ));
        assert!(!graph_detail_esc_closes(
            true, true, false, false, true, true
        ));
        assert!(!graph_detail_esc_closes(
            true, false, true, false, true, true
        ));
        assert!(!graph_detail_esc_closes(
            true, false, false, true, true, true
        ));
        assert!(!graph_detail_esc_closes(
            true, false, false, false, false, true
        ));
        assert!(!graph_detail_esc_closes(
            true, false, false, false, true, false
        ));
    }

    // ─── graph detail (GUI3) ───
    #[test]
    fn graph_clear_selection_drops_and_reports_change() {
        let mut selected = Some("n_b".to_string());
        assert!(graph_clear_selection(&mut selected));
        assert_eq!(selected, None);
        // Already clear: no change signal (no spurious repaint).
        assert!(!graph_clear_selection(&mut selected));
    }
}
