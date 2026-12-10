//! Centered Settings modal (`920×620`) with left section nav and right scrolling content.
//!
//! Mirrors `learnharness/components/settings/settings-dialog.tsx`,
//! `keys-section.tsx`, and `agent-section.tsx`, plus `.scratch/ts-screens/settings-0..2.png`.

use std::time::Duration;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Input, InputEvent, InputState},
    scroll::ScrollableElement as _,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::{prelude::FluentBuilder as _, *};
use lh_server::local_stt::{LocalSttModelState, LocalSttStatus};
use lh_server::{ModelInfo, SettingsSummary};

use crate::app_view::LearnHarnessApp;
use crate::format::pretty_model;
use crate::runtime::BackendBridge;
use crate::theme::{LhTheme, RADIUS_MD, RADIUS_SM, TEXT_2XL, TEXT_BASE, TEXT_SM, TEXT_XS};

/// Left-nav section identifier (`settings-dialog.tsx:SECTIONS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsSection {
    Providers,
    Agent,
    Appearance,
    Graph,
    Keyboard,
    General,
    CorePlugins,
    CommunityPlugins,
}

impl SettingsSection {
    pub fn label(self) -> &'static str {
        match self {
            Self::Providers => "Providers",
            Self::Agent => "Agent",
            Self::Appearance => "Appearance",
            Self::Graph => "Graph",
            Self::Keyboard => "Keyboard",
            Self::General => "General",
            Self::CorePlugins => "Core plugins",
            Self::CommunityPlugins => "Community plugins",
        }
    }

    pub fn heading(self) -> &'static str {
        match self {
            Self::Providers => "PROVIDERS",
            Self::Agent => "AGENT",
            Self::Appearance => "APPEARANCE",
            Self::Graph => "GRAPH",
            Self::Keyboard => "KEYBOARD",
            Self::General => "GENERAL",
            Self::CorePlugins => "CORE PLUGINS",
            Self::CommunityPlugins => "COMMUNITY PLUGINS",
        }
    }

    pub fn icon(self) -> LucideIcon {
        match self {
            Self::Providers => LucideIcon::Key,
            Self::Agent => LucideIcon::Bot,
            Self::Appearance => LucideIcon::Palette,
            Self::Graph => LucideIcon::Waypoints,
            Self::Keyboard => LucideIcon::Keyboard,
            Self::General => LucideIcon::Settings,
            Self::CorePlugins => LucideIcon::Plug,
            Self::CommunityPlugins => LucideIcon::Puzzle,
        }
    }
}

/// Curated provider API keys catalog matching `learnharness/src/core/auth-keys.ts` (37 rows).
pub const PROVIDER_KEYS: &[(&str, &str)] = &[
    ("OpenRouter", "OPENROUTER_API_KEY"),
    ("Anthropic", "ANTHROPIC_API_KEY"),
    ("OpenAI", "OPENAI_API_KEY"),
    ("Google Gemini", "GEMINI_API_KEY"),
    ("OpenCode (Zen / Go)", "OPENCODE_API_KEY"),
    ("xAI (Grok)", "XAI_API_KEY"),
    ("Groq", "GROQ_API_KEY"),
    ("Cerebras", "CEREBRAS_API_KEY"),
    ("Mistral", "MISTRAL_API_KEY"),
    ("DeepSeek", "DEEPSEEK_API_KEY"),
    ("Together AI", "TOGETHER_API_KEY"),
    ("Fireworks AI", "FIREWORKS_API_KEY"),
    ("Perplexity", "PERPLEXITY_API_KEY"),
    ("Cohere", "COHERE_API_KEY"),
    ("Hugging Face", "HF_TOKEN"),
    ("Moonshot (Kimi)", "MOONSHOT_API_KEY"),
    ("Zhipu (GLM)", "ZHIPU_API_KEY"),
    ("MiniMax", "MINIMAX_API_KEY"),
    ("Alibaba DashScope (Qwen)", "DASHSCOPE_API_KEY"),
    ("SiliconFlow", "SILICONFLOW_API_KEY"),
    ("Novita", "NOVITA_API_KEY"),
    ("Hyperbolic", "HYPERBOLIC_API_KEY"),
    ("Nebius", "NEBIUS_API_KEY"),
    ("SambaNova", "SAMBANOVA_API_KEY"),
    ("Chutes", "CHUTES_API_KEY"),
    ("DeepInfra", "DEEPINFRA_API_KEY"),
    ("Replicate", "REPLICATE_API_TOKEN"),
    ("AI21", "AI21_API_KEY"),
    ("Venice", "VENICE_API_KEY"),
    ("Baseten", "BASETEN_API_KEY"),
    ("Lambda", "LAMBDA_API_KEY"),
    ("Azure OpenAI", "AZURE_OPENAI_API_KEY"),
    ("AWS Bedrock", "AWS_BEARER_TOKEN_BEDROCK"),
    ("Google Vertex", "GOOGLE_CLOUD_PROJECT"),
    ("Cloudflare AI", "CLOUDFLARE_API_TOKEN"),
    ("Ollama Cloud", "OLLAMA_API_KEY"),
    ("Custom endpoint", "LH_CUSTOM_API_KEY"),
];

const THINKING_LEVELS: &[&str] = &["off", "minimal", "low", "medium", "high"];

// ─── STT4row: Parakeet local-model row (pure state → view mapping) ──────────

/// Poll cadence of the oracle row: one status read per second while the
/// settings surface is mounted (`dictation-settings.tsx:102,111` — the
/// poll reschedules itself 1000 ms after each settle; cleanup clears
/// the timer on unmount, `:114`).
/// parity: learnharness/components/settings/dictation-settings.tsx:97-115 — spec spike parakeet §1.3
pub const PARAKEET_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// The row label, verbatim (oracle `SettingsRow label=…`, `:135`).
/// parity: learnharness/components/settings/dictation-settings.tsx:135 — spec spike parakeet §4.5
pub const PARAKEET_ROW_LABEL: &str = "Parakeet TDT 0.6B v3";

/// Oracle `mb(bytes)` (`:86`): whole megabytes, `Math.round` (half away
/// from zero for the non-negative byte counts this row ever sees).
/// parity: learnharness/components/settings/dictation-settings.tsx:86 — spec spike parakeet §1.3
fn parakeet_mb(bytes: u64) -> String {
    format!("{} MB", (bytes as f64 / 1_000_000.0).round() as u64)
}

/// The row as rendered for one status snapshot: hint line, the single
/// state-driven button (if any), the download progress fraction (only
/// while downloading), and the displayed error line.
#[derive(Debug, Clone, PartialEq)]
pub struct ParakeetRowView {
    pub hint: String,
    pub button_label: Option<&'static str>,
    pub progress_fraction: Option<f64>,
    pub error: Option<String>,
}

/// Map a model status (+ any transient poll/action error) to the row.
/// Law (oracle `:135-143`): hint by state (`Downloading X of Y…` /
/// `Ready · Y` / `Download · Y` / `Checking model…` before the first
/// poll lands); one button by state (`Download` / `Cancel` / `Remove`,
/// none before the first poll); the progress element only while
/// downloading (`:140`); the displayed error is the transient error
/// when present, else the missing-state `model.error` (already
/// truncated to 300 chars by the backend service, spike §1.3).
/// parity: learnharness/components/settings/dictation-settings.tsx:133-143 — spec spike parakeet §1.3
pub fn parakeet_row_view(
    status: Option<&LocalSttStatus>,
    transient_error: Option<&str>,
) -> ParakeetRowView {
    let error = transient_error
        .filter(|e| !e.is_empty())
        .map(str::to_string)
        .or_else(|| match status.map(|s| &s.state) {
            Some(LocalSttModelState::Missing {
                error: Some(model_error),
            }) => Some(model_error.clone()),
            _ => None,
        });
    let Some(status) = status else {
        return ParakeetRowView {
            hint: "Checking model…".to_string(),
            button_label: None,
            progress_fraction: None,
            error,
        };
    };
    match &status.state {
        LocalSttModelState::Missing { .. } => ParakeetRowView {
            hint: format!("Download · {}", parakeet_mb(status.total_bytes)),
            button_label: Some("Download"),
            progress_fraction: None,
            error,
        },
        LocalSttModelState::Downloading { received_bytes } => ParakeetRowView {
            hint: format!(
                "Downloading {} of {}…",
                parakeet_mb(*received_bytes),
                parakeet_mb(status.total_bytes)
            ),
            button_label: Some("Cancel"),
            progress_fraction: Some(parakeet_progress_fraction(
                *received_bytes,
                status.total_bytes,
            )),
            error,
        },
        LocalSttModelState::Ready => ParakeetRowView {
            hint: format!("Ready · {}", parakeet_mb(status.total_bytes)),
            button_label: Some("Remove"),
            progress_fraction: None,
            error,
        },
    }
}

/// `receivedBytes / totalBytes` for the progress element (oracle
/// `<progress max={totalBytes} value={receivedBytes}>`, `:140` — the
/// browser clamps to [0, 1]; a zero total reads as no progress).
fn parakeet_progress_fraction(received_bytes: u64, total_bytes: u64) -> f64 {
    if total_bytes == 0 {
        return 0.0;
    }
    (received_bytes as f64 / total_bytes as f64).clamp(0.0, 1.0)
}

/// What the row's single button does for a status: the oracle issues
/// POST (download) only from `missing` and DELETE from both other
/// states (`:136`) — so the downloading state's "Cancel" is the remove
/// action, whose backend path aborts the download and awaits cleanup
/// (spike §1.3: a cancelled download reads back as plain `missing`,
/// with no `lastError`).
/// parity: learnharness/components/settings/dictation-settings.tsx:136-137 — spec spike parakeet §1.3
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParakeetRowAction {
    Download,
    Remove,
}

pub fn parakeet_row_action(status: &LocalSttStatus) -> ParakeetRowAction {
    match status.state {
        LocalSttModelState::Missing { .. } => ParakeetRowAction::Download,
        LocalSttModelState::Downloading { .. } | LocalSttModelState::Ready => {
            ParakeetRowAction::Remove
        }
    }
}

/// Stateful modal content for Settings (mounted inside `LearnHarnessApp`'s overlay layer).
pub struct SettingsView {
    bridge: BackendBridge,
    pub section: SettingsSection,
    settings: SettingsSummary,
    models: Vec<ModelInfo>,
    models_loading: bool,
    models_error: Option<String>,
    status_message: Option<String>,
    error_message: Option<String>,
    /// Active provider add menu open in Providers tab.
    provider_picker_open: bool,
    /// Env var currently open for inline key paste/edit.
    editing_key_env: Option<String>,
    provider_search_input: Entity<InputState>,
    api_key_input: Entity<InputState>,
    /// Which model slot (`"strong"`, `"cheap"`, `"vision"`) has its dropdown open in Agent tab.
    active_slot_picker: Option<&'static str>,
    model_search_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
    // ─── STT4row ─── Parakeet model row state (Providers › Dictation).
    /// Last polled model status; `None` until the first poll lands
    /// (oracle `useState<LocalSttStatus | null>(null)`, `:90`).
    parakeet_status: Option<LocalSttStatus>,
    /// Transient poll/action error line (oracle `error` state, `:91`);
    /// takes precedence over the missing-state `model.error`.
    parakeet_error: Option<String>,
    /// A download/remove action is in flight (oracle `busy`, `:92`):
    /// the button is inert and the poll skips its tick (`:102`).
    parakeet_busy: bool,
    /// The 1 s poll loop is spawned (meter-tick idiom: the flag gates
    /// `ensure_parakeet_poll`; the stored handle keeps the task alive).
    parakeet_poll_running: bool,
    _parakeet_poll_task: Option<Task<()>>,
}

impl SettingsView {
    pub fn new(
        bridge: BackendBridge,
        initial_section: SettingsSection,
        settings: SettingsSummary,
        models: Vec<ModelInfo>,
        models_loading: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let provider_search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search providers…")
                .clean_on_escape()
        });
        let api_key_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Paste key…")
                .masked(true)
        });
        let model_search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search models…")
                .clean_on_escape()
        });

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe(
            &provider_search_input,
            |_this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            },
        ));
        subscriptions.push(cx.subscribe(
            &model_search_input,
            |_this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &api_key_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.save_editing_key(window, cx);
                }
            },
        ));

        Self {
            bridge,
            section: initial_section,
            settings,
            models,
            models_loading,
            models_error: None,
            status_message: None,
            error_message: None,
            provider_picker_open: false,
            editing_key_env: None,
            provider_search_input,
            api_key_input,
            active_slot_picker: None,
            model_search_input,
            _subscriptions: subscriptions,
            parakeet_status: None,
            parakeet_error: None,
            parakeet_busy: false,
            parakeet_poll_running: false,
            _parakeet_poll_task: None,
        }
    }

    pub fn set_models(&mut self, result: Result<Vec<ModelInfo>, String>, cx: &mut Context<Self>) {
        self.models_loading = false;
        match result {
            Ok(list) => {
                self.models = list;
                self.models_error = None;
            }
            Err(err) => {
                self.models_error = Some(err);
            }
        }
        cx.notify();
    }

    // ─── STT4row ─── Parakeet model row: action result, poll tick,
    // poll lifecycle, and the button handler. The poll copies the
    // STT3c meter-tick idiom (`dictation.rs` `ensure_meter_tick`):
    // a `cx.spawn` loop on a 1 s background timer, ensured lazily from
    // render while the Providers section (the row's home) is shown,
    // self-terminating when the section changes away or the entity is
    // dropped (modal closed) — no timer task while hidden, no busy
    // loop. Serialized with mutations exactly like the oracle: while
    // an action is in flight the tick does not read (`:102`).
    // parity: learnharness/components/settings/dictation-settings.tsx:93-115 — spec spike parakeet §1.3

    /// Apply a download/remove action result (`UiEvent::ParakeetModelLoaded`):
    /// clears `busy`; Ok replaces the status and clears the error line,
    /// Err keeps the status and shows the error (`:120-131`).
    pub fn set_parakeet_model(
        &mut self,
        result: Result<LocalSttStatus, String>,
        cx: &mut Context<Self>,
    ) {
        self.parakeet_busy = false;
        match result {
            Ok(status) => {
                self.parakeet_status = Some(status);
                self.parakeet_error = None;
            }
            Err(err) => {
                self.parakeet_error = Some(err);
            }
        }
        cx.notify();
    }

    /// One poll tick: read the in-process status and fold it in
    /// (Ok → status + clear error, `:108`; backend not ready → keep the
    /// last status, show "Could not check speech model", `:110`).
    fn poll_parakeet_status(&mut self) {
        match self.bridge.parakeet_model_status() {
            Some(status) => {
                self.parakeet_status = Some(status);
                self.parakeet_error = None;
            }
            None => {
                self.parakeet_error = Some("Could not check speech model".to_string());
            }
        }
    }

    /// Ensure the 1 s poll loop is running. The first tick is immediate
    /// (oracle `void poll()` at mount, `:113`), then one tick per
    /// [`PARAKEET_POLL_INTERVAL`]; the loop exits as soon as the
    /// Providers section is no longer shown, and render re-ensures it
    /// on return. Dropping this view (modal closed) fails the entity
    /// update and ends the loop (oracle cleanup `:114`).
    fn ensure_parakeet_poll(&mut self, cx: &mut Context<Self>) {
        if self.parakeet_poll_running {
            return;
        }
        self.parakeet_poll_running = true;
        let task = cx.spawn(async move |this, cx| {
            loop {
                let keep = this.update(cx, |view, cx| {
                    if view.section != SettingsSection::Providers {
                        view.parakeet_poll_running = false;
                        return false;
                    }
                    if !view.parakeet_busy {
                        view.poll_parakeet_status();
                    }
                    cx.notify();
                    true
                });
                if !matches!(keep, Ok(true)) {
                    break;
                }
                cx.background_executor()
                    .timer(PARAKEET_POLL_INTERVAL)
                    .await;
            }
        });
        self._parakeet_poll_task = Some(task);
    }

    /// The row button: dispatch by the mapped action for the current
    /// status (missing → download; downloading/ready → remove, i.e.
    /// Cancel/Remove). Sets `busy` and clears the error line first
    /// (oracle `:117-120`); a second click while busy is a no-op
    /// (`:117`). The oracle also disables while dictation is active
    /// (`:136`); GPUI has no settings-visible activity signal, so only
    /// the busy gate is wired here.
    fn parakeet_row_button_clicked(&mut self, cx: &mut Context<Self>) {
        if self.parakeet_busy {
            return;
        }
        let Some(status) = self.parakeet_status.clone() else {
            return;
        };
        self.parakeet_busy = true;
        self.parakeet_error = None;
        match parakeet_row_action(&status) {
            ParakeetRowAction::Download => self.bridge.download_parakeet_model(),
            ParakeetRowAction::Remove => self.bridge.remove_parakeet_model(),
        }
        cx.notify();
    }

    pub fn set_settings_updated(
        &mut self,
        settings: SettingsSummary,
        message: String,
        cx: &mut Context<Self>,
    ) {
        self.settings = settings;
        self.status_message = (!message.trim().is_empty()).then_some(message);
        self.error_message = None;
        cx.notify();
    }

    pub fn set_settings_error(&mut self, error: String, cx: &mut Context<Self>) {
        self.error_message = Some(error);
        self.status_message = None;
        cx.notify();
    }

    fn open_key_editor(&mut self, env_var: String, window: &mut Window, cx: &mut Context<Self>) {
        self.provider_picker_open = false;
        self.editing_key_env = Some(env_var);
        self.error_message = None;
        self.api_key_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        self.api_key_input.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn save_editing_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(env_var) = self.editing_key_env.clone() else {
            return;
        };
        let key = self.api_key_input.read(cx).value().trim().to_string();
        if key.is_empty() {
            self.error_message = Some("Paste an API key before saving.".into());
            cx.notify();
            return;
        }
        self.error_message = None;
        self.status_message = Some(format!("Saving {env_var}…"));
        self.bridge.set_api_key(env_var, Some(key));
        self.editing_key_env = None;
        self.api_key_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        cx.notify();
    }

    fn delete_key(&mut self, env_var: String, cx: &mut Context<Self>) {
        self.error_message = None;
        self.status_message = Some(format!("Removing {env_var}…"));
        self.bridge.set_api_key(env_var, None);
        self.editing_key_env = None;
        cx.notify();
    }

    fn pick_slot_model(
        &mut self,
        slot: &'static str,
        provider: String,
        id: String,
        cx: &mut Context<Self>,
    ) {
        let existing_thinking = self
            .slot_value(slot)
            .and_then(|(_, _, t)| t.clone())
            .or_else(|| Some("low".to_string()));
        self.active_slot_picker = None;
        self.error_message = None;
        self.bridge
            .set_model_slot(slot.to_string(), provider, id, existing_thinking);
        cx.notify();
    }

    fn cycle_slot_thinking(&mut self, slot: &'static str, cx: &mut Context<Self>) {
        let Some((provider, id, current)) = self.slot_value(slot).cloned() else {
            return;
        };
        let cur = current.as_deref().unwrap_or("off");
        let idx = THINKING_LEVELS
            .iter()
            .position(|&l| l == cur)
            .unwrap_or(0);
        let next = THINKING_LEVELS[(idx + 1) % THINKING_LEVELS.len()];
        self.bridge
            .set_model_slot(slot.to_string(), provider, id, Some(next.to_string()));
        cx.notify();
    }

    fn slot_value(&self, slot: &str) -> Option<&(String, String, Option<String>)> {
        match slot {
            "strong" => self.settings.strong.as_ref(),
            "cheap" => self.settings.cheap.as_ref(),
            "vision" => self.settings.vision.as_ref(),
            _ => None,
        }
    }

    fn refresh_models(&mut self, cx: &mut Context<Self>) {
        self.models_loading = true;
        self.models_error = None;
        self.bridge.load_models();
        cx.notify();
    }

    fn render_providers_section(&self, lh: &LhTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let fg = lh.text;
        let muted = lh.text_muted;
        let hover_bg = lh.hover_surface;

        let present_set: std::collections::HashSet<&str> = self
            .settings
            .keys_present
            .iter()
            .map(String::as_str)
            .collect();

        let keyless_count = PROVIDER_KEYS
            .iter()
            .filter(|(_, env)| !present_set.contains(*env))
            .count();

        let search_q = self
            .provider_search_input
            .read(cx)
            .value()
            .trim()
            .to_lowercase();

        let mut stored_rows = v_flex().w_full().gap_1();
        for &(label, env_var) in PROVIDER_KEYS {
            if !present_set.contains(env_var) {
                continue;
            }
            let env_edit = env_var.to_string();
            let env_del = env_var.to_string();
            stored_rows = stored_rows.child(
                h_flex()
                    .id(ElementId::Name(format!("stored-key-{env_var}").into()))
                    .w_full()
                    .items_center()
                    .justify_between()
                    .rounded(px(RADIUS_SM))
                    .px_2()
                    .py_1p5()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_key_editor(env_edit.clone(), window, cx);
                    }))
                    .child(
                        div()
                            .font_family(lh.prose_font.clone())
                            .text_size(px(TEXT_BASE))
                            .text_color(fg)
                            .child(label),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .font_family(lh.mono_font.clone())
                            .text_size(px(TEXT_XS))
                            .child(div().text_color(lh.lh_success).child("configured"))
                            .child(
                                div()
                                    .id(ElementId::Name(format!("del-key-{env_var}").into()))
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded(px(RADIUS_SM))
                                    .text_color(muted)
                                    .hover(move |s| s.text_color(lh.lh_error))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.delete_key(env_del.clone(), cx);
                                    }))
                                    .child("Delete"),
                            ),
                    ),
            );
        }

        // Inline key paste editor (when a provider row was selected)
        let editor_box = self.editing_key_env.as_ref().map(|env_var| {
            let label = PROVIDER_KEYS
                .iter()
                .find(|(_, e)| *e == env_var.as_str())
                .map(|(l, _)| *l)
                .unwrap_or(env_var.as_str());
            let env_for_del = env_var.clone();
            let has_existing = present_set.contains(env_var.as_str());
            v_flex()
                .mt_2()
                .w_full()
                .gap_2()
                .rounded(px(RADIUS_MD))
                .border_1()
                .border_color(lh.border)
                .bg(lh.background)
                .p_3()
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .font_family(lh.mono_font.clone())
                                .text_size(px(TEXT_XS))
                                .text_color(fg)
                                .child(format!("{label} ({env_var})")),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .h(px(28.0))
                                .rounded(px(RADIUS_SM))
                                .border_1()
                                .border_color(lh.border)
                                .bg(lh.surface)
                                .px_2()
                                .flex()
                                .items_center()
                                .font_family(lh.mono_font.clone())
                                .text_size(px(TEXT_XS))
                                .child(Input::new(&self.api_key_input).appearance(false)),
                        )
                        .child(
                            div()
                                .id("key-save-btn")
                                .px_2p5()
                                .py_1()
                                .rounded(px(RADIUS_SM))
                                .bg(fg)
                                .text_color(lh.background)
                                .font_family(lh.mono_font.clone())
                                .text_size(px(TEXT_XS))
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.9))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_editing_key(window, cx);
                                }))
                                .child("Save"),
                        )
                        .child(
                            div()
                                .id("key-cancel-btn")
                                .px_2()
                                .py_1()
                                .rounded(px(RADIUS_SM))
                                .border_1()
                                .border_color(lh.border)
                                .text_color(muted)
                                .font_family(lh.mono_font.clone())
                                .text_size(px(TEXT_XS))
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg).text_color(fg))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.editing_key_env = None;
                                    cx.notify();
                                }))
                                .child("Cancel"),
                        )
                        .when(has_existing, |el| {
                            el.child(
                                div()
                                    .id("key-delete-inline-btn")
                                    .px_2()
                                    .py_1()
                                    .rounded(px(RADIUS_SM))
                                    .text_color(lh.lh_error)
                                    .font_family(lh.mono_font.clone())
                                    .text_size(px(TEXT_XS))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.delete_key(env_for_del.clone(), cx);
                                    }))
                                    .child("Delete"),
                            )
                        }),
                )
        });

        // Searchable provider picker dropdown when "+ Add a provider" is clicked
        let picker_panel = self.provider_picker_open.then(|| {
            let mut list = v_flex().w_full().gap(px(2.0));
            for &(label, env_var) in PROVIDER_KEYS {
                if !search_q.is_empty()
                    && !label.to_lowercase().contains(&search_q)
                    && !env_var.to_lowercase().contains(&search_q)
                {
                    continue;
                }
                let env_pick = env_var.to_string();
                list = list.child(
                    h_flex()
                        .id(ElementId::Name(format!("pick-prov-{env_var}").into()))
                        .w_full()
                        .items_center()
                        .justify_between()
                        .rounded(px(RADIUS_SM))
                        .px_2()
                        .py_1p5()
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_key_editor(env_pick.clone(), window, cx);
                        }))
                        .child(
                            div()
                                .font_family(lh.prose_font.clone())
                                .text_size(px(TEXT_BASE))
                                .text_color(fg)
                                .child(label),
                        )
                        .child(
                            div()
                                .font_family(lh.mono_font.clone())
                                .text_size(px(TEXT_XS))
                                .text_color(muted)
                                .child(env_var),
                        ),
                );
            }

            v_flex()
                .mt_1()
                .w(px(340.0))
                .max_h(px(240.0))
                .rounded(px(RADIUS_MD))
                .border_1()
                .border_color(lh.border)
                .bg(lh.background)
                .p_2()
                .gap_2()
                .child(
                    div()
                        .h(px(28.0))
                        .rounded(px(RADIUS_SM))
                        .border_1()
                        .border_color(lh.border)
                        .bg(lh.surface)
                        .px_2()
                        .flex()
                        .items_center()
                        .font_family(lh.mono_font.clone())
                        .text_size(px(TEXT_XS))
                        .child(Input::new(&self.provider_search_input).appearance(false)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .child(list),
                )
        });

        let deepgram_present = present_set.contains("DEEPGRAM_API_KEY");

        v_flex()
            .w_full()
            .gap_5()
            // 1. MODEL API KEYS
            .child(
                v_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        div()
                            .font_family(lh.mono_font.clone())
                            .text_size(px(TEXT_XS))
                            .text_color(muted)
                            .child("MODEL API KEYS"),
                    )
                    .child(stored_rows)
                    .child(
                        h_flex()
                            .id("add-provider-row")
                            .w_full()
                            .items_center()
                            .justify_between()
                            .rounded(px(RADIUS_SM))
                            .px_2()
                            .py_1p5()
                            .cursor_pointer()
                            .font_family(lh.mono_font.clone())
                            .text_size(px(TEXT_XS))
                            .text_color(muted)
                            .hover(move |s| s.bg(hover_bg).text_color(fg))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.provider_picker_open = !this.provider_picker_open;
                                if this.provider_picker_open {
                                    this.provider_search_input.focus_handle(cx).focus(window, cx);
                                }
                                cx.notify();
                            }))
                            .child("+ Add a provider")
                            .child(format!("{keyless_count}")),
                    )
                    .when_some(picker_panel, |el, p| el.child(p))
                    .when_some(editor_box, |el, e| el.child(e)),
            )
            // 2. SUBSCRIPTIONS (inert, matching settings-1.png)
            .child(
                v_flex()
                    .w_full()
                    .pt_4()
                    .border_t_1()
                    .border_color(lh.border)
                    .gap_3()
                    .child(
                        div()
                            .font_family(lh.mono_font.clone())
                            .text_size(px(TEXT_XS))
                            .text_color(muted)
                            .child("SUBSCRIPTIONS"),
                    )
                    .children(["ChatGPT", "GitHub Copilot", "Grok"].into_iter().map(|name| {
                        h_flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .font_family(lh.prose_font.clone())
                                    .text_size(px(16.0))
                                    .text_color(fg)
                                    .child(name),
                            )
                            .child(
                                div()
                                    .id(ElementId::Name(format!("sub-connect-{name}").into()))
                                    .px_2p5()
                                    .py_1()
                                    .rounded(px(RADIUS_MD))
                                    .border_1()
                                    .border_color(lh.border)
                                    .bg(lh.background)
                                    .font_family(lh.mono_font.clone())
                                    .text_size(px(TEXT_XS))
                                    .text_color(fg)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .tooltip(|window, cx| {
                                        Tooltip::new("Not ported yet").build(window, cx)
                                    })
                                    .child("Connect"),
                            )
                    })),
            )
            // 3. EXTERNAL CLI (inert, matching settings-1.png)
            .child(
                v_flex()
                    .w_full()
                    .pt_4()
                    .border_t_1()
                    .border_color(lh.border)
                    .gap_3()
                    .child(
                        div()
                            .font_family(lh.mono_font.clone())
                            .text_size(px(TEXT_XS))
                            .text_color(muted)
                            .child("EXTERNAL CLI"),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .font_family(lh.prose_font.clone())
                                    .text_size(px(16.0))
                                    .text_color(fg)
                                    .child("Claude Code"),
                            )
                            .child(
                                div()
                                    .id("claude-code-toggle-inert")
                                    .w(px(32.0))
                                    .h(px(18.0))
                                    .rounded_full()
                                    .border_1()
                                    .border_color(lh.border)
                                    .bg(lh.background)
                                    .p(px(2.0))
                                    .flex()
                                    .items_center()
                                    .tooltip(|window, cx| {
                                        Tooltip::new("Not ported yet").build(window, cx)
                                    })
                                    .child(div().size(px(12.0)).rounded_full().bg(muted)),
                            ),
                    ),
            )
            // 4. DICTATION (matches settings-1.png)
            .child(
                v_flex()
                    .w_full()
                    .pt_4()
                    .border_t_1()
                    .border_color(lh.border)
                    .gap_3()
                    .child(
                        div()
                            .font_family(lh.mono_font.clone())
                            .text_size(px(TEXT_XS))
                            .text_color(muted)
                            .child("DICTATION"),
                    )
                    .child(
                        h_flex()
                            .id("deepgram-key-row")
                            .w_full()
                            .items_center()
                            .justify_between()
                            .rounded(px(RADIUS_SM))
                            .px_1()
                            .py_1()
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_key_editor("DEEPGRAM_API_KEY".into(), window, cx);
                            }))
                            .child(
                                div()
                                    .font_family(lh.mono_font.clone())
                                    .text_size(px(TEXT_SM))
                                    .text_color(fg)
                                    .child("Deepgram"),
                            )
                            .child(
                                div()
                                    .font_family(lh.mono_font.clone())
                                    .text_size(px(TEXT_XS))
                                    .text_color(if deepgram_present {
                                        lh.lh_success
                                    } else {
                                        muted
                                    })
                                    .child(if deepgram_present { "configured" } else { "not set" }),
                            ),
                    )
                    // ─── STT4row ─── Parakeet local-model row (Download /
                    // Cancel / Remove + 1 s poll), where the STT4d
                    // pre-mic refusal deep-links. Shown unconditionally
                    // (the Deepgram row above is likewise unconditional):
                    // GPUI has no engine picker yet to gate it on, unlike
                    // the oracle (`keys-section.tsx:653`).
                    .child(self.render_parakeet_row(lh, cx))
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .font_family(lh.prose_font.clone())
                                    .text_size(px(16.0))
                                    .text_color(fg)
                                    .child("Dictation language"),
                            )
                            .child(
                                h_flex()
                                    .id("dictation-lang-inert")
                                    .items_center()
                                    .gap_2()
                                    .rounded(px(RADIUS_SM))
                                    .border_1()
                                    .border_color(lh.border)
                                    .bg(lh.background)
                                    .px_2p5()
                                    .py_1()
                                    .font_family(lh.mono_font.clone())
                                    .text_size(px(TEXT_XS))
                                    .text_color(fg)
                                    .tooltip(|window, cx| {
                                        Tooltip::new("Not ported yet").build(window, cx)
                                    })
                                    .child("English")
                                    .child(div().text_color(muted).child("▾")),
                            ),
                    ),
            )
    }

    fn render_agent_section(&self, lh: &LhTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let fg = lh.text;
        let muted = lh.text_muted;
        let hover_bg = lh.hover_surface;
        let query = self.model_search_input.read(cx).value().trim().to_lowercase();

        let slots: [(&'static str, &'static str, &'static str); 3] = [
            ("strong", "Strong", "The main model for your sessions"),
            (
                "cheap",
                "Cheap",
                "The assistants that research, build demos, and grade your work",
            ),
            (
                "vision",
                "Vision",
                "The assistants that draw and read PDFs",
            ),
        ];

        let mut slot_rows = v_flex().w_full().gap_4();
        for (slot_key, title, desc) in slots {
            let current = self.slot_value(slot_key);
            let model_label = current
                .map(|(_, id, _)| pretty_model(id))
                .unwrap_or_else(|| "—".to_string());
            let thinking_label = current
                .and_then(|(_, _, lvl)| lvl.clone())
                .unwrap_or_else(|| "—".to_string());
            let picker_open = self.active_slot_picker == Some(slot_key);

            let dropdown = picker_open.then(|| {
                let filtered: Vec<&ModelInfo> = self
                    .models
                    .iter()
                    .filter(|m| {
                        if slot_key == "vision" && !m.input.iter().any(|i| i == "image") {
                            return false;
                        }
                        model_matches_query(m, &query)
                    })
                    .take(80)
                    .collect();

                let mut rows = v_flex().w_full().gap(px(2.0));
                if self.models_loading && self.models.is_empty() {
                    rows = rows.child(
                        div()
                            .p_3()
                            .font_family(lh.mono_font.clone())
                            .text_size(px(TEXT_XS))
                            .text_color(muted)
                            .child("Loading models…"),
                    );
                } else if filtered.is_empty() {
                    rows = rows.child(
                        div()
                            .p_3()
                            .font_family(lh.mono_font.clone())
                            .text_size(px(TEXT_XS))
                            .text_color(muted)
                            .child(if self.models.is_empty() {
                                "No models — add a provider key in Providers"
                            } else {
                                "No models match."
                            }),
                    );
                } else {
                    for (idx, m) in filtered.into_iter().enumerate() {
                        let p = m.provider.clone();
                        let id = m.id.clone();
                        let is_sel = current
                            .map(|(cp, cid, _)| cp == &m.provider && cid == &m.id)
                            .unwrap_or(false);
                        let key_ok = m.key_present;
                        rows = rows.child(
                            h_flex()
                                .id(ElementId::Name(format!("slot-m-{slot_key}-{idx}").into()))
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .rounded(px(RADIUS_SM))
                                .px_2p5()
                                .py_1p5()
                                .when(is_sel, |el| el.bg(hover_bg))
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.pick_slot_model(slot_key, p.clone(), id.clone(), cx);
                                }))
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .font_family(lh.mono_font.clone())
                                                .text_size(px(TEXT_XS))
                                                .text_color(fg)
                                                .whitespace_nowrap()
                                                .overflow_hidden()
                                                .text_ellipsis()
                                                .child(
                                                    m.name
                                                        .clone()
                                                        .unwrap_or_else(|| pretty_model(&m.id)),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .font_family(lh.mono_font.clone())
                                                .text_size(px(10.0))
                                                .text_color(muted)
                                                .child(format!("{} · {}", m.provider, m.id)),
                                        ),
                                )
                                .child(
                                    div()
                                        .font_family(lh.mono_font.clone())
                                        .text_size(px(10.0))
                                        .text_color(if key_ok { lh.lh_success } else { muted })
                                        .child(if key_ok { "ready" } else { "no key" }),
                                ),
                        );
                    }
                }

                v_flex()
                    .mt_2()
                    .w_full()
                    .max_h(px(220.0))
                    .rounded(px(RADIUS_MD))
                    .border_1()
                    .border_color(lh.border)
                    .bg(lh.background)
                    .p_2()
                    .gap_2()
                    .child(
                        div()
                            .h(px(28.0))
                            .rounded(px(RADIUS_SM))
                            .border_1()
                            .border_color(lh.border)
                            .bg(lh.surface)
                            .px_2()
                            .flex()
                            .items_center()
                            .font_family(lh.mono_font.clone())
                            .text_size(px(TEXT_XS))
                            .child(Input::new(&self.model_search_input).appearance(false)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scrollbar()
                            .child(rows),
                    )
            });

            slot_rows = slot_rows.child(
                v_flex()
                    .w_full()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_4()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .font_family(lh.prose_font.clone())
                                            .text_size(px(16.0))
                                            .text_color(fg)
                                            .child(title),
                                    )
                                    .child(
                                        div()
                                            .font_family(lh.mono_font.clone())
                                            .text_size(px(TEXT_XS))
                                            .text_color(muted)
                                            .child(desc),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_2()
                                    .font_family(lh.mono_font.clone())
                                    .text_size(px(TEXT_XS))
                                    .child(
                                        h_flex()
                                            .id(ElementId::Name(
                                                format!("slot-model-btn-{slot_key}").into(),
                                            ))
                                            .h(px(30.0))
                                            .min_w(px(120.0))
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .rounded(px(RADIUS_SM))
                                            .border_1()
                                            .border_color(lh.border)
                                            .bg(lh.background)
                                            .px_2p5()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(hover_bg))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                if this.active_slot_picker == Some(slot_key) {
                                                    this.active_slot_picker = None;
                                                } else {
                                                    this.active_slot_picker = Some(slot_key);
                                                    this.model_search_input
                                                        .focus_handle(cx)
                                                        .focus(window, cx);
                                                }
                                                cx.notify();
                                            }))
                                            .child(div().text_color(fg).child(model_label))
                                            .child(div().text_color(muted).child("▾")),
                                    )
                                    .child(
                                        h_flex()
                                            .id(ElementId::Name(
                                                format!("slot-think-btn-{slot_key}").into(),
                                            ))
                                            .h(px(30.0))
                                            .w(px(80.0))
                                            .items_center()
                                            .justify_between()
                                            .rounded(px(RADIUS_SM))
                                            .border_1()
                                            .border_color(lh.border)
                                            .bg(lh.background)
                                            .px_2p5()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(hover_bg))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.cycle_slot_thinking(slot_key, cx);
                                            }))
                                            .child(div().text_color(fg).child(thinking_label))
                                            .child(div().text_color(muted).child("▾")),
                                    ),
                            ),
                    )
                    .when_some(dropdown, |el, d| el.child(d)),
            );
        }

        v_flex()
            .w_full()
            .gap_5()
            .child(
                v_flex()
                    .w_full()
                    .gap_3()
                    .child(
                        div()
                            .font_family(lh.mono_font.clone())
                            .text_size(px(TEXT_XS))
                            .text_color(muted)
                            .child("MODELS"),
                    )
                    .child(slot_rows)
                    // Model catalog refresh row
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .pt_1()
                            .child(
                                v_flex()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .font_family(lh.prose_font.clone())
                                            .text_size(px(16.0))
                                            .text_color(fg)
                                            .child("Model catalog"),
                                    )
                                    .child(
                                        div()
                                            .font_family(lh.mono_font.clone())
                                            .text_size(px(TEXT_XS))
                                            .text_color(muted)
                                            .child(if self.models_loading {
                                                "Refreshing…"
                                            } else {
                                                "Check Pi for new models"
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .id("refresh-model-catalog")
                                    .flex()
                                    .size(px(32.0))
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(RADIUS_MD))
                                    .border_1()
                                    .border_color(lh.border)
                                    .bg(lh.background)
                                    .text_color(fg)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh_models(cx);
                                    }))
                                    .child(Icon::new(LucideIcon::RefreshCw).size(px(14.0))),
                            ),
                    ),
            )
            .when_some(self.models_error.as_ref(), |el, err| {
                el.child(
                    div()
                        .rounded(px(RADIUS_SM))
                        .border_1()
                        .border_color(lh.lh_error.opacity(0.4))
                        .px_3()
                        .py_2()
                        .font_family(lh.mono_font.clone())
                        .text_size(px(TEXT_XS))
                        .text_color(lh.lh_error)
                        .child(err.clone()),
                )
            })
            .child(
                v_flex()
                    .w_full()
                    .pt_4()
                    .border_t_1()
                    .border_color(lh.border)
                    .gap_1()
                    .child(
                        div()
                            .font_family(lh.mono_font.clone())
                            .text_size(px(TEXT_XS))
                            .text_color(muted)
                            .child("TOOLS · CONTEXT · SYSTEM PROMPTS"),
                    )
                    .child(
                        div()
                            .font_family(lh.mono_font.clone())
                            .text_size(px(TEXT_XS))
                            .text_color(muted.opacity(0.75))
                            .child("Not ported yet"),
                    ),
            )
    }

    /// The Parakeet local-model row (oracle `ParakeetDictationSettings`,
    /// `:134-144`): label + state hint, the single state-driven button,
    /// the download progress bar while downloading, the on-device
    /// privacy line, and the error line. Rendered in the Providers
    /// DICTATION block next to Deepgram — the section the STT4d
    /// pre-mic refusal deep-links to (`dictation.rs`).
    /// parity: learnharness/components/settings/dictation-settings.tsx:134-144 — spec spike parakeet §4.5
    fn render_parakeet_row(
        &self,
        lh: &LhTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let fg = lh.text;
        let muted = lh.text_muted;
        let hover_bg = lh.hover_surface;
        let view = parakeet_row_view(
            self.parakeet_status.as_ref(),
            self.parakeet_error.as_deref(),
        );
        let busy = self.parakeet_busy;

        let mut root = v_flex()
            .w_full()
            .gap_1()
            .child(
                h_flex()
                    .id("parakeet-model-row")
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(
                                div()
                                    .font_family(lh.prose_font.clone())
                                    .text_size(px(16.0))
                                    .text_color(fg)
                                    .child(PARAKEET_ROW_LABEL),
                            )
                            .child(
                                div()
                                    .font_family(lh.mono_font.clone())
                                    .text_size(px(TEXT_XS))
                                    .text_color(muted)
                                    .child(view.hint.clone()),
                            ),
                    )
                    .when_some(view.button_label, |el, label| {
                        el.child(
                            div()
                                .id("parakeet-model-action-btn")
                                .flex_shrink_0()
                                .px_2()
                                .py_1()
                                .rounded(px(RADIUS_SM))
                                .border_1()
                                .border_color(lh.border)
                                .bg(lh.background)
                                .font_family(lh.mono_font.clone())
                                .text_size(px(TEXT_XS))
                                .text_color(fg)
                                .cursor_pointer()
                                .when(busy, |el| el.opacity(0.4))
                                .hover(move |s| s.bg(hover_bg))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.parakeet_row_button_clicked(cx);
                                }))
                                .child(label),
                        )
                    }),
            );

        if let Some(fraction) = view.progress_fraction {
            root = root.child(
                h_flex()
                    .id("parakeet-model-progress")
                    .w_full()
                    .h(px(4.0))
                    .rounded_full()
                    .overflow_hidden()
                    .bg(lh.border)
                    .child(
                        div()
                            .h_full()
                            .w(relative(fraction as f32))
                            .bg(fg),
                    ),
            );
        }

        root = root
            .child(
                div()
                    .font_family(lh.mono_font.clone())
                    .text_size(px(TEXT_XS))
                    .text_color(muted.opacity(0.75))
                    .child(
                        "Audio is processed on the machine running LearnHarness, without a cloud transcription service.",
                    ),
            )
            .when_some(view.error.as_ref(), |el, err| {
                el.child(
                    div()
                        .font_family(lh.mono_font.clone())
                        .text_size(px(TEXT_XS))
                        .text_color(lh.lh_error)
                        .child(err.clone()),
                )
            });

        root
    }

    fn render_unported_section(&self, lh: &LhTheme) -> impl IntoElement {
        v_flex()
            .w_full()
            .gap_2()
            .when(self.section == SettingsSection::Keyboard, |el| {
                el.child(
                    div()
                        .font_family(lh.mono_font.clone())
                        .text_size(px(TEXT_XS))
                        .text_color(lh.text_muted)
                        .child("Stored on this device"),
                )
            })
            .child(
                div()
                    .pt_2()
                    .font_family(lh.mono_font.clone())
                    .text_size(px(TEXT_SM))
                    .text_color(lh.text_muted.opacity(0.8))
                    .child("Not ported yet"),
            )
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lh = LhTheme::global(cx).clone();
        let fg = lh.text;
        let muted = lh.text_muted;
        let hover_bg = lh.hover_surface;

        let core_sections = [
            SettingsSection::Providers,
            SettingsSection::Agent,
            SettingsSection::Appearance,
            SettingsSection::Graph,
            SettingsSection::Keyboard,
            SettingsSection::General,
        ];
        let plugin_sections = [
            SettingsSection::CorePlugins,
            SettingsSection::CommunityPlugins,
        ];

        let mut nav = v_flex()
            .w(px(192.0))
            .flex_shrink_0()
            .h_full()
            .border_r_1()
            .border_color(lh.border)
            .p_2()
            .gap_1()
            .font_family(lh.mono_font.clone());

        for sec in core_sections {
            let active = self.section == sec;
            nav = nav.child(
                h_flex()
                    .id(ElementId::Name(format!("settings-nav-{sec:?}").into()))
                    .w_full()
                    .items_center()
                    .gap_2()
                    .rounded(px(RADIUS_SM))
                    .px_3()
                    .py_1p5()
                    .cursor_pointer()
                    .text_size(px(TEXT_SM))
                    .when(active, |el| el.bg(hover_bg).text_color(fg))
                    .when(!active, |el| {
                        el.text_color(muted)
                            .hover(move |s| s.bg(hover_bg).text_color(fg))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.section = sec;
                        this.active_slot_picker = None;
                        this.provider_picker_open = false;
                        cx.notify();
                    }))
                    .child(Icon::new(sec.icon()).size(px(14.0)))
                    .child(sec.label()),
            );
        }

        nav = nav.child(div().my_2().w_full().border_t_1().border_color(lh.border));

        for sec in plugin_sections {
            let active = self.section == sec;
            nav = nav.child(
                h_flex()
                    .id(ElementId::Name(format!("settings-nav-{sec:?}").into()))
                    .w_full()
                    .items_center()
                    .gap_2()
                    .rounded(px(RADIUS_SM))
                    .px_3()
                    .py_1p5()
                    .cursor_pointer()
                    .text_size(px(TEXT_SM))
                    .when(active, |el| el.bg(hover_bg).text_color(fg))
                    .when(!active, |el| {
                        el.text_color(muted)
                            .hover(move |s| s.bg(hover_bg).text_color(fg))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.section = sec;
                        cx.notify();
                    }))
                    .child(Icon::new(sec.icon()).size(px(14.0)))
                    .child(sec.label()),
            );
        }

        nav = nav.child(div().my_2().w_full().border_t_1().border_color(lh.border));

        // ─── STT4row ─── 1 s Parakeet status poll lives only while the
        // Providers section (the row's home) is shown; ensure is
        // idempotent and the loop self-terminates on section change.
        if self.section == SettingsSection::Providers {
            self.ensure_parakeet_poll(cx);
        }

        let body: AnyElement = match self.section {
            SettingsSection::Providers => self.render_providers_section(&lh, cx).into_any_element(),
            SettingsSection::Agent => self.render_agent_section(&lh, cx).into_any_element(),
            _ => self.render_unported_section(&lh).into_any_element(),
        };

        h_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(nav)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_y_scrollbar()
                    .px_6()
                    .py_5()
                    .gap_4()
                    .when_some(self.error_message.as_ref(), |el, err| {
                        el.child(
                            div()
                                .rounded(px(RADIUS_SM))
                                .border_1()
                                .border_color(lh.lh_error.opacity(0.4))
                                .px_3()
                                .py_2()
                                .font_family(lh.mono_font.clone())
                                .text_size(px(TEXT_XS))
                                .text_color(lh.lh_error)
                                .child(err.clone()),
                        )
                    })
                    .when_some(self.status_message.as_ref(), |el, msg| {
                        el.child(
                            div()
                                .rounded(px(RADIUS_SM))
                                .border_1()
                                .border_color(lh.lh_success.opacity(0.4))
                                .bg(lh.lh_success.opacity(0.08))
                                .px_3()
                                .py_2()
                                .font_family(lh.mono_font.clone())
                                .text_size(px(TEXT_XS))
                                .text_color(lh.lh_success)
                                .child(msg.clone()),
                        )
                    })
                    .child(
                        div()
                            .font_family(lh.mono_font.clone())
                            .text_size(px(TEXT_BASE))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(fg)
                            .child(self.section.heading()),
                    )
                    .child(body),
            )
    }
}

/// Render the centered `920×620` Settings modal backdrop + frame over the app shell.
pub fn render_settings_modal(
    settings_entity: &Entity<SettingsView>,
    cx: &Context<LearnHarnessApp>,
) -> impl IntoElement {
    let lh = LhTheme::global(cx).clone();
    let fg = lh.text;
    let muted = lh.text_muted;
    let hover_bg = lh.hover_surface;

    let modal_shadow = vec![BoxShadow {
        color: rgba(0x00000080).into(),
        offset: point(px(0.0), px(20.0)),
        blur_radius: px(40.0),
        spread_radius: px(-8.0),
        inset: false,
    }];

    div()
        .id("settings-modal-backdrop")
        // Block hover and clicks from reaching the UI behind the overlay.
        .occlude()
        .absolute()
        .inset_0()
        .bg(lh.background.opacity(0.80))
        .flex()
        .items_center()
        .justify_center()
        .p_6()
        .on_click(cx.listener(|this, _, _, cx| {
            this.close_settings(cx);
        }))
        .child(
            v_flex()
                .id("settings-modal-frame")
                .w(px(920.0))
                .h(px(620.0))
                .max_w_full()
                .max_h_full()
                .rounded(px(6.0))
                .border_1()
                .border_color(lh.border)
                .bg(lh.surface)
                .overflow_hidden()
                .shadow(modal_shadow)
                // Clicks inside must not reach the backdrop's close handler:
                // GPUI bubbles mouse events to parents unless stopped.
                .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
                // 60px header with CMU Serif "Settings" (25px) + close X
                .child(
                    h_flex()
                        .h(px(60.0))
                        .w_full()
                        .flex_shrink_0()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(lh.border)
                        .px_5()
                        .child(
                            div()
                                .font_family(lh.title_font.clone())
                                .text_size(px(TEXT_2XL))
                                .font_weight(if lh.session_name_serif {
                                    FontWeight::BOLD
                                } else {
                                    FontWeight::BLACK
                                })
                                .text_color(fg)
                                .child("Settings"),
                        )
                        .child(
                            div()
                                .id("settings-close-btn")
                                .flex()
                                .size(px(28.0))
                                .items_center()
                                .justify_center()
                                .rounded(px(RADIUS_SM))
                                .text_color(muted)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg).text_color(fg))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.close_settings(cx);
                                }))
                                .child(Icon::new(LucideIcon::X).size(px(14.0))),
                        ),
                )
                .child(settings_entity.clone()),
        )
}

/// Case-insensitive substring filter over provider, id, and display name.
pub fn model_matches_query(model: &ModelInfo, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    model.provider.to_lowercase().contains(query_lower)
        || model.id.to_lowercase().contains(query_lower)
        || model
            .name
            .as_deref()
            .map(|n| n.to_lowercase().contains(query_lower))
            .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::model_matches_query;
    use super::{
        parakeet_mb, parakeet_row_action, parakeet_row_view, ParakeetRowAction,
    };
    use lh_server::ModelInfo;
    use lh_server::local_stt::{LocalSttModelState, LocalSttStatus};

    fn sample_model() -> ModelInfo {
        ModelInfo {
            provider: "anthropic".into(),
            id: "claude-sonnet-4".into(),
            name: Some("Claude Sonnet 4".into()),
            api: None,
            reasoning: true,
            input: vec!["text".into()],
            context_window: Some(200_000),
            max_tokens: Some(8192),
            thinking_levels: vec![],
            key_present: true,
            cost: None,
            input_limits: None,
        }
    }

    // ─── STT4row ─── pure state → row mapping tests (fixture statuses
    // only: no bridge, no download, no network — the action paths are
    // exercised against the real service in lh-server's local_stt tests).
    // parity: learnharness/components/settings/dictation-settings.tsx:86,133-143 — spec spike parakeet §1.3

    fn parakeet_status(state: LocalSttModelState, total_bytes: u64) -> LocalSttStatus {
        LocalSttStatus {
            state,
            total_bytes,
            id: "parakeet-tdt-0.6b-v3-int8".to_string(),
            label: "Parakeet v3".to_string(),
        }
    }

    #[test]
    fn parakeet_missing_shows_download_and_model_error() {
        let status = parakeet_status(
            LocalSttModelState::Missing {
                error: Some("Model download stalled".to_string()),
            },
            670_576_784,
        );
        let view = parakeet_row_view(Some(&status), None);
        assert_eq!(view.button_label, Some("Download"));
        assert_eq!(view.hint, "Download · 671 MB");
        assert_eq!(view.progress_fraction, None);
        assert_eq!(view.error.as_deref(), Some("Model download stalled"));
        assert_eq!(parakeet_row_action(&status), ParakeetRowAction::Download);
    }

    #[test]
    fn parakeet_transient_error_takes_precedence_over_model_error() {
        let status = parakeet_status(
            LocalSttModelState::Missing {
                error: Some("Model download stalled".to_string()),
            },
            670_576_784,
        );
        let view = parakeet_row_view(Some(&status), Some("Could not check speech model"));
        assert_eq!(view.error.as_deref(), Some("Could not check speech model"));
        // No recorded model error and no transient error: nothing shown.
        let clean = parakeet_status(
            LocalSttModelState::Missing { error: None },
            670_576_784,
        );
        assert_eq!(parakeet_row_view(Some(&clean), None).error, None);
    }

    #[test]
    fn parakeet_downloading_shows_cancel_progress_and_remove_action() {
        // Cancel is the remove action: the oracle issues DELETE from
        // the downloading state (dictation-settings.tsx:136-137).
        let status = parakeet_status(
            LocalSttModelState::Downloading {
                received_bytes: 335_500_000,
            },
            671_000_000,
        );
        let view = parakeet_row_view(Some(&status), None);
        assert_eq!(view.button_label, Some("Cancel"));
        assert_eq!(view.hint, "Downloading 336 MB of 671 MB…");
        assert_eq!(view.progress_fraction, Some(0.5));
        assert_eq!(view.error, None);
        assert_eq!(parakeet_row_action(&status), ParakeetRowAction::Remove);
    }

    #[test]
    fn parakeet_progress_is_clamped_and_zero_total_is_empty() {
        let over = parakeet_status(
            LocalSttModelState::Downloading {
                received_bytes: 900_000_000,
            },
            671_000_000,
        );
        assert_eq!(
            parakeet_row_view(Some(&over), None).progress_fraction,
            Some(1.0)
        );
        let zero = parakeet_status(
            LocalSttModelState::Downloading { received_bytes: 0 },
            0,
        );
        assert_eq!(
            parakeet_row_view(Some(&zero), None).progress_fraction,
            Some(0.0)
        );
    }

    #[test]
    fn parakeet_ready_shows_remove() {
        let status = parakeet_status(LocalSttModelState::Ready, 670_576_784);
        let view = parakeet_row_view(Some(&status), None);
        assert_eq!(view.button_label, Some("Remove"));
        assert_eq!(view.hint, "Ready · 671 MB");
        assert_eq!(view.progress_fraction, None);
        assert_eq!(parakeet_row_action(&status), ParakeetRowAction::Remove);
    }

    #[test]
    fn parakeet_checking_before_first_poll() {
        let view = parakeet_row_view(None, None);
        assert_eq!(view.hint, "Checking model…");
        assert_eq!(view.button_label, None);
        assert_eq!(view.progress_fraction, None);
        assert_eq!(view.error, None);
    }

    #[test]
    fn parakeet_mb_rounds_like_oracle() {
        // Math.round(bytes / 1_000_000) (dictation-settings.tsx:86).
        assert_eq!(parakeet_mb(670_576_784), "671 MB");
        assert_eq!(parakeet_mb(123_456_789), "123 MB");
        assert_eq!(parakeet_mb(0), "0 MB");
    }

    #[test]
    fn model_filter_matches_provider_id_and_name() {
        let m = sample_model();
        assert!(model_matches_query(&m, ""));
        assert!(model_matches_query(&m, "anthro"));
        assert!(model_matches_query(&m, "sonnet-4"));
        assert!(model_matches_query(&m, "claude sonnet"));
        assert!(!model_matches_query(&m, "gemini"));
    }
}
