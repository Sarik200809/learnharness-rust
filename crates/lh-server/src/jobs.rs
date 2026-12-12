//! Background jobs: the runner, the wake pipeline, abort/recovery and
//! tool dispatch. TS: `src/server/jobs.ts` (wake pipeline),
//! `src/agent/subagents/runner.ts` (`createJobRunner`), `src/agent/tools/jobs.ts`
//! (dispatch/admission/acks), `src/agent/subagents/pi-run.ts` (usage fold),
//! `src/agent/subagents/aborts.ts` (live registry). Spec 03 §4, design D2.
//!
//! INTERIM (visual only, V4 pending):
//! - The research kind runner (D3 + D4 pdf tools) carries the real
//!   `web_search`/`web_fetch` + `web_fetch_pdf`/`pdf_*` tool set with
//!   the verbatim researcher prompt, behind a per-job temp dir.
//! - The pdf kind runner (D4) is the real driver loop over
//!   `PiClient::run_agent` (finish_turn=end per turn, real tool
//!   execution between calls, unread-finish gate) — see
//!   `run_pdf_reader_driver`.
//! - The demo kind runner (V3) is the real builder loop: headless
//!   unavailable pre-check, `write_demo`/`run_demo` tools against the
//!   `lh-browser` verifier seam, and the final-verification gate —
//!   see `run_demo_job`. The `demo` dispatch decl left
//!   `NOT_YET_EXECUTABLE` with it.
//! - The visual kind runner (V4) is the real maker loop over
//!   `PiClient::run_agent` in driver-stub mode (`finish_turn` ends
//!   each Pi turn, the real write/edit/render/crop tools execute
//!   between calls, unlooked finishes are gated) — see
//!   `run_visual_maker_driver`. The TS unavailable pre-check quirk
//!   is preserved: without a system Chrome/Chromium the job fails
//!   before the first model call, even though rendering is native.
//! - Visual/pdf admission (D4 deepened): both-set rejection, image
//!   magic-byte sniff + size, PDF page-count check for visual.
//!
//! D2a contract: job runs set `AgentRunParams.worker_concurrency`
//! (fresh settings value) and `bypass_worker_admission: false`;
//! teacher turns set `None`/`false`; the compaction summarizer sets
//! `bypass_worker_admission: true`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use lh_browser::RunDemoOptions;
use lh_core::ids::{new_id, now_ms};
use lh_core::jobs::{
    accumulate_job_usage, build_abort_steer, build_job_failure_steer, build_probe_handoff_steer,
    build_subagent_steer, host_of, is_builtin_job_kind, is_subagent_failure, parse_sources,
    pi_usage_to_step, steer_delivered, CreateJobInit, JobRecord, JobUsage,
};
use lh_core::messages;
use lh_core::settings::Settings;
use lh_pi_client::RunHandler;
use lh_pi_protocol::{
    AgentRunParams, FauxScript, FinishTurnParams, FinishTurnResult, Hooks, ModelSpec,
    ToolExecuteParams, ToolResult,
};
use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;

use crate::app::{App, AppError, AppEvent};

// ─── constants (TS) ─────────────────────────────────────────────────────────

const POLL_MS: u64 = 400;
const GRACE_MS: u64 = 750;
const RETRY_BACKOFF_MS: [u64; 4] = [500, 1000, 2000, 5000];
const SWEEP_THROTTLE_MS: i64 = 30_000;
const MAX_LEARNER_IMAGE_BYTES: u64 = 25 * 1024 * 1024;

const RESEARCH_ACK: &str = "This call is fire-and-forget: continue your turn and keep teaching — do not wait, poll, or mention waiting. The researched brief arrives as a new message when ready and the lesson resumes from it; cite its sources when you use them.";
const DEMO_ACK: &str = "This call is fire-and-forget: continue your turn and keep teaching — do not wait, poll, or mention waiting. The tested demo arrives as a new message when ready and is rendered in the lesson; teach with it then.";
const VISUAL_ACK: &str = "This call is fire-and-forget: continue your turn and keep teaching — do not wait, poll, or mention waiting. The verified figure arrives as a new message when ready and is rendered in the lesson; reference it then.";
const PDF_ACK: &str = "This call is fire-and-forget: continue your turn and keep teaching — do not wait, poll, or mention waiting. The document brief arrives as a new message when ready; weave it into the lesson and cite its pages.";

fn ack_for(kind: &str) -> &'static str {
    match kind {
        "research" => RESEARCH_ACK,
        "demo" => DEMO_ACK,
        "visual" => VISUAL_ACK,
        _ => PDF_ACK,
    }
}

// parity: learnharness/src/core/settings.ts:121-127 — spec 03 §4.2
const MODELS_NOT_CONFIGURED_ERROR: &str = "No model configured — set up your models first";

// ─── registry types ─────────────────────────────────────────────────────────

pub(crate) struct JobRunEntry {
    pub run_id: String,
    pub cancel: CancellationToken,
}

#[derive(Default)]
pub(crate) struct SteerFlags {
    pub waking: bool,
    pub deferred: bool,
    pub handed_to: Option<String>,
    pub wake_run_id: Option<String>,
}

pub(crate) struct QueuedSteer {
    pub steer: Value,
    pub flags: Mutex<SteerFlags>,
}

impl QueuedSteer {
    fn new(steer: Value) -> Self {
        Self {
            steer,
            flags: Mutex::new(SteerFlags::default()),
        }
    }
    pub(crate) fn id(&self) -> &str {
        self.steer
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }
    fn custom_type(&self) -> &str {
        self.steer
            .get("customType")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }
}

#[derive(Default)]
pub(crate) struct WakeStateInner {
    pub queues: HashMap<String, Vec<Arc<QueuedSteer>>>,
    pub user_steers: HashMap<String, Vec<Value>>,
    pub live_agents: HashMap<String, String>,
    pub pumping: HashSet<String>,
    pub failed_handoffs: HashSet<String>,
    pub automatic_deferred: HashSet<String>,
    pub last_sweep_ms: i64,
}

/// Outcome of a wake-turn admission. TS maps these to HTTP 200/403/409
/// (jobs.ts pump); `Failed` is any other non-200 (503/500/throw).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeStatus {
    Accepted,
    Forbidden,
    Conflict,
    Failed,
}

/// The wake-turn seam: production is `turn::start_wake_turn`; tests
/// inject a scripted runner. TS: `TurnRunner` (jobs.ts:84).
#[async_trait]
pub trait WakeRunner: Send + Sync {
    async fn run_wake(&self, app: App, chat_id: &str, steers: Vec<Value>) -> WakeStatus;
}

pub struct ProductionWakeRunner;

#[async_trait]
impl WakeRunner for ProductionWakeRunner {
    async fn run_wake(&self, app: App, chat_id: &str, steers: Vec<Value>) -> WakeStatus {
        crate::turn::start_wake_turn(&app, chat_id, steers).await
    }
}

/// Result of `abort_job` (TS `AbortOutcome`, jobs.ts:441-444).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbortJobOutcome {
    Done,
    NotFound,
    NotRunning,
}

/// One running job joined for the activity dock. TS `ActivityJob`
/// (observability.ts:52-56): the record plus cost/title/context limit.
#[derive(Debug, Clone)]
pub struct ActivityJob {
    pub job: JobRecord,
    pub cost_usd: Option<f64>,
    pub title: String,
    pub context_limit: Option<u64>,
}

// ─── small helpers ──────────────────────────────────────────────────────────

fn patch(pairs: Vec<(&str, Value)>) -> Map<String, Value> {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    m
}

fn job_id_of(steer: &Value) -> Option<String> {
    steer
        .get("details")
        .and_then(|d| d.get("jobId"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn chat_id_of(app: &App, steer: &Value) -> String {
    if steer.get("customType").and_then(Value::as_str) == Some("probe-handoff") {
        if let Some(c) = steer
            .get("details")
            .and_then(|d| d.get("chatId"))
            .and_then(Value::as_str)
        {
            return c.to_string();
        }
    }
    if let Some(job_id) = job_id_of(steer) {
        if let Some(job) = app.inner.jobs.get_job(&job_id) {
            return job.chat_id().to_string();
        }
    }
    steer
        .get("details")
        .and_then(|d| d.get("chatId"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

pub(crate) fn is_job_live(app: &App, job_id: &str) -> bool {
    // parity: learnharness/src/agent/subagents/aborts.ts:47-49
    app.inner.job_runs.lock().unwrap().contains_key(job_id)
}

pub(crate) fn any_live_job_for_chat(app: &App, chat_id: &str) -> bool {
    let runs = app.inner.job_runs.lock().unwrap();
    runs.keys().any(|job_id| {
        app.inner
            .jobs
            .get_job(job_id)
            .is_some_and(|j| j.chat_id() == chat_id)
    })
}

fn still_running(app: &App, job_id: &str) -> bool {
    app.inner
        .jobs
        .get_job(job_id)
        .is_some_and(|j| j.status() == "running")
}

/// Subscription providers have no background consent in this build
/// (delegated D2 default: `background_allowed = false` until the
/// subscription cycle ports). TS: `isSubscriptionProvider`
/// (subscription-connections.ts:5) — `chatgpt` plus the native
/// logical ids (`github-copilot-subscription`, `xai-subscription`,
/// contracts/subscriptions.ts:8-9); every other provider is allowed.
/// The set itself is the pure `lh-core` law (S1); this wrapper keeps
/// the server's existing call sites.
pub(crate) fn is_subscription_provider(provider: &str) -> bool {
    lh_core::subscription::is_subscription_provider(provider)
}

fn conversation_provider(app: &App, record: &lh_core::chat::ChatRecord) -> Option<String> {
    if let Some((provider, _)) = record.model_override() {
        return Some(provider);
    }
    let settings = app.inner.settings.load().unwrap_or_default();
    settings.model_slot("strong").map(|s| s.provider)
}

/// TS `connectionBackgroundAllowed` (subscription-connections.ts:11-15)
/// against an injected registry. Production passes the DISABLED
/// registry (S1 flip OFF, brief §4): subscription providers → false,
/// all others → true — today's narrowing, preserved. Tests inject
/// fake connection state through the same seam (brief DD-8).
pub(crate) fn connection_background_allowed_in(
    provider: &str,
    registry: &lh_core::subscription::SubscriptionConnectionRegistry,
) -> bool {
    registry.connection_background_allowed(Some(provider))
}

/// Production consent read: the disabled registry, so this is exactly
/// the pre-S1 narrowing until the S3 flip lands live state.
pub(crate) fn connection_background_allowed(provider: &str) -> bool {
    connection_background_allowed_in(
        provider,
        &lh_core::subscription::SubscriptionConnectionRegistry::disabled(),
    )
}

/// TS `connectionBackgroundAllowed` narrowed by the D2 delegation:
/// subscription providers → false, all others → true. A chat that
/// fails to load still refuses (existing Rust law, unchanged).
pub(crate) fn background_allowed(app: &App, chat_id: &str) -> bool {
    let Ok(record) = app.load_chat(chat_id) else {
        return false;
    };
    match conversation_provider(app, &record) {
        Some(p) => connection_background_allowed(&p),
        None => true,
    }
}

fn automatic_follow_up_allowed(app: &App, chat_id: &str, run_id: Option<&str>) -> bool {
    if let Some(run_id) = run_id {
        if app
            .inner
            .wake
            .lock()
            .unwrap()
            .automatic_deferred
            .contains(run_id)
        {
            return false;
        }
    }
    background_allowed(app, chat_id)
}

// ─── store wrappers (the ONLY job-record writers; JobsChanged) ─────────────

impl App {
    pub(crate) fn job_create(&self, init: CreateJobInit) -> Result<JobRecord, AppError> {
        let chat_id = init.chat_id.clone();
        let record = self
            .inner
            .jobs
            .create_job(init)
            .map_err(|e| AppError::Store(e.to_string()))?;
        self.emit(AppEvent::JobsChanged { chat_id });
        Ok(record)
    }

    pub(crate) fn job_update(&self, id: &str, patch: &Map<String, Value>) -> Option<JobRecord> {
        match self.inner.jobs.update_job(id, patch) {
            Ok(Some(record)) => {
                let chat_id = record.chat_id().to_string();
                self.emit(AppEvent::JobsChanged { chat_id });
                Some(record)
            }
            Ok(None) => None,
            Err(e) => {
                tracing::warn!(job_id = id, error = %e, "job update failed");
                None
            }
        }
    }

    pub(crate) fn job_delete_for_chat(&self, chat_id: &str) -> usize {
        let removed = self.inner.jobs.delete_jobs_for_chat(chat_id);
        if removed > 0 {
            self.emit(AppEvent::JobsChanged {
                chat_id: chat_id.to_string(),
            });
        }
        removed
    }

    /// Inject the wake-turn runner (tests). `None` restores production.
    pub fn set_wake_runner(&self, runner: Option<Arc<dyn WakeRunner>>) {
        *self.inner.wake_runner.lock().unwrap() = runner;
    }

    pub(crate) fn wake_runner(&self) -> Arc<dyn WakeRunner> {
        self.inner
            .wake_runner
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| Arc::new(ProductionWakeRunner))
    }
}

// ─── provider keys / engine resolution ──────────────────────────────────────

/// TS `AUTH_PROVIDER_KEYS` (core/auth-keys.ts:108-145): (provider id,
/// env var, legacy env var, label).
const AUTH_PROVIDER_KEYS: &[(&str, &str, Option<&str>, &str)] = &[
    ("ant-ling", "ANT_LING_API_KEY", None, "Ant Ling"),
    ("anthropic", "ANTHROPIC_API_KEY", None, "Anthropic"),
    ("baseten", "BASETEN_API_KEY", None, "Baseten"),
    ("cerebras", "CEREBRAS_API_KEY", None, "Cerebras"),
    ("deepseek", "DEEPSEEK_API_KEY", None, "DeepSeek"),
    ("fireworks", "FIREWORKS_API_KEY", None, "Fireworks"),
    ("google", "GEMINI_API_KEY", None, "Google"),
    ("groq", "GROQ_API_KEY", None, "Groq"),
    ("huggingface", "HF_TOKEN", None, "Hugging Face"),
    ("kimi-coding", "KIMI_API_KEY", None, "Kimi For Coding"),
    ("meta", "META_API_KEY", None, "Meta"),
    ("minimax", "MINIMAX_API_KEY", None, "MiniMax"),
    ("minimax-cn", "MINIMAX_CN_API_KEY", None, "MiniMax CN"),
    ("mistral", "MISTRAL_API_KEY", None, "Mistral"),
    ("moonshotai", "MOONSHOT_API_KEY", None, "Moonshot AI"),
    ("moonshotai-cn", "MOONSHOT_API_KEY", None, "Moonshot AI CN"),
    ("nvidia", "NVIDIA_API_KEY", None, "NVIDIA"),
    ("openai", "OPENAI_API_KEY", None, "OpenAI"),
    ("opencode", "OPENCODE_API_KEY", None, "OpenCode Zen"),
    ("opencode-go", "OPENCODE_API_KEY", None, "OpenCode Go"),
    ("openrouter", "OPENROUTER_API_KEY", None, "OpenRouter"),
    (
        "qwen-token-plan",
        "QWEN_TOKEN_PLAN_TEAM_API_KEY",
        Some("QWEN_TOKEN_PLAN_API_KEY"),
        "Qwen Token Plan Team",
    ),
    (
        "qwen-token-plan-cn",
        "QWEN_TOKEN_PLAN_TEAM_CN_API_KEY",
        Some("QWEN_TOKEN_PLAN_CN_API_KEY"),
        "Qwen Token Plan Team CN",
    ),
    (
        "qwen-token-plan-individual",
        "QWEN_TOKEN_PLAN_INDIVIDUAL_API_KEY",
        Some("QWEN_TOKEN_PLAN_API_KEY"),
        "Qwen Token Plan Individual",
    ),
    (
        "qwen-token-plan-individual-cn",
        "QWEN_TOKEN_PLAN_INDIVIDUAL_CN_API_KEY",
        Some("QWEN_TOKEN_PLAN_CN_API_KEY"),
        "Qwen Token Plan Individual CN",
    ),
    ("radius", "RADIUS_API_KEY", None, "Radius"),
    ("together", "TOGETHER_API_KEY", None, "Together"),
    ("typesafe", "TYPESAFE_API_KEY", None, "TypeSafe"),
    (
        "vercel-ai-gateway",
        "AI_GATEWAY_API_KEY",
        None,
        "Vercel AI Gateway",
    ),
    ("xai", "XAI_API_KEY", None, "xAI"),
    ("xiaomi", "XIAOMI_API_KEY", None, "Xiaomi"),
    (
        "xiaomi-token-plan-ams",
        "XIAOMI_TOKEN_PLAN_AMS_API_KEY",
        None,
        "Xiaomi Token Plan AMS",
    ),
    (
        "xiaomi-token-plan-cn",
        "XIAOMI_TOKEN_PLAN_CN_API_KEY",
        None,
        "Xiaomi Token Plan CN",
    ),
    (
        "xiaomi-token-plan-sgp",
        "XIAOMI_TOKEN_PLAN_SGP_API_KEY",
        None,
        "Xiaomi Token Plan SGP",
    ),
    ("zai", "ZAI_API_KEY", None, "Z.AI"),
    (
        "zai-coding-cn",
        "ZAI_CODING_CN_API_KEY",
        None,
        "Z.AI Coding CN",
    ),
];

/// TS `providerKeyPresent` (server/keys.ts:199-207), narrowed to what
/// this build can know: env/file key presence for table providers,
/// present-by-definition for providers outside the table, the custom
/// endpoint's base URL, and `false` for subscription providers
/// (no subscription cycle ported — they also fail background consent).
pub(crate) fn provider_key_present(app: &App, provider: &str) -> bool {
    if provider == "faux" {
        return true;
    }
    if provider == "claude-code" {
        // Approximate `claudeCodeAvailable` (keys.ts:203) with the
        // settings enable switch; the desktop setup check is not ported.
        let settings = app.inner.settings.load().unwrap_or_default();
        return settings
            .0
            .get("claudeCode")
            .and_then(|c| c.get("enabled"))
            .and_then(Value::as_bool)
            == Some(true);
    }
    if is_subscription_provider(provider) {
        return false;
    }
    if provider == "custom" {
        // TS `providerKeyPresent` for custom is provider availability
        // (`keys.ts:200`): the endpoint is installed only when ready
        // (usable + binding match + keyless-or-authorized key).
        return crate::turn::custom_provider_spec(app).is_some();
    }
    let Some((_, env_var, legacy, _)) = AUTH_PROVIDER_KEYS
        .iter()
        .find(|(id, _, _, _)| *id == provider)
    else {
        return true; // absent from the table: no key to gate (keys.ts:206)
    };
    let present = app.inner.auth.present_keys();
    present.iter().any(|k| k == env_var) || legacy.is_some_and(|l| present.iter().any(|k| k == l))
}

/// TS `providerKeyMissing` envelope error line (settings.ts:172-180).
/// `pub(crate)`: shared with the extraction admission seam.
pub(crate) fn provider_key_missing_error(provider: &str) -> String {
    if provider == "claude-code" {
        return "Claude Code is unavailable. Enable and set it up in Settings → Providers."
            .to_string();
    }
    let label = AUTH_PROVIDER_KEYS
        .iter()
        .find(|(id, _, _, _)| *id == provider)
        .map(|(_, _, _, label)| *label)
        .unwrap_or(provider);
    format!("No {label} key is set — add one in Settings → Providers")
}

/// The fresh-settings worker limit for a job run, narrowed to the
/// protocol's `u32`. TS: `effectiveSettings().agent.workerRequestConcurrency`
/// (settings-resolution.ts:211; factory default 8).
fn worker_concurrency_of(settings: &Settings) -> u32 {
    u32::try_from(settings.worker_request_concurrency()).unwrap_or(u32::MAX)
}

/// kind → (ModelRole, slot). TS `KIND_ROLE` (runner.ts:125-130) and
/// `ROLE_SLOT` (settings.ts:329-339).
fn kind_slot(kind: &str) -> Option<(&'static str, &'static str)> {
    match kind {
        "research" => Some(("researcher", "cheap")),
        "demo" => Some(("demoBuilder", "cheap")),
        "visual" => Some(("visualMaker", "vision")),
        "pdf" => Some(("pdfReader", "vision")),
        _ => None,
    }
}

enum JobRefusal {
    ModelsNotConfigured(&'static str),
    KeyMissing(String),
}

fn role_override(
    settings: &Settings,
    role: &str,
) -> Option<(Option<(String, String)>, Option<String>)> {
    // TS `resolveRoleSpec` (settings-resolution.ts:150-154): overrides
    // exist only for BACKGROUND_MODEL_ROLES; pdfReader has none.
    if !matches!(role, "researcher" | "demoBuilder" | "visualMaker") {
        return None;
    }
    let entry = settings
        .0
        .get("agent")
        .and_then(|a| a.get("models"))
        .and_then(|m| m.get(role))?;
    let model = entry.get("model").and_then(|m| {
        Some((
            m.get("provider")?.as_str()?.to_string(),
            m.get("id")?.as_str()?.to_string(),
        ))
    });
    let thinking = entry
        .get("thinkingLevel")
        .and_then(Value::as_str)
        .filter(|l| lh_core::settings::THINKING_LEVELS.contains(l))
        .map(str::to_string);
    Some((model, thinking))
}

/// Engine resolution for one job run. TS: `pickEngine` (runner.ts:175-183)
/// + `resolveRoleSpec` (settings-resolution.ts:150-187) + the key gate
/// (chat-handler.ts:124-125). Per-kind faux queues (test seam) win
/// first, mirroring TS's per-kind model overrides.
fn resolve_job_model(app: &App, kind: &str) -> Result<ModelSpec, JobRefusal> {
    let Some((role, slot_name)) = kind_slot(kind) else {
        return Err(JobRefusal::ModelsNotConfigured("cheap"));
    };
    if let Some(queues) = &app.inner.config.job_faux_scripts {
        let mut queues = queues.lock().unwrap();
        if let Some(queue) = queues.get_mut(kind) {
            if let Some(script) = queue.pop_front() {
                let script: FauxScript = script;
                return Ok(ModelSpec {
                    provider: "faux".to_string(),
                    id: "faux".to_string(),
                    thinking_level: None,
                    faux: Some(script),
                    custom_provider: None,
                });
            }
        }
    }
    let settings = app.inner.settings.load().unwrap_or_default();
    let slot = settings.model_slot(slot_name);
    let (override_model, override_thinking) =
        role_override(&settings, role).unwrap_or((None, None));
    let model =
        override_model.or_else(|| slot.as_ref().map(|s| (s.provider.clone(), s.id.clone())));
    let Some((provider, id)) = model else {
        return Err(JobRefusal::ModelsNotConfigured(slot_name));
    };
    let thinking = override_thinking.or_else(|| slot.and_then(|s| s.thinking_level));
    if !provider_key_present(app, &provider) {
        return Err(JobRefusal::KeyMissing(provider_key_missing_error(
            &provider,
        )));
    }
    let mut spec = ModelSpec {
        provider,
        id,
        thinking_level: thinking,
        faux: None,
        custom_provider: None,
    };
    // Custom slot: attach the ready spec (shared turn helper) so the
    // sidecar syncs the provider before resolving this run's engine.
    crate::turn::attach_custom(app, &mut spec);
    Ok(spec)
}

// ─── input resolution / failure shapes / finish ─────────────────────────────

/// Dispatch input wins, then the job's saved input, then the
/// transcript's toolCall arguments. TS `resolveInput`
/// (runner.ts:281-301).
fn resolve_input(app: &App, job: &JobRecord, input: Option<Value>) -> Option<Value> {
    if let Some(input) = input {
        return Some(input);
    }
    if let Some(saved) = job.input() {
        return Some(saved.clone());
    }
    let chat = app.load_chat(job.chat_id()).ok()?;
    for m in chat.messages() {
        if messages::role(m) != "assistant" {
            continue;
        }
        for call in messages::tool_calls(m) {
            if call.get("id").and_then(Value::as_str) == Some(job.tool_call_id()) {
                return call.get("arguments").cloned();
            }
        }
    }
    None
}

fn failure_result(kind: &str, input: Option<&Value>, reason: &str) -> Value {
    let str_field = |key: &str| {
        input
            .and_then(|i| i.get(key))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    match kind {
        "research" => json!({"brief": format!("Research failed: {reason}"), "sources": []}),
        "demo" => {
            let title = str_field("title");
            json!({
                "title": if title.trim().is_empty() { "Interactive demo".to_string() } else { title },
                "html": "",
                "tested": true,
                "notes": format!("FAILED: {reason}"),
            })
        }
        "visual" => json!({"svg": "", "notes": format!("FAILED: {reason}")}),
        _ => json!({
            "path": str_field("path"),
            "question": str_field("question"),
            "brief": format!("PDF failed: {reason}"),
            "pagesRead": [],
            "pagesConsulted": [],
        }),
    }
}

/// TS `finishJob` (runner.ts:307-326): atomic terminal write +
/// pending delivery, then hand the steer to the wake pipeline without
/// waiting. An aborted (non-running) job writes nothing.
fn finish_job(app: &App, job_id: &str, result: Value) {
    let Some(job) = app.inner.jobs.get_job(job_id) else {
        return;
    };
    if job.status() != "running" {
        return;
    }
    let failed = is_subagent_failure(job.kind(), &result);
    app.job_update(
        job_id,
        &patch(vec![
            ("result", result.clone()),
            ("status", json!(if failed { "error" } else { "done" })),
            (
                "activity",
                json!(if failed { "failed" } else { "finished" }),
            ),
            ("delivery", json!({"kind": "result", "status": "pending"})),
        ]),
    );
    deliver(app, build_subagent_steer(&job, &result));
}

/// TS `refuse` (runner.ts:217-246): record the honest error (no status
/// flip — `finishJob` owns it), then finish with the failure shape.
fn refuse(app: &App, job_id: &str, reason: &str, input: Option<Value>) {
    let Some(job) = app.inner.jobs.get_job(job_id) else {
        return;
    };
    if still_running(app, job_id) {
        app.job_update(job_id, &patch(vec![("error", json!(reason))]));
    }
    let resolved = resolve_input(app, &job, input);
    let failure = failure_result(job.kind(), resolved.as_ref(), reason);
    finish_job(app, job_id, failure);
}

// ─── the sub-agent loop (kind runners) ──────────────────────────────────────

/// TS `BuilderState` (demo-builder.ts:78-83): the document the
/// builder wrote, the html its last `run_demo` actually tested, and
/// that run's result — the verify gate compares all three.
#[derive(Default)]
struct DemoBuilderState {
    html: Option<String>,
    tested_html: Option<String>,
    last_result: Option<lh_browser::DemoRunResult>,
}

/// The handler seam every kind runner drives. Research routes its web
/// tools here (D3); demo routes `write_demo`/`run_demo` here (V3);
/// the other kinds still delegate to `lh_agent`.
struct JobHandler {
    app: App,
    job_id: String,
    kind: String,
    model_stamp: String,
    cancel: CancellationToken,
    usage: Arc<Mutex<Option<JobUsage>>>,
    ctx: Mutex<lh_agent::ToolContext>,
    /// Fetched-URL tracking for the research fallback sources
    /// (runner.ts:386-392); `None` for the other kinds.
    fetched_urls: Option<Arc<Mutex<Vec<String>>>>,
    /// The researcher's per-job PDF temp dir (runner.ts:373): scopes
    /// `web_fetch_pdf` downloads and every `pdf_*` path (pdf-read.ts).
    /// `None` unless this is a research run.
    pdf_dir: Option<PathBuf>,
    /// Driver mode (D4 pdf reader, V4 visual maker): `execute_tool`
    /// returns stubs for the driver's own tools and `finish_turn` ends
    /// each Pi turn, so the driver loop regains control between calls
    /// and executes the real tools itself (the TS hand loops).
    driver_stub: bool,
    /// Demo-builder state (V3), shared with the kind runner so the
    /// verify gate can read it after the agent loop. `None` unless
    /// this is a demo run.
    demo_state: Option<Arc<Mutex<DemoBuilderState>>>,
}

fn dirs_home() -> PathBuf {
    std::env::var_os("HOME")
        .map(Into::into)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// TS `activityLine`/`hostOf` (runner.ts:570-583).
fn activity_line(tool_name: &str, args: &Value) -> String {
    match tool_name {
        "web_search" => format!(
            "web_search: \"{}\"",
            args.get("query")
                .and_then(Value::as_str)
                .unwrap_or_default()
        ),
        "web_fetch" => format!(
            "web_fetch: {}",
            host_of(args.get("url").and_then(Value::as_str).unwrap_or_default())
        ),
        _ => tool_name.to_string(),
    }
}

/// JS `String(v)` for the scalar shapes a tool argument can carry here
/// (pdf-reader.ts `String(args.pages ?? \"all\")` and friends).
fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Array(items) => items.iter().map(js_string).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// JS `String.prototype.slice(0, n)` (UTF-16 units, never splitting a
/// surrogate pair — a pair that would straddle the cut is dropped,
/// the BMP-visible behaviour of the TS call sites).
fn js_slice_utf16(s: &str, max_units: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for c in s.chars() {
        let w = if (c as u32) > 0xffff { 2 } else { 1 };
        if used + w > max_units {
            break;
        }
        used += w;
        out.push(c);
    }
    out
}

/// TS `numOr` (pdf-reader.ts:407-409): finite numbers pass, else default.
fn num_or(v: Option<&Value>, dflt: f64) -> f64 {
    v.and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .unwrap_or(dflt)
}

/// Lexical absolute normalization (`.`/`..` resolved without touching the
/// filesystem) — the `path.resolve` half of TS `scopedPath`.
fn lexical_abs(p: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::RootDir => out.push("/"),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(s) => out.push(s),
            Component::Prefix(pr) => out.push(pr.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// TS `scopedPath` (pdf-read.ts:49-54): the resolved path must live
/// INSIDE the job's pdf dir (strictly: the dir itself fails the prefix).
fn scoped_pdf_path(dir: &Path, file_path: &str) -> Option<PathBuf> {
    let root = lexical_abs(dir);
    let joined = if Path::new(file_path).is_absolute() {
        PathBuf::from(file_path)
    } else {
        dir.join(file_path)
    };
    let resolved = lexical_abs(&joined);
    let root_prefix = format!("{}/", root.to_string_lossy().trim_end_matches('/'));
    if resolved.to_string_lossy().starts_with(&root_prefix) {
        Some(resolved)
    } else {
        None
    }
}

#[async_trait]
impl RunHandler for JobHandler {
    async fn execute_tool(&self, p: ToolExecuteParams) -> ToolResult {
        if self.cancel.is_cancelled() {
            return ToolResult::error("Operation aborted", json!({}));
        }
        // Driver mode: the driver executes the real tools between Pi
        // turns; Pi gets an instant stub result (replaced by the driver
        // via history truncation — see run_pdf_reader_driver /
        // run_visual_maker_driver).
        if self.driver_stub
            && matches!(
                p.tool_name.as_str(),
                "pdf_info"
                    | "pdf_extract"
                    | "pdf_search"
                    | "pdf_render"
                    | "write_svg"
                    | "edit_svg"
                    | "render_svg"
                    | "crop_page"
            )
        {
            return ToolResult::text("");
        }
        // TS activity law (runner.ts:386-392): research names the tool
        // call; the other kinds' loops emit their own lines in D4/D5 —
        // interim: the tool name (unreachable with `tools: []`).
        let activity = if self.kind == "research" {
            activity_line(&p.tool_name, &p.args)
        } else {
            p.tool_name.clone()
        };
        self.app
            .job_update(&self.job_id, &patch(vec![("activity", json!(activity))]));
        // Fetched tracking (runner.ts:386-392): recorded at tool start,
        // BEFORE the fetch tool validates the scheme; `parse_sources`
        // gates http(s) when it falls back to fetched URLs.
        if matches!(p.tool_name.as_str(), "web_fetch" | "web_fetch_pdf") {
            if let Some(url) = p.args.get("url").and_then(Value::as_str) {
                if let Some(fetched) = &self.fetched_urls {
                    fetched.lock().unwrap().push(url.to_string());
                }
            }
        }
        match p.tool_name.as_str() {
            // The researcher web tools (web.ts): the search seam is
            // resolved fresh per call through the App slot; both tools
            // report failures as result strings, never error results.
            "web_search" => {
                let query = p
                    .args
                    .get("query")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let count = p
                    .args
                    .get("count")
                    .and_then(Value::as_u64)
                    .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
                    .unwrap_or(5);
                let provider = self.app.search_provider_seam();
                crate::search::execute_web_search(provider.as_deref(), &query, count).await
            }
            "web_fetch" => {
                let url = p
                    .args
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let fetcher = self.app.web_fetch_seam();
                crate::search::execute_web_fetch(&*fetcher, &url).await
            }
            // The researcher PDF tools (pdf-read.ts): downloads land in
            // the per-job dir; every path-taking tool is scoped to it.
            // Failures are result strings, never error results.
            "web_fetch_pdf" if self.pdf_dir.is_some() => {
                let url = p
                    .args
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let dir = self.pdf_dir.clone().unwrap();
                let fetcher = self.app.web_fetch_seam();
                crate::search::execute_web_fetch_pdf(&*fetcher, &url, &dir).await
            }
            "pdf_info" | "pdf_extract" | "pdf_search" if self.pdf_dir.is_some() => {
                let dir = self.pdf_dir.clone().unwrap();
                researcher_pdf_tool(&p.tool_name, &p.args, &dir)
            }
            // The demo builder tools (demo-builder.ts:99-147). Their
            // ERROR:/HEADLESS strings are ordinary result text —
            // tool-execute.ts `toToolResult` maps string results
            // verbatim and never sets isError for them.
            "write_demo" if self.demo_state.is_some() => self.execute_write_demo(&p.args),
            "run_demo" if self.demo_state.is_some() => self.execute_run_demo(&p.args).await,
            _ => {
                let mut ctx = self.ctx.lock().unwrap();
                lh_agent::execute_tool(&p.tool_name, &p.tool_call_id, &p.args, &mut ctx)
            }
        }
    }

    async fn finish_turn(&self, _params: FinishTurnParams) -> FinishTurnResult {
        // Driver mode: end EVERY Pi turn so the driver loop regains
        // control between calls (pdf-reader.ts / visual-maker.ts hand
        // loops; TS's streamOnce returns after one assistant message).
        if self.driver_stub {
            FinishTurnResult {
                action: Some("end".to_string()),
            }
        } else {
            FinishTurnResult::default()
        }
    }

    async fn convert_to_llm(&self, messages: Vec<Value>) -> Vec<Value> {
        lh_agent::to_llm_messages(&messages)
    }

    fn on_event(&self, event: Value) {
        // Money channel (pi-run.ts:126-140): fold admitted, non-aborted
        // assistant completions into the job record as they land.
        if event.get("type").and_then(Value::as_str) != Some("message_end") {
            return;
        }
        let Some(message) = event.get("message") else {
            return;
        };
        if messages::role(message) != "assistant" {
            return;
        }
        if message.get("stopReason").and_then(Value::as_str) == Some("aborted") {
            return;
        }
        // DD-2 (S2c): unadmitted subscription usage is not a billed
        // step — TS pi-run breaks without step/onUsage (pi-run.ts:136).
        // parity: learnharness/src/agent/subagents/pi-run.ts:136 —
        // spec/spikes/subscription-cycle.md §1.3
        if !crate::turn::message_usage_admitted(message) {
            return;
        }
        let Some(usage) = message.get("usage") else {
            return;
        };
        let step = pi_usage_to_step(usage);
        let mut slot = self.usage.lock().unwrap();
        let next = accumulate_job_usage(slot.clone(), &self.model_stamp, &step);
        *slot = Some(next.clone());
        drop(slot);
        if let Ok(value) = serde_json::to_value(&next) {
            self.app
                .job_update(&self.job_id, &patch(vec![("usage", value)]));
        }
    }
}

/// TS `toToolResult` for a string result (tool-execute.ts:176-179):
/// the string rides verbatim as content AND as details, never an
/// error result — the demo tools' ERROR: lines included.
fn demo_text_result(text: String) -> ToolResult {
    let mut result = ToolResult::text(text.clone());
    result.details = Value::String(text);
    result
}

impl JobHandler {
    fn demo_activity(&self, line: String) {
        self.app
            .job_update(&self.job_id, &patch(vec![("activity", json!(line))]));
    }

    /// `write_demo` (demo-builder.ts:112-117): an empty/blank document
    /// is an ERROR string and leaves the state untouched; otherwise
    /// the html is saved and the KB activity line recorded.
    fn execute_write_demo(&self, args: &Value) -> ToolResult {
        let html = args.get("html").and_then(Value::as_str).unwrap_or_default();
        if html.trim().is_empty() {
            return demo_text_result("ERROR: empty document — write the full HTML.".to_string());
        }
        let state = self.demo_state.clone().expect("guarded by the caller");
        state.lock().unwrap().html = Some(html.to_string());
        let len = lh_agent::demo::js_len(html);
        self.demo_activity(format!(
            "write_demo: {} KB",
            lh_agent::demo::js_to_fixed_1(len as f64 / 1024.0)
        ));
        demo_text_result(format!(
            "Saved ({len} bytes). Now call run_demo to test it — never deliver untested."
        ))
    }

    /// `run_demo` (demo-builder.ts:126-144): nothing-to-run and
    /// headless-unavailable are result strings; a verifier throw is
    /// the browser-error string + activity line (state untouched);
    /// a completed run stamps tested_html/last_result and reports
    /// the counts/clean activity plus `formatRunResult` text.
    async fn execute_run_demo(&self, args: &Value) -> ToolResult {
        let state = self.demo_state.clone().expect("guarded by the caller");
        let html = {
            let guard = state.lock().unwrap();
            match guard.html.clone() {
                Some(html) => html,
                None => {
                    return demo_text_result(
                        "ERROR: nothing to run — call write_demo first.".to_string(),
                    );
                }
            }
        };
        let verifier = self.app.demo_verifier_seam();
        if let Some(reason) = verifier.unavailable_reason() {
            return demo_text_result(format!("HEADLESS UNAVAILABLE: {reason}"));
        }
        // TS: `probe ? { probe } : undefined` — an empty probe is no probe.
        let probe = args
            .get("probe")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty())
            .map(str::to_string);
        let opts = RunDemoOptions {
            probe,
            ..Default::default()
        };
        match verifier.run_demo(&html, opts).await {
            Err(e) => {
                self.demo_activity("run_demo: browser error".to_string());
                demo_text_result(format!("HEADLESS ERROR (retrying may help): {e}"))
            }
            Ok(result) => {
                self.demo_activity(if result.ok {
                    "run_demo: clean".to_string()
                } else {
                    format!("run_demo: {}", lh_agent::demo::summarize_counts(&result))
                });
                {
                    let mut guard = state.lock().unwrap();
                    guard.tested_html = Some(html);
                    guard.last_result = Some(result.clone());
                }
                demo_text_result(lh_agent::demo::format_run_result(&result))
            }
        }
    }
}

/// The researcher-scoped pdf tools (pdf-read.ts:156-214). Every failure
/// path is a result STRING the researcher can adapt to (never throw):
/// `{tool} failed: path must stay inside this job's download dir` for
/// scope breaks, `{tool} failed: {e}` for engine errors.
fn researcher_pdf_tool(name: &str, args: &Value, dir: &Path) -> ToolResult {
    use crate::search::{pdf_object_result, pdf_size_class, pdf_text_result};
    let file_path = args.get("path").and_then(Value::as_str).unwrap_or_default();
    let Some(scoped) = scoped_pdf_path(dir, file_path) else {
        return pdf_text_result(format!(
            "{name} failed: path must stay inside this job's download dir"
        ));
    };
    match name {
        "pdf_info" => match lh_media::pdf_info(&scoped) {
            Ok(info) => pdf_object_result(json!({
                "page_count": info.page_count,
                "mean_text_length": info.mean_text_length,
                "size_class": pdf_size_class(info.page_count),
                "pages": info.pages.iter().map(|p| json!({
                    "page": p.page,
                    "text_length": p.text_length,
                    "image_count": p.image_count,
                    "math_density": p.math_density,
                })).collect::<Vec<_>>(),
            })),
            Err(e) => pdf_text_result(format!("pdf_info failed: {e}")),
        },
        "pdf_extract" => {
            let pages = args
                .get("pages")
                .and_then(Value::as_str)
                .unwrap_or_default();
            match lh_media::pdf_extract(&scoped, pages) {
                Ok(text) => pdf_text_result(text),
                Err(e) => pdf_text_result(format!("pdf_extract failed: {e}")),
            }
        }
        "pdf_search" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or_default();
            match lh_media::pdf_search(&scoped, query, 3, true) {
                Ok(hits) => pdf_object_result(json!({
                    "hits": hits.iter().map(|h| json!({
                        "page": h.page,
                        "line": h.line,
                        "context": h.context,
                    })).collect::<Vec<_>>(),
                })),
                Err(e) => pdf_text_result(format!("pdf_search failed: {e}")),
            }
        }
        _ => pdf_text_result(format!(
            "{name} failed: path must stay inside this job's download dir"
        )),
    }
}

/// One sub-agent run (tool-less interim for visual; the researcher
/// passes its web+pdf tool set, prompt, pdf dir, and fetched tracker,
/// the demo builder its two tools and shared state);
/// returns the final assistant text (pi-run.ts:179-187 text law), or
/// the thrown-reason string.
#[allow(clippy::too_many_arguments)]
fn make_job_handler(
    app: &App,
    job: &JobRecord,
    engine: &ModelSpec,
    cancel: &CancellationToken,
    usage: Arc<Mutex<Option<JobUsage>>>,
    fetched_urls: Option<Arc<Mutex<Vec<String>>>>,
    pdf_dir: Option<PathBuf>,
    driver_stub: bool,
    demo_state: Option<Arc<Mutex<DemoBuilderState>>>,
) -> Arc<JobHandler> {
    Arc::new(JobHandler {
        app: app.clone(),
        job_id: job.id().to_string(),
        kind: job.kind().to_string(),
        model_stamp: format!("{}:{}", engine.provider, engine.id),
        cancel: cancel.clone(),
        usage,
        ctx: Mutex::new(lh_agent::ToolContext {
            plan: None,
            home: dirs_home(),
            sensitive_extra: vec![app.inner.config.auth_file.clone()],
            question_posed: false,
            probe_done: false,
            plan_changed: false,
            active_problem: false,
        }),
        fetched_urls,
        pdf_dir,
        driver_stub,
        demo_state,
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_subagent_loop(
    app: &App,
    job: &JobRecord,
    engine: &ModelSpec,
    user_prompt: &str,
    cancel: &CancellationToken,
    usage: Arc<Mutex<Option<JobUsage>>>,
    run_id: &str,
    system_prompt: &str,
    tools: Vec<lh_pi_protocol::ToolDecl>,
    fetched_urls: Option<Arc<Mutex<Vec<String>>>>,
    pdf_dir: Option<PathBuf>,
    demo_state: Option<Arc<Mutex<DemoBuilderState>>>,
) -> Result<String, String> {
    let handler = make_job_handler(
        app,
        job,
        engine,
        cancel,
        usage,
        fetched_urls,
        pdf_dir,
        false,
        demo_state,
    );
    let settings = app.inner.settings.load().unwrap_or_default();
    // Job runs carry the fresh-settings worker limit (D2a protocol:
    // `workerConcurrency` present only on worker runs; TS wraps only
    // worker runs, pi-run.ts:85).
    let concurrency = worker_concurrency_of(&settings);
    let params = AgentRunParams {
        run_id: run_id.to_string(),
        model: engine.clone(),
        system_prompt: system_prompt.to_string(),
        tools,
        messages: vec![],
        prompt: Some(vec![messages::user_text(
            new_id("msg"),
            user_prompt,
            now_ms(),
        )]),
        hooks: Hooks {
            finish_turn: false,
            prepare_arguments: true,
            context_updates: false,
            validate_context: false,
        },
        tool_execution: Some("parallel".into()),
        session_id: Some(new_id("run")),
        worker_concurrency: Some(concurrency),
        bypass_worker_admission: false,
        background: false,
    };
    // Keep the sidecar's custom-key env in step (see turn::run_turn).
    app.sync_custom_key_env().await;
    let result = app
        .inner
        .pi
        .run_agent(params, handler)
        .await
        .map_err(|e| e.to_string())?;
    if cancel.is_cancelled() {
        return Err("aborted".to_string());
    }
    let assistants: Vec<&Value> = result
        .messages
        .iter()
        .filter(|m| messages::role(m) == "assistant")
        .collect();
    if let Some(m) = assistants
        .iter()
        .find(|m| m.get("stopReason").and_then(Value::as_str) == Some("error"))
    {
        return Err(m
            .get("errorMessage")
            .and_then(Value::as_str)
            .unwrap_or("Subagent provider error")
            .to_string());
    }
    if assistants
        .iter()
        .any(|m| m.get("stopReason").and_then(Value::as_str) == Some("aborted"))
    {
        return Err("aborted".to_string());
    }
    Ok(assistants
        .last()
        .map(|m| messages::text_of(m))
        .unwrap_or_default())
}

/// The kind-runner seam. TS: `KIND_RUNNERS` (runner.ts:185-193).
/// Research carries the real web tools (D3), demo the real builder
/// loop (V3), pdf the real driver loop (D4), visual the real maker
/// driver loop (V4; see `run_visual_job`).
#[async_trait]
pub(crate) trait KindRunner: Send + Sync {
    async fn run(
        &self,
        app: &App,
        job: &JobRecord,
        engine: &ModelSpec,
        input: Option<Value>,
        cancel: &CancellationToken,
        usage: Arc<Mutex<Option<JobUsage>>>,
        run_id: &str,
    ) -> Result<Value, String>;
}

pub(crate) struct InterimKindRunner;

#[async_trait]
impl KindRunner for InterimKindRunner {
    async fn run(
        &self,
        app: &App,
        job: &JobRecord,
        engine: &ModelSpec,
        input: Option<Value>,
        cancel: &CancellationToken,
        usage: Arc<Mutex<Option<JobUsage>>>,
        run_id: &str,
    ) -> Result<Value, String> {
        let job_id = job.id().to_string();
        match job.kind() {
            "research" => {
                let question = input
                    .as_ref()
                    .and_then(|i| i.get("question"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if question.trim().is_empty() {
                    // parity: runner.ts:353-357
                    app.job_update(
                        &job_id,
                        &patch(vec![("error", json!("research question unavailable"))]),
                    );
                    return Ok(json!({
                        "brief": "Research failed: the research question is unavailable.",
                        "sources": [],
                    }));
                }
                let context = input
                    .as_ref()
                    .and_then(|i| i.get("context"))
                    .and_then(Value::as_str)
                    .filter(|c| !c.trim().is_empty())
                    .map(str::to_string);
                // parity: runner.ts:361-367 prompt assembly
                let mut prompt = format!("Research question: {question}");
                if let Some(context) = context {
                    prompt.push_str(&format!("\n\nContext (what this is needed for): {context}"));
                }
                prompt.push_str("\n\nProduce your final brief in the required format.");
                app.job_update(&job_id, &patch(vec![("activity", json!("researching"))]));
                // D3+D4: the real researcher — verbatim prompt + the web
                // tool set + the pdf-read tools behind the per-job temp
                // dir (runner.ts:373 mkdtemp, :405-407 rm in finally).
                let pdf_dir = make_research_pdf_dir().map_err(|e| e.to_string())?;
                let fetched_urls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
                let mut tools = lh_agent::web_tool_decls();
                tools.extend(lh_agent::researcher_pdf_tool_decls());
                let run_result = run_subagent_loop(
                    app,
                    job,
                    engine,
                    &prompt,
                    cancel,
                    usage,
                    run_id,
                    lh_agent::RESEARCHER_PROMPT,
                    tools,
                    Some(fetched_urls.clone()),
                    Some(pdf_dir.clone()),
                    None,
                )
                .await;
                let _ = std::fs::remove_dir_all(&pdf_dir);
                let text = run_result?;
                // parity: runner.ts:394 — empty text is a thrown failure
                if text.trim().is_empty() {
                    return Err("the researcher produced no text".to_string());
                }
                let brief = text.trim().to_string();
                let fetched = fetched_urls.lock().unwrap().clone();
                Ok(json!({"brief": brief.clone(), "sources": parse_sources(&brief, &fetched)}))
            }
            "demo" => run_demo_job(app, job, engine, input.as_ref(), cancel, usage, run_id).await,
            "visual" => {
                run_visual_job(app, job, engine, input.as_ref(), cancel, usage, run_id).await
            }
            _ => {
                // pdf (D4): the real driver loop (pdf-reader.ts hand
                // loop over one-turn run_agent calls; see
                // run_pdf_reader_driver). TS runner: activity first
                // (runner.ts:528), failure-brief normalization happens
                // in run_job's pre-finish law.
                app.job_update(&job_id, &patch(vec![("activity", json!("reading pdf"))]));
                run_pdf_reader_driver(app, job, engine, input.as_ref(), cancel, usage, run_id).await
            }
        }
    }
}

/// The demo builder kind runner: TS `runDemoJob` (runner.ts:412-447)
/// over `runDemoBuilder` (demo-builder.ts:184-257). Engine resolution
/// — and its refusal precedence — already happened in `run_job`,
/// exactly TS's order (engine pick + refuse, runner.ts:208-264, THEN
/// the builder's unavailable pre-check, demo-builder.ts:190-193); the
/// per-kind faux queue pops its script at that earlier resolve, so an
/// unavailable demo job consumes its script without the builder ever
/// running (TS's pointer override is unconsumed — a test-seam
/// artifact only, pinned in tests/demo.rs). The loop ends when the
/// model stops calling tools: no maxTurns, no shouldStop, no submit
/// tool (demo-builder.ts:205-217; pi-run.ts:105-110). Returns the
/// DemoResult value (builder-crash and gate failures are result
/// shapes, not errors); `Err("aborted")` only when the abort token
/// fired, so `run_job` leaves the record to the abort path.
#[allow(clippy::too_many_arguments)]
async fn run_demo_job(
    app: &App,
    job: &JobRecord,
    engine: &ModelSpec,
    input: Option<&Value>,
    cancel: &CancellationToken,
    usage: Arc<Mutex<Option<JobUsage>>>,
    run_id: &str,
) -> Result<Value, String> {
    let job_id = job.id().to_string();
    // parity: runner.ts:422-424 (title/brief narrowing), then the
    // builder's own trim/fallbacks (demo-builder.ts:186-187).
    let raw_title = input
        .and_then(|i| i.get("title"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let raw_brief = input
        .and_then(|i| i.get("brief"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let (title, prompt) = lh_agent::demo::demo_builder_prompt(raw_title, raw_brief);
    // parity: runner.ts:427 — activity first, before the builder runs.
    app.job_update(&job_id, &patch(vec![("activity", json!("building demo"))]));
    let verifier = app.demo_verifier_seam();
    // parity: demo-builder.ts:190-193 — the unavailable short-circuit
    // (notes are the bare reason; the HEADLESS UNAVAILABLE: prefix
    // belongs only to the run_demo tool result, :129).
    if let Some(reason) = verifier.unavailable_reason() {
        return Ok(json!({
            "title": title,
            "html": "",
            "tested": true,
            "notes": format!("FAILED: {reason}"),
        }));
    }
    let state = Arc::new(Mutex::new(DemoBuilderState::default()));
    let run = run_subagent_loop(
        app,
        job,
        engine,
        &prompt,
        cancel,
        usage,
        run_id,
        lh_agent::DEMO_BUILDER_INSTRUCTIONS,
        lh_agent::demo::demo_tool_decls(),
        None,
        None,
        Some(state.clone()),
    )
    .await;
    let final_text = match run {
        Err(e) if cancel.is_cancelled() => return Err(e),
        // parity: the builder catch (demo-builder.ts:219-222).
        Err(e) => {
            return Ok(json!({
                "title": title,
                "html": "",
                "tested": true,
                "notes": format!("FAILED: the builder crashed — {e}"),
            }));
        }
        Ok(text) => text,
    };
    let (html, tested_html, last_ok) = {
        let guard = state.lock().unwrap();
        (
            guard.html.clone(),
            guard.tested_html.clone(),
            guard.last_result.as_ref().is_some_and(|r| r.ok),
        )
    };
    // parity: demo-builder.ts:225-232 — never wrote; the note carries
    // the raw (untrimmed) final text sliced to 300 UTF-16 units.
    let Some(html) = html else {
        let notes = if final_text.is_empty() {
            "FAILED: the builder never wrote a demo.".to_string()
        } else {
            format!(
                "FAILED: the builder never wrote a demo. ({})",
                js_slice_utf16(&final_text, 300)
            )
        };
        return Ok(json!({"title": title, "html": "", "tested": true, "notes": notes}));
    };
    // parity: the verify gate (demo-builder.ts:234-254) — the delivered
    // html must itself carry a clean headless run. A never-passed demo
    // is NOT delivered: html "" + FAILED notes (the job lands error
    // via finishJob's isSubagentFailure, runner.ts:438-440).
    if tested_html.as_deref() != Some(html.as_str()) || !last_ok {
        app.job_update(
            &job_id,
            &patch(vec![("activity", json!("final verification"))]),
        );
        match verifier.run_demo(&html, RunDemoOptions::default()).await {
            Err(e) => {
                return Ok(json!({
                    "title": title,
                    "html": "",
                    "tested": true,
                    "notes": format!("FAILED: final verification crashed — {e}"),
                }));
            }
            Ok(verify) if !verify.ok => {
                return Ok(json!({
                    "title": title,
                    "html": "",
                    "tested": true,
                    "notes": format!(
                        "FAILED: the demo never passed headless verification ({}).",
                        lh_agent::demo::failure_summary(Some(&verify))
                    ),
                }));
            }
            Ok(_) => {}
        }
    }
    // parity: demo-builder.ts:188,256 — notes are the trimmed final
    // text, omitted from the result when empty.
    let mut result = json!({"title": title, "html": html, "tested": true});
    let notes = final_text.trim();
    if !notes.is_empty() {
        result["notes"] = json!(notes);
    }
    Ok(result)
}

/// TS `fs.mkdtemp(path.join(os.tmpdir(), "lh-research-"))` (runner.ts:373):
/// a fresh per-job dir the pdf tools are scoped to; removed in the
/// runner's finally (runner.ts:405-407) — never enters the record.
fn make_research_pdf_dir() -> std::io::Result<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    for _ in 0..16 {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "lh-research-{}-{}-{}",
            std::process::id(),
            nanos ^ n.wrapping_mul(0x9e37_79b9_7f4a_7c15),
            n
        ));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not create a unique research temp dir",
    ))
}

// ─── the pdf-reader driver loop (D4) ────────────────────────────────────────
// parity: learnharness/src/agent/subagents/pdf-reader.ts (hand loop) +
// runner.ts:511-548 (pdf job). TS drives one raw model call per iteration
// (streamOnce) and executes tools itself between calls; Rust rides
// PiClient::run_agent with `finish_turn` ending every Pi turn ("end"),
// Pi's stub tool results are truncated off the history, and the real
// tools run here between calls — same handlers the researcher uses,
// bound to the job's one PDF path (reader tools take no path argument).

/// TS `RENDER_BATCH_CAP` (pdf-reader.ts:63).
const PDF_RENDER_BATCH_CAP: usize = 6;
/// TS `EXTRACT_CAP` (pdf-reader.ts:65).
const PDF_EXTRACT_CAP: usize = 24_000;
/// TS `UNREAD_FINISH_MESSAGE` (pdf-reader.ts:164-165).
const PDF_UNREAD_FINISH_MESSAGE: &str = "You finished without consulting any page of the PDF — your brief would be invention, not reading. Extract or render the relevant pages first, then write the brief from what you actually saw.";
/// TS fitLongSide without model resize limits (pdf-reader.ts:302-306):
/// max(2000, 2000) clamped to 2048 = 2000. (The Rust protocol carries no
/// model `inputLimits`; both faux and unconfigured models take this path.)
const PDF_RENDER_FIT_LONG_SIDE: f64 = 2000.0;

fn sorted_pages(set: &HashSet<usize>) -> Vec<usize> {
    let mut v: Vec<usize> = set.iter().copied().collect();
    v.sort_unstable();
    v
}

/// TS `PdfResult` (core contracts): {path, question, brief, pagesRead, pagesConsulted}.
fn pdf_result_value(
    path: &str,
    question: &str,
    brief: String,
    read: &HashSet<usize>,
    consulted: &HashSet<usize>,
) -> Value {
    json!({
        "path": path,
        "question": question,
        "brief": brief,
        "pagesRead": sorted_pages(read),
        "pagesConsulted": sorted_pages(consulted),
    })
}

/// TS `probeReadable` (pdf-reader.ts:412-424): regular file, non-empty,
/// parseable — the upfront gate before any model request.
fn probe_readable_pdf(path: &Path) -> Result<(), String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".to_string());
    }
    if meta.len() == 0 {
        return Err("file is empty".to_string());
    }
    lh_media::probe_pdf(path).map(|_| ())
}

/// TS `pdfInfoText` (pdf-reader.ts:128-139).
fn pdf_info_text(info: &lh_media::PdfInfo) -> String {
    let mut lines = vec![
        format!("File: {}", info.path),
        format!(
            "Pages: {} (mean text length/page: {})",
            info.page_count, info.mean_text_length
        ),
    ];
    for p in &info.pages {
        lines.push(format!(
            "p{}: len={} img={} math={:.2}",
            p.page, p.text_length, p.image_count, p.math_density
        ));
    }
    lines.join("\n")
}

/// TS `pdfExtractText` cap (pdf-reader.ts:142-148): slice at EXTRACT_CAP
/// UTF-16 units (chars here; surrogates never split — invisible for BMP).
fn cap_extract_text(text: &str) -> String {
    let total: usize = text.encode_utf16().count();
    if total <= PDF_EXTRACT_CAP {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for c in text.chars() {
        let w = if (c as u32) > 0xffff { 2 } else { 1 };
        if used + w > PDF_EXTRACT_CAP {
            break;
        }
        used += w;
        out.push(c);
    }
    format!(
        "{out}\n\n[Output truncated at {PDF_EXTRACT_CAP} chars — narrow the page spec and extract in smaller batches.]"
    )
}

/// TS `toolText` (pdf-reader.ts:150-159).
fn pdf_tool_text(tool_call_id: &str, tool_name: &str, value: String) -> Value {
    json!({
        "role": "toolResult",
        "toolCallId": tool_call_id,
        "toolName": tool_name,
        "content": [{"type": "text", "text": value}],
        "isError": false,
        "timestamp": now_ms(),
    })
}

fn pdf_tool_text_checked(tool_call_id: &str, tool_name: &str, value: String) -> Value {
    let mut m = pdf_tool_text(tool_call_id, tool_name, value.clone());
    m["isError"] = json!(value.starts_with("ERROR:"));
    m
}

/// JS number formatting for activity lines (`${dpi}`): integers print bare.
fn js_number(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// One between-calls tool execution, mirroring the pdf-reader.ts dispatch
/// (pdf-reader.ts:264-338): activity line first, bookkeeping only on
/// success, errors as `ERROR: {msg}` tool results. Returns the toolResult
/// message plus any rendered pages (delivered as the following user
/// message by the caller, pdf-reader.ts:342-362).
#[allow(clippy::too_many_arguments)]
fn execute_pdf_call(
    app: &App,
    job_id: &str,
    pdf_path: &Path,
    call: &Value,
    consulted: &mut HashSet<usize>,
    read: &mut HashSet<usize>,
) -> (Value, Vec<(usize, Vec<u8>)>) {
    let call_id = call.get("id").and_then(Value::as_str).unwrap_or_default();
    let name = call.get("name").and_then(Value::as_str).unwrap_or_default();
    let args = call.get("arguments").cloned().unwrap_or_else(|| json!({}));
    let activity = |line: String| {
        app.job_update(job_id, &patch(vec![("activity", json!(line))]));
    };
    let mut rendered: Vec<(usize, Vec<u8>)> = Vec::new();
    let value: String = match name {
        "pdf_info" => {
            activity("pdf_info: triaging".to_string());
            match lh_media::pdf_info(pdf_path) {
                Ok(info) => pdf_info_text(&info),
                Err(e) => format!("ERROR: {e}"),
            }
        }
        "pdf_extract" => {
            let spec = args
                .get("pages")
                .filter(|v| !v.is_null())
                .map(js_string)
                .unwrap_or_else(|| "all".to_string());
            activity(format!("pdf_extract: {spec}"));
            match lh_media::pdf_extract(pdf_path, &spec) {
                Ok(text) => {
                    for p in lh_media::spec_numbers(&spec, None) {
                        consulted.insert(p);
                        read.insert(p);
                    }
                    cap_extract_text(&text)
                }
                Err(e) => format!("ERROR: {e}"),
            }
        }
        "pdf_search" => {
            let query = args
                .get("query")
                .filter(|v| !v.is_null())
                .map(js_string)
                .unwrap_or_default();
            let context_lines = num_or(args.get("context_lines"), 3.0);
            let literal = args
                .get("literal")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            activity(format!("pdf_search: \"{query}\""));
            match lh_media::pdf_search(
                pdf_path,
                &query,
                if context_lines > 0.0 {
                    context_lines as usize
                } else {
                    0
                },
                literal,
            ) {
                Ok(hits) => {
                    for h in &hits {
                        consulted.insert(h.page);
                    }
                    if hits.is_empty() {
                        "No hits.".to_string()
                    } else {
                        let cap = hits.len().min(40);
                        let mut body = hits[..cap]
                            .iter()
                            .map(|h| {
                                format!("=== Page {}, line {} ===\n{}", h.page, h.line, h.context)
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        if hits.len() > cap {
                            body.push_str(&format!(
                                "\n\n[{} more hits — narrow the query.]",
                                hits.len() - cap
                            ));
                        }
                        body
                    }
                }
                Err(e) => format!("ERROR: {e}"),
            }
        }
        "pdf_render" => {
            let spec = args
                .get("pages")
                .filter(|v| !v.is_null())
                .map(js_string)
                .unwrap_or_else(|| "1".to_string());
            let dpi = num_or(args.get("dpi"), 150.0);
            let wanted = lh_media::spec_numbers(&spec, Some(PDF_RENDER_BATCH_CAP));
            activity(format!("pdf_render: {spec} @{}dpi", js_number(dpi)));
            match lh_media::render_pdf_pages(pdf_path, &wanted, dpi, Some(PDF_RENDER_FIT_LONG_SIDE))
            {
                Ok(pages) if !pages.is_empty() => {
                    for (page, _) in &pages {
                        consulted.insert(*page);
                        read.insert(*page);
                    }
                    let n = pages.len();
                    rendered = pages;
                    format!(
                        "Rendered {n} page(s) at {} DPI — processed images or explicit omission notes follow below. Read the images carefully (equations, diagrams, layout).",
                        js_number(dpi)
                    )
                }
                Ok(_) => "ERROR: no pages rendered (spec matched nothing?)".to_string(),
                Err(e) => format!("ERROR: {e}"),
            }
        }
        _ => format!("ERROR: unknown tool \"{name}\""),
    };
    (pdf_tool_text_checked(call_id, name, value), rendered)
}

/// The pdf-reader driver (pdf-reader.ts `runPdfReaderAgent`, runner.ts
/// pdf job). Returns the PdfResult value (including the upfront-failure
/// and reader-crashed shapes, which TS returns rather than throws);
/// `Err("aborted")` only when the job abort token fired.
#[allow(clippy::too_many_arguments)]
async fn run_pdf_reader_driver(
    app: &App,
    job: &JobRecord,
    engine: &ModelSpec,
    input: Option<&Value>,
    cancel: &CancellationToken,
    usage: Arc<Mutex<Option<JobUsage>>>,
    run_id: &str,
) -> Result<Value, String> {
    let job_id = job.id().to_string();
    let raw_path = input
        .and_then(|i| i.get("path"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let question = input
        .and_then(|i| i.get("question"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let empty: HashSet<usize> = HashSet::new();
    // Upfront gate (pdf-reader.ts:176-184): source denial / unreadable
    // is an ordinary failure before any model request.
    let resolved = match resolve_source_path(app, &raw_path) {
        Ok(p) => p,
        Err(e) => {
            return Ok(pdf_result_value(
                &raw_path,
                &question,
                format!("PDF failed: {e}"),
                &empty,
                &empty,
            ));
        }
    };
    let path_display = resolved.to_string_lossy().into_owned();
    if let Err(e) = probe_readable_pdf(&resolved) {
        return Ok(pdf_result_value(
            &path_display,
            &question,
            format!("PDF failed: {e}"),
            &empty,
            &empty,
        ));
    }
    let question_text = if question.trim().is_empty() {
        "(no question — give a structural overview)".to_string()
    } else {
        question.clone()
    };
    let prompt = format!(
        "PDF path: {path_display}\nQuestion (what the teacher needs from this document): {question_text}\n\nRead the document per your doctrine, then produce your final brief in the required format."
    );
    let handler = make_job_handler(app, job, engine, cancel, usage, None, None, true, None);
    let settings = app.inner.settings.load().unwrap_or_default();
    let concurrency = worker_concurrency_of(&settings);
    let session_id = new_id("run");
    let tools = lh_agent::pdf_reader_tool_decls();
    let mut history: Vec<Value> = vec![messages::user_text(new_id("msg"), &prompt, now_ms())];
    let mut consulted: HashSet<usize> = HashSet::new();
    let mut read: HashSet<usize> = HashSet::new();
    let mut nudged = false;
    // TS loop bound: maxIterations omitted by the runner = no cap
    // (pdf-reader.ts:219) — none invented here.
    let mut consumed_faux = 0usize;
    loop {
        if cancel.is_cancelled() {
            return Err("aborted".to_string());
        }
        let mut spec_model = engine.clone();
        if let Some(script) = &engine.faux {
            // The sidecar rebuilds the faux core per run_agent call; slice
            // the remaining steps so successive driver turns consume ONE
            // script in order (the TS faux core is one persistent core).
            let steps = if consumed_faux < script.steps.len() {
                script.steps[consumed_faux..].to_vec()
            } else {
                Vec::new()
            };
            spec_model.faux = Some(FauxScript { steps });
        }
        consumed_faux += 1;
        let params = AgentRunParams {
            run_id: run_id.to_string(),
            model: spec_model,
            system_prompt: lh_agent::PDF_READER_PROMPT.to_string(),
            tools: tools.clone(),
            messages: history.clone(),
            prompt: None,
            hooks: Hooks {
                finish_turn: true,
                prepare_arguments: true,
                context_updates: false,
                validate_context: false,
            },
            tool_execution: Some("parallel".into()),
            session_id: Some(session_id.clone()),
            worker_concurrency: Some(concurrency),
            bypass_worker_admission: false,
            background: false,
        };
        app.sync_custom_key_env().await;
        let result = match app.inner.pi.run_agent(params, handler.clone()).await {
            Ok(r) => r,
            Err(e) => {
                if cancel.is_cancelled() {
                    return Err("aborted".to_string());
                }
                return Ok(pdf_result_value(
                    &path_display,
                    &question,
                    format!("PDF failed: the reader crashed — {e}"),
                    &read,
                    &consulted,
                ));
            }
        };
        if cancel.is_cancelled() {
            return Err("aborted".to_string());
        }
        history = result
            .messages
            .into_iter()
            .filter(|m| messages::role(m) != "system")
            .collect();
        let Some(last_idx) = history
            .iter()
            .rposition(|m| messages::role(m) == "assistant")
        else {
            return Ok(pdf_result_value(
                &path_display,
                &question,
                "PDF failed: the reader crashed — the model stream ended without a result"
                    .to_string(),
                &read,
                &consulted,
            ));
        };
        let last = history[last_idx].clone();
        if last.get("stopReason").and_then(Value::as_str) == Some("error") {
            let msg = last
                .get("errorMessage")
                .and_then(Value::as_str)
                .unwrap_or("the model call failed");
            return Ok(pdf_result_value(
                &path_display,
                &question,
                format!("PDF failed: the reader crashed — {msg}"),
                &read,
                &consulted,
            ));
        }
        if last.get("stopReason").and_then(Value::as_str) == Some("aborted") {
            return Err("aborted".to_string());
        }
        let tool_calls: Vec<Value> = last
            .get("content")
            .and_then(Value::as_array)
            .map(|blocks| {
                blocks
                    .iter()
                    .filter(|b| b.get("type").and_then(Value::as_str) == Some("toolCall"))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if tool_calls.is_empty() {
            let final_text = last
                .get("content")
                .and_then(Value::as_array)
                .map(|blocks| {
                    blocks
                        .iter()
                        .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                        .filter_map(|b| b.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("")
                })
                .unwrap_or_default()
                .trim()
                .to_string();
            // The unread-finish gate (pdf-reader.ts:248-256): on
            // CONSULTED (search hits count), once only.
            if consulted.is_empty() && !nudged {
                nudged = true;
                history.push(messages::user_text(
                    new_id("msg"),
                    PDF_UNREAD_FINISH_MESSAGE,
                    now_ms(),
                ));
                continue;
            }
            return Ok(pdf_result_value(
                &path_display,
                &question,
                if final_text.is_empty() {
                    "(no brief text)".to_string()
                } else {
                    final_text
                },
                &read,
                &consulted,
            ));
        }
        // Drop Pi's stub tool results (everything after the assistant);
        // the real results replace them below.
        history.truncate(last_idx + 1);
        let mut rendered_images: Vec<(usize, Vec<u8>)> = Vec::new();
        for call in &tool_calls {
            let (msg, images) =
                execute_pdf_call(app, &job_id, &resolved, call, &mut consulted, &mut read);
            history.push(msg);
            rendered_images.extend(images);
        }
        if !rendered_images.is_empty() {
            // parity: pdf-reader.ts:342-362 — images ride a following
            // user message after the tool results.
            let mut blocks: Vec<Value> = vec![json!({
                "type": "text",
                "text": format!(
                    "The rendered page(s), in order ({}):",
                    rendered_images
                        .iter()
                        .map(|(p, _)| format!("p{p}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            })];
            for (page, png) in &rendered_images {
                blocks.push(json!({"type": "text", "text": format!("Page {page}")}));
                blocks.push(json!({
                    "type": "image",
                    "data": lh_media::b64_encode(png),
                    "mimeType": "image/png",
                }));
            }
            history.push(json!({
                "role": "user",
                "content": blocks,
                "timestamp": now_ms(),
            }));
        }
    }
}

// ─── the visual-maker driver loop (V4) ──────────────────────────────────────
// parity: learnharness/src/agent/subagents/runner.ts:449-509 (`runVisualJob`)
// + visual-maker.ts (`runVisualMaker` hand loop). Rust rides
// PiClient::run_agent with `finish_turn` ending every Pi turn ("end"),
// Pi's stub tool results truncated off the history, and the real
// write/edit/render/crop tools executed here between calls — the same
// driver-stub shape as the pdf reader above.

/// TS `LearnerImage`/`PdfFigureImage` (learner-image.ts:11-14,
/// pdf-figure.ts:17-21): one bounded snapshot plus provenance. `bytes`
/// is the normalized snapshot's raw bytes (the base64 form rides in
/// `data_base64` for embedding/store).
#[derive(Debug, Clone)]
struct VisualLearnerImage {
    path: String,
    snapshot_id: String,
    mime: String,
    data_base64: String,
    bytes: Vec<u8>,
    width: u32,
    height: u32,
    page: Option<usize>,
    crop: Option<lh_media::pdf::PdfCrop>,
}

/// One processed image shown back to the model (TS `ProcessImageResult`
/// ok arm): base64 payload, mime, and the processor hints that ride
/// the inspection message's text.
#[derive(Debug, Clone)]
struct VisualShownImage {
    data_base64: String,
    mime: String,
    hints: Vec<String>,
}

/// A successful crop awaiting its inspection message (visual-maker.ts
/// `cropImage`, :345-351): the shown image, its pixel size, where its
/// tool result sits in this round's results (for the superseded
/// rewrite), and whether it discarded an SVG.
struct VisualCropImage {
    image: VisualShownImage,
    width: u32,
    height: u32,
    result_index: usize,
    discarded_svg: bool,
}

/// The maker's loop state (visual-maker.ts:225-280): the picture being
/// annotated (crop_page replaces it), the original page-image size
/// every crop box is measured against, the current SVG and the one
/// last rendered, plus this round's pending inspection images.
#[derive(Default)]
struct VisualState {
    current_svg: Option<String>,
    rendered_svg: Option<String>,
    learner: Option<VisualLearnerImage>,
    page_dims: Option<(u32, u32)>,
    render_image: Option<VisualShownImage>,
    crop_image: Option<VisualCropImage>,
}

fn visual_activity(app: &App, job_id: &str, line: String) {
    app.job_update(job_id, &patch(vec![("activity", json!(line))]));
}

/// The visual unavailable pre-check quirk, factored over the discovery
/// result for testability: TS `runVisualMaker` refuses when the
/// headless API is unavailable (:211-214) — a browser-availability
/// check even though `renderSvg` itself is native resvg. Rust mirrors
/// it through lh-browser discovery (no Electron helper exists here,
/// so the wording is lh-browser's `UNAVAILABLE_MESSAGE`, the same
/// deviation V2 recorded for demo).
fn visual_unavailable_reason(browser_found: bool) -> Option<String> {
    if browser_found {
        None
    } else {
        Some(lh_browser::UNAVAILABLE_MESSAGE.to_string())
    }
}

/// The model image envelope TS reads from
/// `engine.model.inputLimits.images.resize` (visual-maker.ts:253-255
/// and the render/crop sites): the catalog-retained `ModelInfo` for
/// `provider:id`, effective over the resize-core defaults (mirrors
/// turn.rs `submission_policy_from`); a catalog miss takes the
/// defaults, like the faux/unconfigured Safer default there.
fn visual_resize_envelope(app: &App, engine: &ModelSpec) -> lh_media::ResizeEnvelope {
    let key = format!("{}:{}", engine.provider, engine.id);
    let info = app.price_catalog().model_info(&key).cloned();
    let resize = info
        .as_ref()
        .and_then(|m| m.input_limits.as_ref())
        .and_then(|l| l.images.as_ref())
        .and_then(|i| i.resize.as_ref());
    let policy = lh_core::submission_images::SubmissionImagePolicy {
        provider: engine.provider.clone(),
        id: engine.id.clone(),
        supports_image: true,
        max_width: resize.and_then(|r| r.max_width),
        max_height: resize.and_then(|r| r.max_height),
        max_bytes: resize.and_then(|r| r.max_bytes),
        jpeg_quality: resize.and_then(|r| r.jpeg_quality),
    };
    lh_media::ResizeEnvelope {
        max_width: policy.effective_max_width(),
        max_height: policy.effective_max_height(),
        max_bytes_base64: usize::try_from(policy.effective_max_bytes_base64())
            .unwrap_or(usize::MAX),
        jpeg_quality: policy.effective_jpeg_quality(),
    }
}

/// TS `learnerImageFromBytes` (learner-image.ts:80-89): sniff, header
/// dimension caps, snapshot normalization, sha256 identity over the
/// stored bytes.
fn learner_image_from_bytes(
    bytes: &[u8],
    source_path: String,
    page: Option<usize>,
    crop: Option<lh_media::pdf::PdfCrop>,
) -> Result<VisualLearnerImage, String> {
    let mime = lh_media::sniff_mime(bytes)
        .ok_or_else(|| format!("Not a supported image: {source_path}"))?;
    lh_media::check_image_dimensions(bytes, mime)?;
    let snap = lh_media::normalize_snapshot(bytes, mime)?;
    if snap.mime != "image/png" && snap.mime != "image/jpeg" {
        return Err("Unexpected stored image format".to_string());
    }
    let snapshot_id = lh_media::sha256_hex(&snap.bytes);
    Ok(VisualLearnerImage {
        path: source_path,
        snapshot_id,
        mime: snap.mime,
        data_base64: snap.data_base64,
        bytes: snap.bytes,
        width: snap.width,
        height: snap.height,
        page,
        crop,
    })
}

/// TS `readBounded` (learner-image.ts:31-48): re-stat the opened
/// handle, then read in 64 KiB chunks with a hard 25 MiB stop; errors
/// here are NOT wrapped in the `Cannot open image` envelope. (The
/// turn.rs twin is private to that module; this is the job-side copy.)
fn read_bounded_learner_image(absolute: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(absolute).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("Image is not a regular file".to_string());
    }
    let max = lh_media::MAX_LEARNER_IMAGE_BYTES as usize;
    let mut out: Vec<u8> = Vec::new();
    loop {
        let want = (64 * 1024).min(max + 1 - out.len());
        let mut chunk = vec![0u8; want];
        let n = file.read(&mut chunk).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        out.extend_from_slice(&chunk[..n]);
        if out.len() > max {
            return Err("Image exceeds 25 MiB; provide a smaller image".to_string());
        }
    }
    Ok(out)
}

/// TS `loadLearnerImage` (learner-image.ts:71-76): the admission check
/// (policy resolution + stat + sniff, re-run at job time), the bounded
/// read, then `learnerImageFromBytes` over the resolved path.
fn load_learner_image(app: &App, raw_path: &str) -> Result<VisualLearnerImage, String> {
    let absolute = check_learner_image(app, raw_path)?;
    let bytes = read_bounded_learner_image(&absolute)?;
    learner_image_from_bytes(&bytes, absolute.display().to_string(), None, None)
}

/// TS job-time `loadPdfFigureSource` (pdf-figure.ts:114-143 over
/// `openFigurePdf` :82-102): policy resolution unwrapped, then the
/// bounded snapshot read with open failures wrapped as
/// `Cannot open PDF {path}: {reason}`, then the standalone page-range
/// error. Returns the figure source, the resolved path (provenance
/// for every page/crop image), and the validated 1-based page.
fn load_pdf_figure_source(
    app: &App,
    raw_path: &str,
    page: f64,
) -> Result<(lh_media::pdf::PdfFigureSource, PathBuf, usize), String> {
    let resolved = resolve_source_path(app, raw_path)?;
    let cannot = |reason: &str| cannot_open("PDF", &resolved, reason);
    let meta = match std::fs::metadata(&resolved) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(cannot("no such file"));
        }
        Err(e) => return Err(cannot(&e.to_string())),
    };
    if !meta.is_file() {
        return Err(cannot("it is not a regular file"));
    }
    if meta.len() == 0 {
        return Err(cannot("the file is empty"));
    }
    if meta.len() > lh_media::MAX_PDF_FIGURE_BYTES {
        return Err(cannot(lh_media::PDF_FIGURE_SIZE_ERROR));
    }
    let bytes = match std::fs::read(&resolved) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(cannot("no such file")),
        Err(e) => return Err(cannot(&e.to_string())),
    };
    if bytes.len() as u64 > lh_media::MAX_PDF_FIGURE_BYTES {
        return Err(cannot(lh_media::PDF_FIGURE_SIZE_ERROR));
    }
    let source = lh_media::pdf::PdfFigureSource::open(bytes).map_err(|e| cannot(&e))?;
    let count = source.page_count();
    let page_ok = page.fract() == 0.0 && page >= 1.0 && page <= count as f64;
    if !page_ok {
        return Err(format!(
            "PDF {} has {count} page{}; page {} does not exist",
            resolved.display(),
            if count == 1 { "" } else { "s" },
            js_number(page),
        ));
    }
    Ok((source, resolved, page as usize))
}

/// TS `finish` (visual-maker.ts:591-601): no SVG is the never-wrote
/// FAILED shape (final text sliced to 300 UTF-16 units); otherwise
/// `{svg, notes?}` plus the annotated-image reference
/// `{path, snapshotId, page?, crop?}` when a picture was annotated.
fn visual_finish(
    svg: Option<&str>,
    final_text: &str,
    learner: Option<&VisualLearnerImage>,
) -> Value {
    let Some(svg) = svg.filter(|s| !s.is_empty()) else {
        let notes = if final_text.is_empty() {
            "FAILED: the maker never wrote an SVG.".to_string()
        } else {
            format!(
                "FAILED: the maker never wrote an SVG. ({})",
                js_slice_utf16(final_text, 300)
            )
        };
        return json!({"svg": "", "notes": notes});
    };
    let mut result = json!({"svg": svg});
    if !final_text.is_empty() {
        result["notes"] = json!(final_text);
    }
    if let Some(image) = learner {
        let mut image_obj = Map::new();
        image_obj.insert("path".to_string(), json!(image.path));
        image_obj.insert("snapshotId".to_string(), json!(image.snapshot_id));
        if let Some(page) = image.page {
            image_obj.insert("page".to_string(), json!(page));
            if let Some(crop) = image.crop {
                image_obj.insert(
                    "crop".to_string(),
                    json!({
                        "x": crop.x,
                        "y": crop.y,
                        "width": crop.width,
                        "height": crop.height,
                    }),
                );
            }
        }
        result["image"] = Value::Object(image_obj);
    }
    result
}

/// `processImage` over raw bytes (visual-maker.ts:253-255 and the
/// render/crop sites): the ok arm becomes a shown image; the omitted
/// arm is the caller's failure message.
fn process_visual_image(
    bytes: &[u8],
    mime: &str,
    envelope: &lh_media::ResizeEnvelope,
) -> Result<VisualShownImage, String> {
    match lh_media::process_image(bytes, mime, envelope) {
        lh_media::ProcessedImage::Processed {
            mime, bytes, notes, ..
        } => Ok(VisualShownImage {
            data_base64: lh_media::b64_encode(&bytes),
            mime,
            hints: notes,
        }),
        lh_media::ProcessedImage::Omitted { message } => Err(message),
    }
}

/// The maker's render (visual-maker.ts:269-270): the learner picture
/// is embedded (placeholder only in the persisted SVG) and annotation
/// renders stay strict-native; plain figures take the ordinary
/// display repairs.
fn visual_render_png(state: &VisualState, svg: &str) -> Result<Vec<u8>, String> {
    let embedded = match &state.learner {
        Some(image) => lh_media::embed_learner_image(svg, &image.mime, &image.data_base64),
        None => svg.to_string(),
    };
    let opts = lh_media::RenderSvgOptions {
        native_only: state.learner.is_some(),
        width: None,
        height: None,
    };
    lh_media::render_svg(&embedded, opts)
}

/// Render + process in one step (the `render_svg` tool's try block,
/// visual-maker.ts:408-412: either failure throws into the same catch).
fn visual_render_and_process(
    state: &VisualState,
    svg: &str,
    envelope: &lh_media::ResizeEnvelope,
) -> Result<VisualShownImage, String> {
    let png = visual_render_png(state, svg)?;
    process_visual_image(&png, "image/png", envelope)
}

/// The placement protocol (visual-maker.ts:273-276): always fine
/// without a picture; otherwise the annotation problem for this SVG.
fn visual_placement_problem(state: &VisualState, svg: &str) -> Option<String> {
    let image = state.learner.as_ref()?;
    lh_media::annotation_placement_problem(svg, image.width, image.height)
}

/// One between-calls tool execution, mirroring the visual-maker.ts
/// dispatch (:353-469): exact result strings, activity lines on the
/// same successes, state stamps only on success. `Err("aborted")`
/// only when the cancel token fired mid-render/crop (the pdf-driver
/// precedent; TS rethrows the abort out of the tool catch into the
/// loop catch, which lands in the same place because the abort path
/// owns the record).
#[allow(clippy::too_many_arguments)]
fn execute_visual_call(
    app: &App,
    job_id: &str,
    state: &mut VisualState,
    mode: lh_agent::VisualMode,
    figure: Option<&lh_media::pdf::PdfFigureSource>,
    figure_path: Option<&str>,
    pdf_page: Option<usize>,
    envelope: &lh_media::ResizeEnvelope,
    call: &Value,
    tool_results: &mut Vec<Value>,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let call_id = call.get("id").and_then(Value::as_str).unwrap_or_default();
    let name = call.get("name").and_then(Value::as_str).unwrap_or_default();
    let args = call.get("arguments").cloned().unwrap_or_else(|| json!({}));
    let push = |results: &mut Vec<Value>, value: String| {
        results.push(lh_agent::visual::tool_text(call_id, name, &value));
    };
    match name {
        "write_svg" => {
            let svg = args
                .get("svg")
                .and_then(Value::as_str)
                .filter(|s| s.contains("<svg"));
            let Some(svg) = svg else {
                push(
                    tool_results,
                    "ERROR: expected a complete <svg>…</svg> document in the `svg` field."
                        .to_string(),
                );
                return Ok(());
            };
            if let Some(problem) = visual_placement_problem(state, svg) {
                push(tool_results, format!("ERROR: {problem}."));
                return Ok(());
            }
            let len = lh_agent::demo::js_len(svg);
            state.current_svg = Some(svg.to_string());
            visual_activity(
                app,
                job_id,
                format!(
                    "write_svg: {} KB",
                    lh_agent::demo::js_to_fixed_1(len as f64 / 1024.0)
                ),
            );
            push(
                tool_results,
                format!("Saved ({len} bytes). Call render_svg to look at it."),
            );
        }
        "edit_svg" => {
            let Some(current) = state.current_svg.clone() else {
                push(
                    tool_results,
                    "ERROR: nothing to edit — call write_svg first.".to_string(),
                );
                return Ok(());
            };
            let old_text = args.get("old_text").and_then(Value::as_str);
            let new_text = args.get("new_text").and_then(Value::as_str);
            let (Some(old_text), Some(new_text)) =
                (old_text, new_text.filter(|_| old_text.is_some()))
            else {
                push(
                    tool_results,
                    "ERROR: expected old_text (non-empty) and new_text strings.".to_string(),
                );
                return Ok(());
            };
            if old_text.is_empty() {
                push(
                    tool_results,
                    "ERROR: expected old_text (non-empty) and new_text strings.".to_string(),
                );
                return Ok(());
            }
            let occurrences = current.matches(old_text).count();
            if occurrences == 0 {
                push(
                    tool_results,
                    format!(
                        "ERROR: old_text not found. Closest line for reference:\n{}",
                        lh_agent::visual::snippet_around(&current, old_text)
                    ),
                );
                return Ok(());
            }
            if occurrences > 1 {
                push(
                    tool_results,
                    format!("ERROR: old_text appears {occurrences} times — it must match EXACTLY ONCE. Include more surrounding context to make it unique."),
                );
                return Ok(());
            }
            let edited = current.replacen(old_text, new_text, 1);
            if let Some(problem) = visual_placement_problem(state, &edited) {
                push(
                    tool_results,
                    format!("ERROR: edit not applied — {problem}."),
                );
                return Ok(());
            }
            state.current_svg = Some(edited);
            visual_activity(app, job_id, "edit_svg: applied".to_string());
            push(
                tool_results,
                "OK — replaced 1 occurrence. Call render_svg to look at the edited SVG."
                    .to_string(),
            );
        }
        "render_svg" => {
            let Some(current) = state.current_svg.clone() else {
                push(
                    tool_results,
                    "ERROR: nothing to render — call write_svg first.".to_string(),
                );
                return Ok(());
            };
            match visual_render_and_process(state, &current, envelope) {
                Ok(shown) => {
                    if cancel.is_cancelled() {
                        return Err("aborted".to_string());
                    }
                    state.rendered_svg = Some(current);
                    state.render_image = Some(shown);
                    visual_activity(app, job_id, "render_svg: inspecting render".to_string());
                    push(
                        tool_results,
                        "Rendered — the PNG follows in the next message. Look at it.".to_string(),
                    );
                }
                Err(msg) => {
                    if cancel.is_cancelled() {
                        return Err("aborted".to_string());
                    }
                    visual_activity(app, job_id, "render_svg: render error".to_string());
                    push(
                        tool_results,
                        format!("RENDER ERROR (the SVG may be malformed): {msg}. Fix it with write_svg and render again."),
                    );
                }
            }
        }
        "crop_page" if mode == lh_agent::VisualMode::Pdf => {
            let numbers = (
                args.get("x").and_then(Value::as_f64),
                args.get("y").and_then(Value::as_f64),
                args.get("width").and_then(Value::as_f64),
                args.get("height").and_then(Value::as_f64),
            );
            let (Some(x), Some(y), Some(width), Some(height)) = numbers else {
                push(
                    tool_results,
                    "ERROR: expected numbers x, y, width and height (page-image pixels)."
                        .to_string(),
                );
                return Ok(());
            };
            let page = pdf_page.unwrap_or(1);
            let work = (|| -> Result<(VisualLearnerImage, VisualShownImage), String> {
                let figure = figure.ok_or_else(|| "no PDF figure source".to_string())?;
                let (page_width, page_height) = state
                    .page_dims
                    .ok_or_else(|| "no page image to crop".to_string())?;
                let fraction = lh_media::pdf::crop_fraction(
                    &lh_media::pdf::CropBox {
                        x,
                        y,
                        width,
                        height,
                    },
                    page_width as f64,
                    page_height as f64,
                )?;
                let png = figure.render_crop(page, fraction)?;
                let learner = learner_image_from_bytes(
                    &png,
                    figure_path.unwrap_or_default().to_string(),
                    Some(page),
                    Some(fraction),
                )?;
                let shown = process_visual_image(&learner.bytes, &learner.mime, envelope)?;
                Ok((learner, shown))
            })();
            match work {
                Ok((learner, shown)) => {
                    if cancel.is_cancelled() {
                        return Err("aborted".to_string());
                    }
                    let discarded = state.current_svg.is_some();
                    let (crop_w, crop_h) = (learner.width, learner.height);
                    state.learner = Some(learner);
                    state.current_svg = None;
                    state.rendered_svg = None;
                    state.render_image = None;
                    if let Some(prior) = &state.crop_image {
                        let idx = prior.result_index;
                        let (prior_w, prior_h, prior_discarded) =
                            (prior.width, prior.height, prior.discarded_svg);
                        let prior_id = tool_results
                            .get(idx)
                            .and_then(|m| m.get("toolCallId"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let prior_name = tool_results
                            .get(idx)
                            .and_then(|m| m.get("toolName"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        if idx < tool_results.len() {
                            tool_results[idx] = lh_agent::visual::tool_text(
                                &prior_id,
                                &prior_name,
                                &format!(
                                    "Cropped: {prior_w}×{prior_h} px — superseded by a later successful crop in this reply. This preview is not shown; do not annotate it.{}",
                                    if prior_discarded {
                                        " This crop discarded the SVG that preceded it."
                                    } else {
                                        ""
                                    }
                                ),
                            );
                        }
                    }
                    state.crop_image = Some(VisualCropImage {
                        image: shown,
                        width: crop_w,
                        height: crop_h,
                        result_index: tool_results.len(),
                        discarded_svg: discarded,
                    });
                    visual_activity(app, job_id, format!("crop_page: {crop_w}×{crop_h} px"));
                    push(
                        tool_results,
                        format!(
                            "Cropped: {crop_w}×{crop_h} px — the crop follows in the next message. It is now the picture you annotate: place it with <image href=\"learner-image\" … width=\"{crop_w}\" height=\"{crop_h}\"/>.{}",
                            if discarded {
                                " Your earlier SVG was discarded; write_svg again."
                            } else {
                                ""
                            }
                        ),
                    );
                }
                Err(msg) => {
                    if cancel.is_cancelled() {
                        return Err("aborted".to_string());
                    }
                    push(tool_results, format!("ERROR: crop failed — {msg}."));
                }
            }
        }
        _ => {
            let known = if mode == lh_agent::VisualMode::Pdf {
                "write_svg, edit_svg, render_svg, or crop_page"
            } else {
                "write_svg, edit_svg, or render_svg"
            };
            push(
                tool_results,
                format!("ERROR: unknown tool \"{name}\". Use {known}."),
            );
        }
    }
    Ok(())
}

/// The visual-maker driver (visual-maker.ts `runVisualMaker` hand
/// loop). Returns the VisualResult value plus the final learner
/// picture (for the runner's snapshot save); maker failures are
/// result shapes, `Err("aborted")` only when the cancel token fired.
/// `max_iterations` is the TS test seam (`None` in production — the
/// runner passes no cap, visual-maker.ts:286).
#[allow(clippy::too_many_arguments)]
async fn run_visual_maker_driver(
    app: &App,
    job: &JobRecord,
    engine: &ModelSpec,
    brief: &str,
    mode: lh_agent::VisualMode,
    learner: Option<VisualLearnerImage>,
    pdf_page: Option<usize>,
    figure: Option<&lh_media::pdf::PdfFigureSource>,
    figure_path: Option<&str>,
    cancel: &CancellationToken,
    usage: Arc<Mutex<Option<JobUsage>>>,
    run_id: &str,
    max_iterations: Option<usize>,
) -> Result<(Value, Option<VisualLearnerImage>), String> {
    let job_id = job.id().to_string();
    // parity: visual-maker.ts:211-214 — the unavailable pre-check,
    // before the first model call (the runner's prep has already run).
    if let Some(reason) = visual_unavailable_reason(lh_browser::find_browser_exe().is_some()) {
        return Ok((
            json!({"svg": "", "notes": format!("FAILED: {reason}")}),
            learner,
        ));
    }
    let envelope = visual_resize_envelope(app, engine);
    let prompt = lh_agent::visual_initial_prompt(
        mode,
        brief,
        learner.as_ref().map(|i| (i.width, i.height)),
        pdf_page,
    );
    let mut state = VisualState {
        page_dims: if mode == lh_agent::VisualMode::Pdf {
            learner.as_ref().map(|i| (i.width, i.height))
        } else {
            None
        },
        learner,
        ..Default::default()
    };
    // Initial history (visual-maker.ts:251-267): the prompt rides
    // alone, or with the shown learner picture appended (text first,
    // hints joined, then the image block). An unshowable picture is
    // an immediate FAILED result.
    let mut history: Vec<Value> = Vec::new();
    if let Some(image) = &state.learner {
        let shown = match process_visual_image(&image.bytes, &image.mime, &envelope) {
            Ok(shown) => shown,
            Err(message) => {
                return Ok((
                    json!({
                        "svg": "",
                        "notes": format!("FAILED: showing the learner's image to the maker failed — {message}"),
                    }),
                    state.learner.clone(),
                ));
            }
        };
        let mut text = prompt.clone();
        for hint in &shown.hints {
            text.push('\n');
            text.push_str(hint);
        }
        history.push(json!({
            "role": "user",
            "content": [
                {"type": "text", "text": text},
                {"type": "image", "data": shown.data_base64, "mimeType": shown.mime},
            ],
            "timestamp": now_ms(),
        }));
    } else {
        history.push(messages::user_text(new_id("msg"), &prompt, now_ms()));
    }
    let handler = make_job_handler(app, job, engine, cancel, usage, None, None, true, None);
    let settings = app.inner.settings.load().unwrap_or_default();
    let concurrency = worker_concurrency_of(&settings);
    let session_id = new_id("run");
    let tools = lh_agent::visual_tool_decls(mode == lh_agent::VisualMode::Pdf);
    let system_prompt = lh_agent::compose_visual_instructions(mode);
    let crashed = |state: &VisualState, msg: String| {
        (
            json!({"svg": "", "notes": format!("FAILED: the maker crashed — {msg}")}),
            state.learner.clone(),
        )
    };
    let mut final_text = String::new();
    let mut consumed_faux = 0usize;
    let mut iteration = 0usize;
    loop {
        if let Some(max) = max_iterations {
            if iteration >= max {
                break;
            }
        }
        iteration += 1;
        if cancel.is_cancelled() {
            return Err("aborted".to_string());
        }
        let mut spec_model = engine.clone();
        if let Some(script) = &engine.faux {
            // Per-call slicing, as the pdf driver: the sidecar rebuilds
            // the faux core per run_agent call, so successive rounds
            // consume ONE script in order.
            let steps = if consumed_faux < script.steps.len() {
                script.steps[consumed_faux..].to_vec()
            } else {
                Vec::new()
            };
            spec_model.faux = Some(FauxScript { steps });
        }
        consumed_faux += 1;
        let params = AgentRunParams {
            run_id: run_id.to_string(),
            model: spec_model,
            system_prompt: system_prompt.clone(),
            tools: tools.clone(),
            messages: history.clone(),
            prompt: None,
            hooks: Hooks {
                finish_turn: true,
                prepare_arguments: true,
                context_updates: false,
                validate_context: false,
            },
            tool_execution: Some("parallel".into()),
            session_id: Some(session_id.clone()),
            worker_concurrency: Some(concurrency),
            bypass_worker_admission: false,
            background: false,
        };
        app.sync_custom_key_env().await;
        let result = match app.inner.pi.run_agent(params, handler.clone()).await {
            Ok(r) => r,
            Err(e) => {
                if cancel.is_cancelled() {
                    return Err("aborted".to_string());
                }
                return Ok(crashed(&state, e.to_string()));
            }
        };
        if cancel.is_cancelled() {
            return Err("aborted".to_string());
        }
        history = result
            .messages
            .into_iter()
            .filter(|m| messages::role(m) != "system")
            .collect();
        let Some(last_idx) = history
            .iter()
            .rposition(|m| messages::role(m) == "assistant")
        else {
            return Ok(crashed(
                &state,
                "the model stream ended without a result".to_string(),
            ));
        };
        let last = history[last_idx].clone();
        if last.get("stopReason").and_then(Value::as_str) == Some("error") {
            let msg = last
                .get("errorMessage")
                .and_then(Value::as_str)
                .unwrap_or("the model call failed");
            return Ok(crashed(&state, msg.to_string()));
        }
        if last.get("stopReason").and_then(Value::as_str) == Some("aborted") {
            return Err("aborted".to_string());
        }
        let tool_calls: Vec<Value> = last
            .get("content")
            .and_then(Value::as_array)
            .map(|blocks| {
                blocks
                    .iter()
                    .filter(|b| b.get("type").and_then(Value::as_str) == Some("toolCall"))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if tool_calls.is_empty() {
            final_text = last
                .get("content")
                .and_then(Value::as_array)
                .map(|blocks| {
                    blocks
                        .iter()
                        .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                        .filter_map(|b| b.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("")
                })
                .unwrap_or_default()
                .trim()
                .to_string();
            // The doctrine gate (visual-maker.ts:314-339): never
            // deliver an unlooked SVG — render it now, show it with
            // the UNLOOKED message, and make the model look first.
            if state.current_svg.is_some() && state.rendered_svg != state.current_svg {
                let current = state.current_svg.clone().expect("checked above");
                let png = match visual_render_png(&state, &current) {
                    Ok(png) => png,
                    Err(msg) => {
                        return Ok((
                            json!({
                                "svg": "",
                                "notes": format!("FAILED: rendering the final SVG failed — {msg}"),
                            }),
                            state.learner.clone(),
                        ));
                    }
                };
                let shown = process_visual_image(&png, "image/png", &envelope);
                if cancel.is_cancelled() {
                    return Err("aborted".to_string());
                }
                let shown = match shown {
                    Ok(shown) => shown,
                    Err(message) => {
                        return Ok((
                            json!({
                                "svg": "",
                                "notes": format!("FAILED: inspecting the final SVG failed — {message}"),
                            }),
                            state.learner.clone(),
                        ));
                    }
                };
                visual_activity(
                    app,
                    &job_id,
                    "render_svg: inspecting final render".to_string(),
                );
                state.rendered_svg = Some(current);
                let mut text = lh_agent::UNLOOKED_FINISH_MESSAGE.to_string();
                for hint in &shown.hints {
                    text.push('\n');
                    text.push_str(hint);
                }
                history.push(json!({
                    "role": "user",
                    "content": [
                        {"type": "text", "text": text},
                        {"type": "image", "data": shown.data_base64, "mimeType": shown.mime},
                    ],
                    "timestamp": now_ms(),
                }));
                continue;
            }
            let result = visual_finish(
                state.current_svg.as_deref(),
                &final_text,
                state.learner.as_ref(),
            );
            return Ok((result, state.learner.clone()));
        }
        // Drop Pi's stub tool results; the real ones replace them.
        history.truncate(last_idx + 1);
        state.render_image = None;
        state.crop_image = None;
        let mut tool_results: Vec<Value> = Vec::new();
        for call in &tool_calls {
            if cancel.is_cancelled() {
                return Err("aborted".to_string());
            }
            execute_visual_call(
                app,
                &job_id,
                &mut state,
                mode,
                figure,
                figure_path,
                pdf_page,
                &envelope,
                call,
                &mut tool_results,
                cancel,
            )?;
        }
        history.extend(tool_results);
        // Message order (visual-maker.ts:474-499): tool results, then
        // the crop inspection, then the render inspection.
        if let Some(crop) = state.crop_image.take() {
            let mut text = lh_agent::crop_look_message(crop.width, crop.height);
            for hint in &crop.image.hints {
                text.push('\n');
                text.push_str(hint);
            }
            history.push(json!({
                "role": "user",
                "content": [
                    {"type": "text", "text": text},
                    {"type": "image", "data": crop.image.data_base64, "mimeType": crop.image.mime},
                ],
                "timestamp": now_ms(),
            }));
        }
        if let Some(rendered) = state.render_image.take() {
            let mut text = lh_agent::LOOK_MESSAGE.to_string();
            for hint in &rendered.hints {
                text.push('\n');
                text.push_str(hint);
            }
            history.push(json!({
                "role": "user",
                "content": [
                    {"type": "text", "text": text},
                    {"type": "image", "data": rendered.data_base64, "mimeType": rendered.mime},
                ],
                "timestamp": now_ms(),
            }));
        }
    }
    // Iteration limit (visual-maker.ts:510-514): deliver only a
    // verified (looked-at) SVG.
    if state.current_svg.is_some() && state.rendered_svg == state.current_svg {
        let notes = if final_text.is_empty() {
            "Iteration limit reached — delivering the last verified SVG.".to_string()
        } else {
            final_text.clone()
        };
        let result = visual_finish(state.current_svg.as_deref(), &notes, state.learner.as_ref());
        return Ok((result, state.learner.clone()));
    }
    Ok((
        json!({
            "svg": "",
            "notes": format!(
                "FAILED: iteration limit ({}) reached without a verified SVG.",
                max_iterations.unwrap_or(0)
            ),
        }),
        state.learner.clone(),
    ))
}

/// TS `runVisualJob` (runner.ts:449-509): prep (load the image / open
/// the PDF page), the maker driver, then — source released first —
/// the snapshot save for a delivered annotation, and the result
/// through `run_job`'s finish law (failure steers deliver too).
/// Prep/driver throws ride `Err` to that same law (`FAILED: {reason}`),
/// except the maker's own FAILED result shapes, which return `Ok`.
#[allow(clippy::too_many_arguments)]
async fn run_visual_job(
    app: &App,
    job: &JobRecord,
    engine: &ModelSpec,
    input: Option<&Value>,
    cancel: &CancellationToken,
    usage: Arc<Mutex<Option<JobUsage>>>,
    run_id: &str,
) -> Result<Value, String> {
    let job_id = job.id().to_string();
    let chat_id = job.chat_id().to_string();
    let brief = input
        .and_then(|i| i.get("brief"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let image_raw = input
        .and_then(|i| i.get("image"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let pdf_raw = input.and_then(|i| i.get("pdf")).filter(|p| {
        p.get("path").and_then(Value::as_str).is_some()
            && p.get("page").and_then(Value::as_f64).is_some()
    });
    let mut figure: Option<lh_media::pdf::PdfFigureSource> = None;
    let mut figure_path: Option<String> = None;
    let mut learner: Option<VisualLearnerImage> = None;
    let mut pdf_page: Option<usize> = None;
    let mode = if let Some(pdf) = pdf_raw {
        let raw_path = pdf
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let page = pdf.get("page").and_then(Value::as_f64).unwrap_or(0.0);
        visual_activity(app, &job_id, format!("rendering page {}", js_number(page)));
        let (source, resolved, page) = load_pdf_figure_source(app, &raw_path, page)?;
        let png = source.render_page(page)?;
        learner = Some(learner_image_from_bytes(
            &png,
            resolved.display().to_string(),
            Some(page),
            None,
        )?);
        pdf_page = Some(page);
        figure_path = Some(resolved.display().to_string());
        figure = Some(source);
        lh_agent::VisualMode::Pdf
    } else if let Some(raw) = &image_raw {
        visual_activity(app, &job_id, "loading image".to_string());
        learner = Some(load_learner_image(app, raw)?);
        lh_agent::VisualMode::Image
    } else {
        lh_agent::VisualMode::Draw
    };
    visual_activity(
        app,
        &job_id,
        match mode {
            lh_agent::VisualMode::Pdf => "finding figure",
            lh_agent::VisualMode::Image => "annotating image",
            lh_agent::VisualMode::Draw => "drawing figure",
        }
        .to_string(),
    );
    let outcome = run_visual_maker_driver(
        app,
        job,
        engine,
        &brief,
        mode,
        learner,
        pdf_page,
        figure.as_ref(),
        figure_path.as_deref(),
        cancel,
        usage,
        run_id,
        None,
    )
    .await;
    // Release the source PDF before saving/delivering (runner.ts:494-497).
    drop(figure);
    let (result, final_learner) = outcome?;
    if mode == lh_agent::VisualMode::Pdf && cancel.is_cancelled() {
        return Err("aborted".to_string());
    }
    let svg_nonempty = result
        .get("svg")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    if mode != lh_agent::VisualMode::Draw && svg_nonempty && still_running(app, &job_id) {
        if let Some(image) = &final_learner {
            let snapshot = lh_core::chat::ImageSnapshot {
                mime_type: image.mime.clone(),
                data: image.data_base64.clone(),
                width: image.width,
                height: image.height,
            };
            app.inner
                .chats
                .save_image_snapshot(&chat_id, &image.snapshot_id, &snapshot)
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(result)
}

fn strip_pdf_failed_prefix(brief: &str) -> String {
    // parity: runner.ts:565-567 /^PDF failed:\s*/i
    let lower = brief.to_lowercase();
    if let Some(rest) = lower.strip_prefix("pdf failed:") {
        return brief[brief.len() - rest.len()..].trim_start().to_string();
    }
    brief.to_string()
}

/// Spawn one job run fire-and-forget (the dispatch seam).
pub(crate) fn spawn_run_job(app: App, job_id: String, input: Option<Value>) {
    tokio::spawn(async move {
        run_job(&app, &job_id, input).await;
    });
}

/// TS `runJob` (runner.ts:195-276). Never throws outwardly.
pub(crate) async fn run_job(app: &App, job_id: &str, input: Option<Value>) {
    let Some(job) = app.inner.jobs.get_job(job_id) else {
        tracing::error!(job_id, "job not found — nothing to run");
        return;
    };
    if job.status() != "running" || !is_builtin_job_kind(job.kind()) {
        return;
    }
    if kind_slot(job.kind()).is_none() {
        tracing::error!(job_id, kind = %job.kind(), "unknown kind");
        app.job_update(
            job_id,
            &patch(vec![
                ("status", json!("error")),
                ("error", json!(format!("unknown kind {}", job.kind()))),
                ("activity", json!("failed")),
            ]),
        );
        return;
    }
    // Chat existence (TS `jobContext`, runner.ts:329-338).
    if app.load_chat(job.chat_id()).is_err() {
        app.job_update(
            job_id,
            &patch(vec![
                ("status", json!("error")),
                ("error", json!(format!("Chat not found: {}", job.chat_id()))),
                ("activity", json!("failed")),
            ]),
        );
        return;
    }
    // TS kind runners resolve `passedInput ?? resolveInput(job, …)`
    // (runner.ts:352): recovery passes no input and reads the saved
    // record / transcript fallbacks. Resolved here so the research
    // blank-question refusal (runner.ts:353-357) can fire BEFORE engine
    // resolution pops a scripted faux engine — the refusal makes no
    // model call. (TS resolves the engine first; its faux seam is a
    // pointer, not a consumed queue, so the only observable difference
    // is refusal precedence over models-not-configured.)
    let resolved_input = resolve_input(app, &job, input);
    if job.kind() == "research"
        && resolved_input
            .as_ref()
            .and_then(|i| i.get("question"))
            .and_then(Value::as_str)
            .is_none_or(|q| q.trim().is_empty())
    {
        app.job_update(
            job_id,
            &patch(vec![("error", json!("research question unavailable"))]),
        );
        finish_job(
            app,
            job_id,
            json!({"brief": "Research failed: the research question is unavailable.", "sources": []}),
        );
        return;
    }
    let engine = match resolve_job_model(app, job.kind()) {
        Ok(engine) => engine,
        Err(JobRefusal::ModelsNotConfigured(tier)) => {
            // parity: runner.ts:247-253
            refuse(
                app,
                job_id,
                &format!("{MODELS_NOT_CONFIGURED_ERROR} (missing: {tier})"),
                resolved_input.clone(),
            );
            return;
        }
        Err(JobRefusal::KeyMissing(error)) => {
            // parity: runner.ts:258-264
            refuse(app, job_id, &error, resolved_input.clone());
            return;
        }
    };
    let run_id = new_id("run");
    let cancel = CancellationToken::new();
    {
        let mut runs = app.inner.job_runs.lock().unwrap();
        runs.insert(
            job_id.to_string(),
            JobRunEntry {
                run_id: run_id.clone(),
                cancel: cancel.clone(),
            },
        );
    }
    let usage: Arc<Mutex<Option<JobUsage>>> = Arc::new(Mutex::new(
        app.inner.jobs.get_job(job_id).and_then(|j| j.usage()),
    ));
    let runner = InterimKindRunner;
    let outcome = runner
        .run(
            app,
            &job,
            &engine,
            resolved_input.clone(),
            &cancel,
            usage.clone(),
            &run_id,
        )
        .await;
    let resolved_for_failure = resolved_input;
    // finally (runner.ts:267-275): unregister + flush folded usage.
    {
        let mut runs = app.inner.job_runs.lock().unwrap();
        if runs.get(job_id).is_some_and(|e| e.run_id == run_id) {
            runs.remove(job_id);
        }
    }
    let folded = usage.lock().unwrap().clone();
    if let Some(usage_value) = folded.and_then(|u| serde_json::to_value(&u).ok()) {
        app.job_update(job_id, &patch(vec![("usage", usage_value)]));
    }
    match outcome {
        Ok(result) => {
            if !still_running(app, job_id) {
                return; // aborted mid-run: the abort path owns the steer
            }
            // Per-kind pre-finish error writes (runner.ts:438-440,
            // 500-501, 539-540).
            if is_subagent_failure(job.kind(), &result) {
                let error = match job.kind() {
                    "demo" => result
                        .get("notes")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| "demo build failed".to_string()),
                    "visual" => result
                        .get("notes")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| "visual build failed".to_string()),
                    "pdf" => strip_pdf_failed_prefix(
                        result
                            .get("brief")
                            .and_then(Value::as_str)
                            .unwrap_or_default(),
                    ),
                    _ => String::new(),
                };
                if !error.is_empty() {
                    app.job_update(job_id, &patch(vec![("error", json!(error))]));
                }
            }
            finish_job(app, job_id, result);
        }
        Err(reason) => {
            if cancel.is_cancelled() {
                return; // abort path owns the record + abort steer
            }
            if still_running(app, job_id) {
                app.job_update(job_id, &patch(vec![("error", json!(reason.clone()))]));
            }
            let failure = failure_result(job.kind(), resolved_for_failure.as_ref(), &reason);
            finish_job(app, job_id, failure);
        }
    }
}

// ─── abort ──────────────────────────────────────────────────────────────────

impl App {
    /// TS `abortJob` (jobs.ts:460-478): flip the record BEFORE firing
    /// the kill, fire the registered cancellation + Pi abort, and
    /// queue the abort steer. Completed computation refuses.
    pub fn abort_job(&self, job_id: &str) -> AbortJobOutcome {
        let Some(job) = self.inner.jobs.get_job(job_id) else {
            return AbortJobOutcome::NotFound;
        };
        if job.status() != "running" {
            return AbortJobOutcome::NotRunning;
        }
        if job.result().is_some() {
            normalize_legacy_result(self, &job);
            return AbortJobOutcome::NotRunning;
        }
        self.job_update(
            job_id,
            &patch(vec![
                ("status", json!("error")),
                ("error", json!("Aborted by learner")),
                ("activity", json!("aborted")),
                ("delivery", json!({"kind": "abort", "status": "pending"})),
            ]),
        );
        // Fire (aborts.ts:54-60): unregister first, then cancel + abort.
        let entry = self.inner.job_runs.lock().unwrap().remove(job_id);
        if let Some(entry) = entry {
            entry.cancel.cancel();
            let pi = self.inner.pi.clone();
            let run_id = entry.run_id.clone();
            tokio::spawn(async move {
                let _ = pi.abort(&run_id).await;
            });
        }
        deliver(self, build_abort_steer(&job));
        AbortJobOutcome::Done
    }
}

// ─── wake pipeline ──────────────────────────────────────────────────────────

fn queue_entries(app: &App, chat_id: &str) -> Vec<Arc<QueuedSteer>> {
    app.inner
        .wake
        .lock()
        .unwrap()
        .queues
        .get(chat_id)
        .cloned()
        .unwrap_or_default()
}

fn queue_steer(app: &App, chat_id: &str, steer: Value, first: bool) -> Arc<QueuedSteer> {
    let mut wake = app.inner.wake.lock().unwrap();
    let queue = wake.queues.entry(chat_id.to_string()).or_default();
    let id = steer
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if let Some(existing) = queue.iter().find(|e| e.id() == id) {
        return existing.clone();
    }
    let entry = Arc::new(QueuedSteer::new(steer));
    if first {
        queue.insert(0, entry.clone());
    } else {
        queue.push(entry.clone());
    }
    entry
}

fn remove_entry(app: &App, chat_id: &str, entry: &Arc<QueuedSteer>) {
    let mut wake = app.inner.wake.lock().unwrap();
    if let Some(queue) = wake.queues.get_mut(chat_id) {
        queue.retain(|e| !Arc::ptr_eq(e, entry));
        if queue.is_empty() {
            wake.queues.remove(chat_id);
        }
    }
}

fn finalize_job(app: &App, job_id: &str) {
    // parity: jobs.ts finalizeJob (686-699) — a saved marker wins over
    // bookkeeping failures; delivery ack never changes the outcome.
    let Some(mut job) = app.inner.jobs.get_job(job_id) else {
        return;
    };
    if job.delivery().is_none() {
        job = normalize_legacy_result(app, &job);
    }
    let Some(delivery) = job.delivery() else {
        return;
    };
    if delivery.status != lh_core::jobs::DeliveryStatus::Pending {
        return;
    }
    let kind = match delivery.kind {
        lh_core::jobs::DeliveryKind::Result => "result",
        lh_core::jobs::DeliveryKind::Abort => "abort",
        lh_core::jobs::DeliveryKind::Failure => "failure",
    };
    app.job_update(
        job_id,
        &patch(vec![(
            "delivery",
            json!({"kind": kind, "status": "delivered"}),
        )]),
    );
}

fn finalize_steer(app: &App, steer: &Value) {
    if let Some(job_id) = job_id_of(steer) {
        finalize_job(app, &job_id);
    }
}

fn complete_entry(app: &App, chat_id: &str, entry: &Arc<QueuedSteer>) {
    if entry.custom_type() == "probe-handoff" {
        app.inner
            .wake
            .lock()
            .unwrap()
            .failed_handoffs
            .remove(chat_id);
    }
    finalize_steer(app, &entry.steer);
    remove_entry(app, chat_id, entry);
}

/// Durable acceptance: every persisted custom marker finalizes its
/// job, and queued entries the record now carries complete.
/// TS `noteSteersDurable` (jobs.ts:194-204).
pub(crate) fn note_steers_durable(app: &App, chat_id: &str, persisted: &[Value]) {
    for message in persisted {
        if messages::role(message) == "custom" {
            if message.get("customType").and_then(Value::as_str) == Some("probe-handoff") {
                app.inner
                    .wake
                    .lock()
                    .unwrap()
                    .failed_handoffs
                    .remove(chat_id);
            }
            finalize_steer(app, message);
        }
    }
    let persisted_ids: HashSet<&str> = persisted
        .iter()
        .filter_map(|m| m.get("id").and_then(Value::as_str))
        .collect();
    for entry in queue_entries(app, chat_id) {
        if persisted_ids.contains(entry.id()) {
            complete_entry(app, chat_id, &entry);
        }
    }
}

/// Session deletion discards obligations (jobs.ts:220-227).
pub(crate) fn discard_chat_deliveries(app: &App, chat_id: &str) {
    let mut wake = app.inner.wake.lock().unwrap();
    wake.queues.remove(chat_id);
    wake.user_steers.remove(chat_id);
    wake.failed_handoffs.remove(chat_id);
}

/// Queue one logical delivery per steer id and start the pump.
/// TS `deliverJobResult` (jobs.ts:239-245).
pub(crate) fn deliver(app: &App, steer: Value) {
    let chat_id = chat_id_of(app, &steer);
    if chat_id.is_empty() {
        return;
    }
    if steer.get("customType").and_then(Value::as_str) == Some("probe-handoff") {
        app.inner
            .wake
            .lock()
            .unwrap()
            .failed_handoffs
            .remove(&chat_id);
    }
    let _ = queue_steer(app, &chat_id, steer, false);
    spawn_pump(app, &chat_id);
}

fn spawn_pump(app: &App, chat_id: &str) {
    let app = app.clone();
    let chat_id = chat_id.to_string();
    tokio::spawn(async move {
        pump(&app, &chat_id).await;
    });
}

fn hand_off_eligible(app: &App, chat_id: &str, run_id: &str) {
    // parity: jobs.ts handOffEligible (277-303), run_id identity.
    for entry in queue_entries(app, chat_id) {
        let should = {
            let flags = entry.flags.lock().unwrap();
            !flags.waking
                && !flags.deferred
                && flags.handed_to.as_deref() != Some(run_id)
                && entry.custom_type() != "probe-handoff"
        };
        if should && automatic_follow_up_allowed(app, chat_id, Some(run_id)) {
            entry.flags.lock().unwrap().handed_to = Some(run_id.to_string());
            let pi = app.inner.pi.clone();
            let run_id = run_id.to_string();
            let message = entry.steer.clone();
            tokio::spawn(async move {
                let _ = pi.steer(&run_id, message).await;
            });
        }
    }
    let user = app
        .inner
        .wake
        .lock()
        .unwrap()
        .user_steers
        .get(chat_id)
        .cloned()
        .unwrap_or_default();
    for message in user {
        let pi = app.inner.pi.clone();
        let run_id = run_id.to_string();
        tokio::spawn(async move {
            let _ = pi.steer(&run_id, message).await;
        });
    }
}

/// Register the live agent before its run starts (jobs.ts:311-320):
/// restore pending deliveries, clear deferral when allowed, mark wake
/// cargo, and hand eligible markers to the run's steering queue.
pub(crate) fn register_live_agent(
    app: &App,
    chat_id: &str,
    run_id: &str,
    allow_deferred: bool,
    wake_steer_ids: Option<&HashSet<String>>,
) {
    app.inner
        .wake
        .lock()
        .unwrap()
        .live_agents
        .insert(chat_id.to_string(), run_id.to_string());
    restore_pending_deliveries(app, chat_id);
    if allow_deferred {
        let mut wake = app.inner.wake.lock().unwrap();
        wake.failed_handoffs.remove(chat_id);
        drop(wake);
        for entry in queue_entries(app, chat_id) {
            entry.flags.lock().unwrap().deferred = false;
        }
    }
    if let Some(ids) = wake_steer_ids {
        for entry in queue_entries(app, chat_id) {
            let mut flags = entry.flags.lock().unwrap();
            if flags.waking && ids.contains(entry.id()) {
                flags.wake_run_id = Some(run_id.to_string());
            }
        }
    }
    hand_off_eligible(app, chat_id, run_id);
}

pub(crate) fn unregister_live_agent(app: &App, chat_id: &str, run_id: &str) {
    let mut wake = app.inner.wake.lock().unwrap();
    if wake.live_agents.get(chat_id).map(String::as_str) == Some(run_id) {
        wake.live_agents.remove(chat_id);
    }
    wake.automatic_deferred.remove(run_id);
}

/// TS `restoreUncommittedAutomatic` (jobs.ts:389-399), driven by the
/// sidecar cycle's `restoreAutomatic` callback (chat-handler.ts:689):
/// the run is marked automatic-deferred and handed automatic entries
/// return to pending (`handed_to` cleared) so the pump can re-deliver
/// them once consent allows; then the live run's Pi steering queue is
/// cleared (S3a `agent.clearSteeringQueue` wire) and only unconsumed
/// learner input is re-steered — messages whose ids are not in
/// `retained_ids` (already retained in the agent's messages) are never
/// duplicated. The clear is awaited so its wire write precedes every
/// re-steer. (TS also flips each re-steered entry's `handedTo`; Rust
/// user steers carry no handed flag — the S2c shape, noted there.)
/// parity: learnharness/src/server/jobs.ts:389-399 —
/// spec/spikes/subscription-cycle.md §1.2 step 7, §3.1
pub(crate) async fn restore_uncommitted_automatic(
    app: &App,
    chat_id: &str,
    run_id: &str,
    automatic_ids: &[String],
    retained_ids: &[String],
) {
    {
        let mut wake = app.inner.wake.lock().unwrap();
        wake.automatic_deferred.insert(run_id.to_string());
    }
    let automatic: HashSet<&str> = automatic_ids.iter().map(String::as_str).collect();
    for entry in queue_entries(app, chat_id) {
        let mut flags = entry.flags.lock().unwrap();
        if flags.handed_to.as_deref() == Some(run_id) && automatic.contains(entry.id()) {
            flags.handed_to = None;
        }
    }
    // TS `agent.clearSteeringQueue()` (jobs.ts:395): the run's queued
    // automatic copies die here; the registry entries above are the
    // only surviving record and re-deliver through the pump.
    if let Err(e) = app.inner.pi.clear_steering_queue(run_id).await {
        tracing::warn!(chat_id, run_id, "clearSteeringQueue failed: {e}");
    }
    let retained: HashSet<&str> = retained_ids.iter().map(String::as_str).collect();
    let user_steers = app
        .inner
        .wake
        .lock()
        .unwrap()
        .user_steers
        .get(chat_id)
        .cloned()
        .unwrap_or_default();
    for message in user_steers {
        let id = message
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !retained.contains(id) {
            let pi = app.inner.pi.clone();
            let run_id = run_id.to_string();
            tokio::spawn(async move {
                let _ = pi.steer(&run_id, message).await;
            });
        }
    }
}

/// Consent-change re-pump/un-hand: TS `onSubscriptionChange` listener
/// (jobs.ts:656-671), invoked by the sidecar `subscription.change`
/// notification wire (S3a; lh-pi-client listener registered in
/// `App::start`). For each live subscription agent whose automatic
/// follow-ups are no longer allowed, the run's Pi steering queue is
/// cleared, unconsumed handed automatic entries pull back to pending,
/// and unconsumed learner steers are re-handed; then every queued chat
/// re-pumps if allowed. The clear is awaited so its wire write
/// precedes every re-steer. Consent reads today's registry law (still
/// the disabled registry until the S3 flip — see the flip audit), so
/// pre-flip this fires exactly for the chats whose automatic work is
/// already refused. Consumed ids come from the persisted record (the
/// S2c shape; TS reads `agent.state.messages` in-process).
/// parity: learnharness/src/server/jobs.ts:656-671 —
/// spec/spikes/subscription-cycle.md §3.3
pub(crate) async fn on_subscription_change(app: &App) {
    let live: Vec<(String, String)> = app
        .inner
        .wake
        .lock()
        .unwrap()
        .live_agents
        .iter()
        .map(|(chat_id, run_id)| (chat_id.clone(), run_id.clone()))
        .collect();
    for (chat_id, run_id) in &live {
        let Ok(record) = app.load_chat(chat_id) else {
            continue;
        };
        let Some(provider) = conversation_provider(app, &record) else {
            continue;
        };
        if !is_subscription_provider(&provider)
            || automatic_follow_up_allowed(app, chat_id, Some(run_id))
        {
            continue;
        }
        let consumed: HashSet<String> = record
            .messages()
            .iter()
            .filter_map(|m| m.get("id").and_then(Value::as_str).map(str::to_string))
            .collect();
        let pending: Vec<Arc<QueuedSteer>> = queue_entries(app, chat_id)
            .into_iter()
            .filter(|entry| {
                let flags = entry.flags.lock().unwrap();
                flags.handed_to.as_deref() == Some(run_id.as_str())
                    && !consumed.contains(entry.id())
            })
            .collect();
        if pending.is_empty() {
            continue;
        }
        for entry in &pending {
            entry.flags.lock().unwrap().handed_to = None;
        }
        // TS `agent.clearSteeringQueue()` (jobs.ts:663): drop the run's
        // queued copies before any re-steer, so unconsumed automatic
        // work exists only as registry entries again. Awaited for wire
        // order. (Rust user steers carry no handed flag to clear.)
        if let Err(e) = app.inner.pi.clear_steering_queue(run_id).await {
            tracing::warn!(chat_id, run_id, "clearSteeringQueue failed: {e}");
        }
        // Learner leg (TS `handOffEligible` after the un-hand): re-steer
        // only unconsumed user input; automatic entries stay parked
        // because this branch runs only when they are disallowed.
        let user = app
            .inner
            .wake
            .lock()
            .unwrap()
            .user_steers
            .get(chat_id)
            .cloned()
            .unwrap_or_default();
        for message in user {
            let id = message.get("id").and_then(Value::as_str).unwrap_or_default();
            if !consumed.contains(id) {
                let pi = app.inner.pi.clone();
                let run_id = run_id.clone();
                tokio::spawn(async move {
                    let _ = pi.steer(&run_id, message).await;
                });
            }
        }
    }
    let chat_ids: Vec<String> = app
        .inner
        .wake
        .lock()
        .unwrap()
        .queues
        .keys()
        .cloned()
        .collect();
    for chat_id in chat_ids {
        let live_run = app
            .inner
            .wake
            .lock()
            .unwrap()
            .live_agents
            .get(&chat_id)
            .cloned();
        if automatic_follow_up_allowed(app, &chat_id, live_run.as_deref()) {
            spawn_pump(app, &chat_id);
        }
    }
}

/// Settlement reconciliation (jobs.ts:414-438): delivered markers
/// resolve; markers handed to THIS run but never injected return to
/// pending; a failed settlement defers its handed/woken job markers.
pub(crate) fn settle_steers(
    app: &App,
    chat_id: &str,
    persisted: &[Value],
    failed: bool,
    settled_run_id: Option<&str>,
) {
    let delivered_ids: HashSet<&str> = persisted
        .iter()
        .filter_map(|m| m.get("id").and_then(Value::as_str))
        .collect();
    let queue = queue_entries(app, chat_id);
    if queue.is_empty() {
        return;
    }
    let mut remaining = false;
    for entry in &queue {
        if delivered_ids.contains(entry.id()) {
            if entry.custom_type() == "probe-handoff" {
                app.inner
                    .wake
                    .lock()
                    .unwrap()
                    .failed_handoffs
                    .remove(chat_id);
            }
            finalize_steer(app, &entry.steer);
            remove_entry(app, chat_id, entry);
        } else {
            remaining = true;
            let mut flags = entry.flags.lock().unwrap();
            let handed_here = flags.handed_to.is_some()
                && settled_run_id.is_none_or(|r| flags.handed_to.as_deref() == Some(r));
            let wake_here =
                settled_run_id.is_some() && flags.wake_run_id.as_deref() == settled_run_id;
            if handed_here {
                flags.handed_to = None;
            }
            if wake_here {
                flags.waking = false;
                flags.wake_run_id = None;
            }
            if failed && (handed_here || wake_here) && job_id_of(&entry.steer).is_some() {
                flags.deferred = true;
            }
        }
    }
    if remaining {
        spawn_pump(app, chat_id);
    }
}

pub(crate) fn reconcile_user_steers(app: &App, chat_id: &str, persisted: &[Value]) {
    let ids: HashSet<&str> = persisted
        .iter()
        .filter_map(|m| m.get("id").and_then(Value::as_str))
        .collect();
    let mut wake = app.inner.wake.lock().unwrap();
    if let Some(queue) = wake.user_steers.get_mut(chat_id) {
        queue.retain(|m| {
            let id = m.get("id").and_then(Value::as_str).unwrap_or_default();
            !ids.contains(id)
        });
        if queue.is_empty() {
            wake.user_steers.remove(chat_id);
        }
    }
}

fn normalize_legacy_result(app: &App, job: &JobRecord) -> JobRecord {
    // parity: jobs.ts normalizeLegacyResult (701-708)
    if job.delivery().is_some() || job.status() != "running" || job.result().is_none() {
        return job.clone();
    }
    let failed = is_subagent_failure(job.kind(), job.result().unwrap());
    app.job_update(
        job.id(),
        &patch(vec![
            ("status", json!(if failed { "error" } else { "done" })),
            (
                "activity",
                json!(if failed { "failed" } else { "finished" }),
            ),
            ("delivery", json!({"kind": "result", "status": "pending"})),
        ]),
    )
    .unwrap_or_else(|| job.clone())
}

fn restore_pending_deliveries(app: &App, chat_id: &str) {
    // parity: jobs.ts restorePendingDeliveries (711-731)
    let Ok(record) = app.load_chat(chat_id) else {
        return;
    };
    note_steers_durable(app, chat_id, record.messages());
    for stored in app.inner.jobs.list_jobs(chat_id) {
        let live = is_job_live(app, stored.id());
        if stored.kind() == "plugin"
            && live
            && queue_entries(app, chat_id)
                .iter()
                .any(|e| job_id_of(&e.steer).as_deref() == Some(stored.id()))
        {
            continue;
        }
        let job = if live {
            stored.clone()
        } else {
            normalize_legacy_result(app, &stored)
        };
        let Some(delivery) = job.delivery() else {
            continue;
        };
        if delivery.status != lh_core::jobs::DeliveryStatus::Pending {
            continue;
        }
        let steer = match delivery.kind {
            lh_core::jobs::DeliveryKind::Abort => build_abort_steer(&job),
            lh_core::jobs::DeliveryKind::Failure => build_job_failure_steer(
                &job,
                job.error()
                    .unwrap_or("Background job recovery or delivery failed"),
            ),
            lh_core::jobs::DeliveryKind::Result => match job.result() {
                Some(result) => build_subagent_steer(&job, result),
                None => continue,
            },
        };
        if steer_delivered(record.messages(), steer["id"].as_str().unwrap_or_default()) {
            finalize_steer(app, &steer);
        } else {
            let _ = queue_steer(app, chat_id, steer, false);
        }
    }
}

fn restore_probe_handoff(
    app: &App,
    chat_id: &str,
    messages: &[Value],
    ignore_failed: bool,
) -> Option<Arc<QueuedSteer>> {
    // parity: jobs.ts restoreProbeHandoff (821-831)
    if app.is_running(chat_id) {
        return None;
    }
    if !ignore_failed
        && app
            .inner
            .wake
            .lock()
            .unwrap()
            .failed_handoffs
            .contains(chat_id)
    {
        return None;
    }
    if !lh_core::messages::probe_handoff_owed(messages) {
        return None;
    }
    let steer = build_probe_handoff_steer(chat_id);
    let id = steer["id"].as_str().unwrap_or_default().to_string();
    if steer_delivered(messages, &id) {
        return None;
    }
    if queue_entries(app, chat_id).iter().any(|e| e.id() == id) {
        return None;
    }
    Some(queue_steer(app, chat_id, steer, true))
}

fn defer_or_reject(app: &App, chat_id: &str, entry: &Arc<QueuedSteer>, error: &str) {
    // parity: jobs.ts deferOrReject (673-684)
    {
        let mut flags = entry.flags.lock().unwrap();
        flags.waking = false;
        flags.wake_run_id = None;
    }
    if job_id_of(&entry.steer).is_some() {
        entry.flags.lock().unwrap().deferred = true;
        tracing::error!(steer = %entry.id(), "delivery remains pending: {error}");
    } else {
        if entry.custom_type() == "probe-handoff" {
            app.inner
                .wake
                .lock()
                .unwrap()
                .failed_handoffs
                .insert(chat_id.to_string());
        }
        remove_entry(app, chat_id, entry);
        tracing::error!(steer = %entry.id(), "probe handoff wake failed: {error}");
    }
}

async fn wait_for_idle(app: &App, chat_id: &str) {
    // parity: jobs.ts waitForIdle (740-758) — 400ms poll, 750ms grace
    // with a re-fetch after the gates open.
    loop {
        let Ok(record) = app.load_chat(chat_id) else {
            return;
        };
        let eligible = queue_entries(app, chat_id).iter().any(|e| {
            let f = e.flags.lock().unwrap();
            !f.waking && !f.deferred && f.handed_to.is_none()
        });
        if !eligible {
            return;
        }
        let blocked =
            app.is_running(chat_id) || crate::project::has_pending_question(record.messages());
        if !blocked {
            tokio::time::sleep(std::time::Duration::from_millis(GRACE_MS)).await;
            if let Ok(recheck) = app.load_chat(chat_id) {
                if !app.is_running(chat_id)
                    && !crate::project::has_pending_question(recheck.messages())
                {
                    return;
                }
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(POLL_MS)).await;
    }
}

/// The per-chat pump (jobs.ts:503-651). One loop per chat; later
/// arrivals ride the registry.
async fn pump(app: &App, chat_id: &str) {
    {
        let mut wake = app.inner.wake.lock().unwrap();
        if wake.pumping.contains(chat_id) {
            return;
        }
        wake.pumping.insert(chat_id.to_string());
    }
    let mut parked = false;
    let mut attempt: usize = 0;
    'outer: loop {
        let queue = queue_entries(app, chat_id);
        if queue.is_empty() {
            break;
        }
        let Ok(record) = app.load_chat(chat_id) else {
            // Gone chat: discard quietly (TS rejects the entry promises;
            // Rust entries carry no waiter).
            let mut wake = app.inner.wake.lock().unwrap();
            wake.queues.remove(chat_id);
            wake.failed_handoffs.remove(chat_id);
            parked = true;
            break;
        };
        note_steers_durable(app, chat_id, record.messages());
        let still_pending: Vec<Arc<QueuedSteer>> = queue_entries(app, chat_id)
            .into_iter()
            .filter(|e| {
                let f = e.flags.lock().unwrap();
                !f.waking && !f.deferred
            })
            .collect();
        if still_pending.is_empty() {
            parked = true;
            break;
        }
        let live_run = app
            .inner
            .wake
            .lock()
            .unwrap()
            .live_agents
            .get(chat_id)
            .cloned();
        if !automatic_follow_up_allowed(app, chat_id, live_run.as_deref()) {
            parked = true;
            break;
        }
        // VEHICLE 1 — live run steering.
        if let Some(run_id) = &live_run {
            if app.is_running(chat_id) {
                hand_off_eligible(app, chat_id, run_id);
                let handable = still_pending
                    .iter()
                    .any(|e| e.flags.lock().unwrap().handed_to.as_deref() == Some(run_id.as_str()));
                let handoff_waits = still_pending
                    .iter()
                    .any(|e| e.custom_type() == "probe-handoff");
                if handable && !handoff_waits {
                    parked = true; // settlement re-pumps
                    break;
                }
                if handable {
                    tokio::time::sleep(std::time::Duration::from_millis(POLL_MS)).await;
                    wait_for_idle(app, chat_id).await;
                    continue 'outer;
                }
            }
        }
        // VEHICLE 2 — idle wake.
        wait_for_idle(app, chat_id).await;
        let Ok(fresh) = app.load_chat(chat_id) else {
            continue 'outer;
        };
        note_steers_durable(app, chat_id, fresh.messages());
        let mut fire: Vec<Arc<QueuedSteer>> = queue_entries(app, chat_id)
            .into_iter()
            .filter(|e| {
                let f = e.flags.lock().unwrap();
                !f.waking && !f.deferred && f.handed_to.is_none()
            })
            .collect();
        if fire.is_empty() {
            parked = true;
            break;
        }
        // Hold gates: dismissal pause, question-recovery pause, consent.
        if messages::ends_in_dismissal(fresh.messages())
            || messages::ends_in_question_recovery(fresh.messages())
            || !background_allowed(app, chat_id)
        {
            parked = true;
            break;
        }
        if let Some(handoff) = restore_probe_handoff(app, chat_id, fresh.messages(), true) {
            fire.insert(0, handoff);
        }
        for entry in &fire {
            entry.flags.lock().unwrap().waking = true;
        }
        let steers: Vec<Value> = fire.iter().map(|e| e.steer.clone()).collect();
        let runner = app.wake_runner();
        let status = runner.run_wake(app.clone(), chat_id, steers.clone()).await;
        if let Ok(saved) = app.load_chat(chat_id) {
            note_steers_durable(app, chat_id, saved.messages());
        }
        let owned: Vec<Arc<QueuedSteer>> = fire
            .iter()
            .filter(|e| {
                queue_entries(app, chat_id)
                    .iter()
                    .any(|q| Arc::ptr_eq(q, *e))
            })
            .cloned()
            .collect();
        match status {
            WakeStatus::Forbidden => {
                for entry in &owned {
                    let mut f = entry.flags.lock().unwrap();
                    f.waking = false;
                    f.wake_run_id = None;
                }
                parked = true;
                break;
            }
            WakeStatus::Conflict => {
                for entry in &owned {
                    let mut f = entry.flags.lock().unwrap();
                    f.waking = false;
                    f.wake_run_id = None;
                }
                let backoff = RETRY_BACKOFF_MS[attempt.min(RETRY_BACKOFF_MS.len() - 1)];
                attempt += 1;
                tokio::time::sleep(std::time::Duration::from_millis(backoff)).await;
                continue 'outer;
            }
            WakeStatus::Accepted => {
                attempt = 0;
                for entry in &owned {
                    if job_id_of(&entry.steer).is_none() {
                        // Non-job (probe handoff) acceptance semantics.
                        complete_entry(app, chat_id, entry);
                    } else if !app.is_running(chat_id) {
                        defer_or_reject(
                            app,
                            chat_id,
                            entry,
                            "wake turn did not persist steer (accepted but not running)",
                        );
                    }
                    // An accepted live turn owns its cargo until the
                    // canonical save / settlement (noteSteersDurable +
                    // settleSteers clear it).
                }
            }
            WakeStatus::Failed => {
                for entry in &owned {
                    defer_or_reject(app, chat_id, entry, "wake turn failed to start");
                }
                parked = true;
                break;
            }
        }
    }
    {
        let mut wake = app.inner.wake.lock().unwrap();
        wake.pumping.remove(chat_id);
    }
    // A steer may have arrived during the wind-down: restart unless parked.
    if !parked {
        let has_eligible = queue_entries(app, chat_id).iter().any(|e| {
            let f = e.flags.lock().unwrap();
            f.handed_to.is_none() && !f.waking && !f.deferred
        });
        if has_eligible
            && automatic_follow_up_allowed(
                app,
                chat_id,
                app.inner
                    .wake
                    .lock()
                    .unwrap()
                    .live_agents
                    .get(chat_id)
                    .map(String::as_str),
            )
        {
            spawn_pump(app, chat_id);
        }
    }
}

/// Lazy stale-job sweep (jobs.ts:779-815), 30s-throttled and
/// liveness-gated. Plugin orphans recover through the canonical
/// task read (P2a, see the plugin branch below).
pub(crate) fn recover_stale_jobs(app: &App) {
    let now = now_ms();
    {
        let mut wake = app.inner.wake.lock().unwrap();
        if now - wake.last_sweep_ms < SWEEP_THROTTLE_MS {
            return;
        }
        wake.last_sweep_ms = now;
    }
    let chats = match app.inner.chats.list() {
        Ok(chats) => chats,
        Err(_) => return,
    };
    for chat in &chats {
        let chat_id = chat.id().to_string();
        for job in app.inner.jobs.list_jobs(&chat_id) {
            if is_job_live(app, job.id()) {
                continue;
            }
            if app.load_chat(job.chat_id()).is_err() {
                continue;
            }
            if app.is_running(job.chat_id()) {
                continue;
            }
            let recovered = normalize_legacy_result(app, &job);
            if recovered
                .delivery()
                .is_some_and(|d| d.status == lh_core::jobs::DeliveryStatus::Pending)
            {
                restore_pending_deliveries(app, job.chat_id());
                spawn_pump(app, job.chat_id());
            } else if job.status() == "running" && job.result().is_none() {
                if job.kind() == "plugin" {
                    // Plugin recovery (P2a): read the canonical task,
                    // restore or failure-notice — never respawn, prepare
                    // or format. TS: recoverPluginBackgroundJob
                    // (plugin-background-tools.ts:196-228), wired via
                    // setPluginJobRecovery (plugins.ts:91-95).
                    crate::plugin_host::recover_plugin_background_job(app, &job);
                    continue;
                }
                app.job_update(
                    job.id(),
                    &patch(vec![("activity", json!("recovering: re-running"))]),
                );
                spawn_run_job(app.clone(), job.id().to_string(), None);
            }
        }
    }
}

impl App {
    /// The `/api/jobs` entry (jobs.ts:834-844): probe-handoff restore
    /// attempt + recovery sweep, then the store list (newest first).
    pub fn list_jobs(&self, chat_id: &str) -> Vec<JobRecord> {
        let failed = self
            .inner
            .wake
            .lock()
            .unwrap()
            .failed_handoffs
            .contains(chat_id);
        if !self.is_running(chat_id) && !failed {
            if let Ok(record) = self.load_chat(chat_id) {
                if restore_probe_handoff(self, chat_id, record.messages(), false).is_some() {
                    restore_pending_deliveries(self, chat_id);
                    spawn_pump(self, chat_id);
                }
            }
        }
        recover_stale_jobs(self);
        self.inner.jobs.list_jobs(chat_id)
    }

    /// The activity dock's job slice (observability.ts:90-111):
    /// running jobs across all chats, oldest activity first, joined
    /// with title, read-time cost and catalog context limit.
    pub fn activity_feed(&self) -> Vec<ActivityJob> {
        recover_stale_jobs(self);
        let catalog = self.price_catalog();
        let mut out: Vec<ActivityJob> = Vec::new();
        if let Ok(chats) = self.inner.chats.list() {
            for chat in &chats {
                for job in self.inner.jobs.list_jobs(chat.id()) {
                    if job.status() != "running" {
                        continue;
                    }
                    let usage = job.usage();
                    let cost_usd = catalog.job_cost(usage.as_ref());
                    let context_limit = usage
                        .as_ref()
                        .and_then(|u| catalog.context_window(&u.model));
                    out.push(ActivityJob {
                        job,
                        cost_usd,
                        title: chat.title().to_string(),
                        context_limit,
                    });
                }
            }
        }
        out.sort_by(|a, b| a.job.updated_at().cmp(b.job.updated_at()));
        out
    }
}

// ─── dispatch (tool layer intercept) ────────────────────────────────────────

fn is_sensitive_path(p: &Path, home: &Path, auth_file: &Path) -> bool {
    // Mirror of lh-agent's `sensitive` (lib.rs): protected home
    // locations, .env files, credential names, and the auth file
    // itself. (No pub reusable guard exists in lh-agent this wave.)
    let low = p.to_string_lossy().to_lowercase();
    let home_low = home.to_string_lossy().to_lowercase();
    let rel = low
        .strip_prefix(&home_low)
        .filter(|tail| tail.is_empty() || tail.starts_with('/'))
        .unwrap_or("")
        .trim_start_matches('/');
    let denied = [
        ".ssh",
        ".gnupg",
        ".aws",
        ".azure",
        ".claude",
        ".codex",
        ".cursor",
        ".gemini",
        ".kube",
        ".docker",
        ".mozilla",
        ".netrc",
        ".npmrc",
        ".pypirc",
        ".git-credentials",
        ".config/gcloud",
        ".config/google-chrome",
        ".config/chromium",
        ".config/bravesoftware",
        ".config/microsoft-edge",
        "library/keychains",
        "library/cookies",
        "library/safari",
        "library/application support/google/chrome",
        "library/application support/bravesoftware",
        "library/application support/microsoft edge",
        "library/application support/firefox",
        "appdata/local/google/chrome",
        "appdata/local/bravesoftware",
        "appdata/local/microsoft/edge",
        "appdata/roaming/mozilla",
    ];
    let basename = Path::new(&low)
        .file_name()
        .and_then(|x| x.to_str())
        .unwrap_or("");
    basename == ".env"
        || basename.starts_with(".env.")
        || rel.split('/').any(|x| {
            matches!(
                x,
                ".netrc"
                    | ".npmrc"
                    | ".pypirc"
                    | ".git-credentials"
                    | "chatgpt-credentials.json"
                    | "github-copilot-credentials.json"
                    | "xai-credentials.json"
                    | "auth.json"
            )
        })
        || denied
            .iter()
            .any(|x| rel == *x || rel.starts_with(&format!("{x}/")))
        || p.starts_with(auth_file)
}

fn canonical_or_parent(p: &Path) -> PathBuf {
    if let Ok(c) = std::fs::canonicalize(p) {
        return c;
    }
    if let (Some(parent), Some(name)) = (p.parent(), p.file_name()) {
        if let Ok(c) = std::fs::canonicalize(parent) {
            return c.join(name);
        }
    }
    p.to_path_buf()
}

/// TS `resolveSourcePath` (fs-shared.ts:182-188) narrowed to D2:
/// home-relative expansion, sensitive guard, and the settings
/// file-access policy (`agent.fileAccess`, read fresh) containment.
/// Shared with the `show_image` intercept in `turn.rs` (same policy
/// law as the job admission checks above).
pub(crate) fn resolve_source_path(app: &App, raw: &str) -> Result<PathBuf, String> {
    let home = dirs_home();
    let lexical = if raw.is_empty() || raw == "~" {
        home.clone()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home.join(rest)
    } else {
        let p = PathBuf::from(raw);
        if p.is_absolute() {
            p
        } else {
            home.join(p)
        }
    };
    let canonical = canonical_or_parent(&lexical);
    let denied =
        |candidate: &Path| is_sensitive_path(candidate, &home, &app.inner.config.auth_file);
    if denied(&lexical) || denied(&canonical) {
        return Err(format!(
            "Access denied: {} is a protected location. Learner file tools cannot open it. Do not paste credentials or private transcripts into chat. Use another source or a manually reviewed, non-sensitive excerpt.",
            canonical.display()
        ));
    }
    let settings = app.inner.settings.load().unwrap_or_default();
    let policy = settings.0.get("agent").and_then(|a| a.get("fileAccess"));
    let restricted = policy
        .and_then(|p| p.get("restricted"))
        .and_then(Value::as_bool)
        == Some(true);
    if restricted {
        let folders: Vec<PathBuf> = policy
            .and_then(|p| p.get("folders"))
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .map(|f| {
                        let p = if f == "~" {
                            home.clone()
                        } else if let Some(rest) = f.strip_prefix("~/") {
                            home.join(rest)
                        } else {
                            PathBuf::from(f)
                        };
                        canonical_or_parent(&p)
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !folders.iter().any(|root| canonical.starts_with(root)) {
            return Err(format!(
                "Access denied: {} is outside the allowed folders, or no allowed folders are available. Use ls without a path to list allowed folders, or ask the learner to adjust File access in Settings → Agent → Tools.",
                canonical.display()
            ));
        }
    }
    Ok(canonical)
}

fn cannot_open(kind_word: &str, absolute: &Path, reason: &str) -> String {
    format!("Cannot open {kind_word} {}: {reason}", absolute.display())
}

/// TS `checkPdfPath` (jobs.ts:152-160).
fn check_pdf_path(app: &App, raw: &str) -> Result<PathBuf, String> {
    let absolute = resolve_source_path(app, raw)?;
    match std::fs::metadata(&absolute) {
        Ok(meta) if meta.is_file() => Ok(absolute),
        Ok(_) => Err(cannot_open("PDF", &absolute, "it is not a regular file")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(cannot_open("PDF", &absolute, "no such file"))
        }
        Err(e) => Err(cannot_open("PDF", &absolute, &e.to_string())),
    }
}

/// TS `checkLearnerImage` (learner-image.ts:16-29): policy resolution,
/// regular file, ≤25 MiB, then magic-byte sniff of the first 4100 bytes
/// (`detectSupportedImageMimeTypeFromFile`) — extension is not consulted.
/// Dimension caps are the load path's job (`learnerImageFromBytes`).
fn check_learner_image(app: &App, raw: &str) -> Result<PathBuf, String> {
    let absolute = resolve_source_path(app, raw)?;
    let meta = match std::fs::metadata(&absolute) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(cannot_open("image", &absolute, "no such file"))
        }
        Err(e) => return Err(cannot_open("image", &absolute, &e.to_string())),
    };
    if !meta.is_file() {
        return Err(cannot_open("image", &absolute, "it is not a regular file"));
    }
    if meta.len() > MAX_LEARNER_IMAGE_BYTES {
        return Err(cannot_open(
            "image",
            &absolute,
            "image exceeds 25 MiB; provide a smaller image",
        ));
    }
    match lh_media::sniff_file_prefix(&absolute) {
        Ok(Some(_)) => Ok(absolute),
        Ok(None) => Err(cannot_open(
            "image",
            &absolute,
            "not a supported image (jpg, png, gif, webp, or bmp)",
        )),
        Err(e) => Err(cannot_open("image", &absolute, &e.to_string())),
    }
}

/// TS `checkPdfPage` (pdf-figure.ts:105-110 via `openFigurePdf` 82-102):
/// policy resolution, bounded read (regular, non-empty, ≤64 MiB), parse,
/// then the 1-based page range check. Open/parse failures wrap as
/// `Cannot open PDF {path}: {reason}`; the range error stands alone.
fn check_pdf_page(
    app: &App,
    raw: &str,
    page: &Value,
    page_display: &str,
) -> Result<PathBuf, String> {
    let absolute = resolve_source_path(app, raw)?;
    let cannot = |reason: &str| cannot_open("PDF", &absolute, reason);
    let meta = match std::fs::metadata(&absolute) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(cannot("no such file"));
        }
        Err(e) => return Err(cannot(&e.to_string())),
    };
    if !meta.is_file() {
        return Err(cannot("it is not a regular file"));
    }
    if meta.len() == 0 {
        return Err(cannot("the file is empty"));
    }
    if meta.len() > lh_media::MAX_PDF_FIGURE_BYTES {
        return Err(cannot(lh_media::PDF_FIGURE_SIZE_ERROR));
    }
    let bytes = match std::fs::read(&absolute) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(cannot("no such file")),
        Err(e) => return Err(cannot(&e.to_string())),
    };
    if bytes.len() as u64 > lh_media::MAX_PDF_FIGURE_BYTES {
        return Err(cannot(lh_media::PDF_FIGURE_SIZE_ERROR));
    }
    let count = match lh_media::pdf_page_count_bytes(&bytes) {
        Ok(n) => n,
        Err(e) => return Err(cannot(&e)),
    };
    let page_ok = page
        .as_f64()
        .is_some_and(|p| p.fract() == 0.0 && p >= 1.0 && p <= count as f64);
    if !page_ok {
        return Err(format!(
            "PDF {} has {count} page{}; page {page_display} does not exist",
            absolute.display(),
            if count == 1 { "" } else { "s" },
        ));
    }
    Ok(absolute)
}

fn admission_error(message: String) -> ToolResult {
    // TS: a thrown admission error surfaces through Pi as an error
    // tool result carrying the message verbatim (tool-execute.ts
    // serverExecute guard; pi-run error mapping).
    ToolResult::error(message, json!({}))
}

/// The job-tool dispatch intercept. TS `dispatch` (jobs.ts:98-109)
/// plus per-kind admission (jobs.ts:196-222). Dedupes by toolCallId:
/// a replay acknowledges the existing job without spawning again.
pub(crate) fn dispatch_job_tool(
    app: &App,
    chat_id: &str,
    tool_call_id: &str,
    tool_name: &str,
    args: &Value,
) -> ToolResult {
    let kind = tool_name;
    let mut input = args.clone();
    // Visual blank-image normalization BEFORE any save (jobs.ts:196-197).
    if kind == "visual" {
        let blank = input
            .get("image")
            .and_then(Value::as_str)
            .is_some_and(|s| s.trim().is_empty());
        if blank {
            if let Some(obj) = input.as_object_mut() {
                obj.remove("image");
            }
        }
    }
    let existing = app
        .inner
        .jobs
        .find_job_by_tool_call_id(chat_id, tool_call_id);
    if existing.is_none() {
        match kind {
            "pdf" => {
                let raw = input
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                if let Err(e) = check_pdf_path(app, &raw) {
                    return admission_error(e);
                }
            }
            "visual" => {
                let has_image = input.get("image").is_some_and(|v| !v.is_null());
                let has_pdf = input.get("pdf").is_some_and(|v| !v.is_null());
                if has_image && has_pdf {
                    return admission_error("Pass either image or pdf, not both.".to_string());
                }
                if has_image {
                    let raw = input["image"].as_str().unwrap_or_default().to_string();
                    if let Err(e) = check_learner_image(app, &raw) {
                        return admission_error(e);
                    }
                }
                if has_pdf {
                    // TS `checkPdfPage` (pdf-figure.ts:105-110): open
                    // the PDF and validate the page exists (D4).
                    let raw = input["pdf"]
                        .get("path")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let page_value = input["pdf"].get("page").cloned().unwrap_or(Value::Null);
                    let page_display = match &page_value {
                        Value::Number(n) => {
                            if let Some(i) = n.as_i64() {
                                i.to_string()
                            } else if let Some(f) = n.as_f64() {
                                if f.fract() == 0.0 && f.abs() < 1e15 {
                                    format!("{}", f as i64)
                                } else {
                                    f.to_string()
                                }
                            } else {
                                n.to_string()
                            }
                        }
                        Value::Null => "undefined".to_string(),
                        other => js_string(other),
                    };
                    if let Err(e) = check_pdf_page(app, &raw, &page_value, &page_display) {
                        return admission_error(e);
                    }
                }
            }
            _ => {}
        }
    }
    let job = match existing {
        Some(job) => job,
        None => match app.job_create(CreateJobInit {
            kind: kind.to_string(),
            chat_id: chat_id.to_string(),
            tool_call_id: tool_call_id.to_string(),
            input: Some(input.clone()),
            activity: None,
            plugin: None,
        }) {
            Ok(job) => {
                spawn_run_job(app.clone(), job.id().to_string(), Some(input));
                job
            }
            Err(e) => return admission_error(e.to_string()),
        },
    };
    let ack = format!("Dispatched (job {}). {}", job.id(), ack_for(kind));
    // parity: tool-execute.ts toToolResult (162-180) — a string result
    // rides verbatim as content AND as details.
    let mut result = ToolResult::text(ack.clone());
    result.details = Value::String(ack);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    // parity: learnharness/src/agent/subscription-connections.ts:11-15
    // — spec spikes/subscription-cycle.md §2.3/§4 (S1): production
    // reads the DISABLED registry (subscription ⇒ false, BYOK ⇒
    // true, exactly the pre-S1 narrowing); the injected-registry
    // seam admits connected+consenting subscription providers.
    #[test]
    fn connection_background_allowed_seam() {
        use lh_core::subscription::{SubscriptionConnectionRegistry, SubscriptionConnectionStatus};

        assert!(connection_background_allowed("openai"));
        assert!(connection_background_allowed("faux"));
        for provider in ["chatgpt", "github-copilot-subscription", "xai-subscription"] {
            assert!(!connection_background_allowed(provider), "{provider}");
        }

        let fake = SubscriptionConnectionRegistry::enabled_with_statuses([(
            "chatgpt",
            SubscriptionConnectionStatus {
                connected: true,
                allow_background_use: true,
            },
        )]);
        assert!(connection_background_allowed_in("chatgpt", &fake));
        assert!(!connection_background_allowed_in("xai-subscription", &fake));
        assert!(connection_background_allowed_in("openai", &fake));

        // The provider set delegates to the lh-core law unchanged.
        assert!(is_subscription_provider("chatgpt"));
        assert!(!is_subscription_provider("github-copilot"));
    }

    // parity: learnharness/tests/jobs.test.ts wake/abort sections —
    // worker concurrency law (settings.ts:798-799,605).
    #[test]
    fn worker_concurrency_reads_positive_safe_int_else_default_8() {
        let settings: Settings =
            serde_json::from_value(json!({"agent": {"workerRequestConcurrency": 3}})).unwrap();
        assert_eq!(worker_concurrency_of(&settings), 3);
        for bad in [json!(0), json!(-1), json!(2.5), json!("4"), json!(null)] {
            let settings: Settings =
                serde_json::from_value(json!({"agent": {"workerRequestConcurrency": bad}}))
                    .unwrap();
            assert_eq!(worker_concurrency_of(&settings), 8);
        }
        let empty: Settings = serde_json::from_value(json!({"version": 1})).unwrap();
        assert_eq!(worker_concurrency_of(&empty), 8);
    }

    // parity: runner.ts parseSources (588-606) — the port lives in
    // lh-core (`lh_core::jobs::parse_sources`, unit-tested there); this
    // pins the seam the runner consumes.
    #[test]
    fn parse_sources_extracts_markdown_links_deduped_and_capped() {
        let brief = "See [Alpha](https://a.test/x) and [Again](https://a.test/x) plus [Beta](http://b.test) and [Bad](ftp://no.test).";
        let sources = parse_sources(brief, &["https://fetched.test/p".to_string()]);
        assert_eq!(
            json!(sources),
            json!([
                {"title": "Alpha", "url": "https://a.test/x"},
                {"title": "Beta", "url": "http://b.test"},
            ])
        );
        // No markdown links: fetched http(s) URLs only.
        let sources = parse_sources(
            "plain",
            &["https://f.test/a".to_string(), "ftp://x.test".to_string()],
        );
        assert_eq!(
            json!(sources),
            json!([{"title": "f.test", "url": "https://f.test/a"}])
        );
    }

    // parity: runner.ts activityLine (570-583)
    #[test]
    fn activity_line_matches_runner_wording() {
        assert_eq!(
            activity_line("web_search", &json!({"query": "derivative rules"})),
            "web_search: \"derivative rules\""
        );
        assert_eq!(
            activity_line(
                "web_fetch",
                &json!({"url": "https://en.example.test/a/b?x=1"})
            ),
            "web_fetch: en.example.test"
        );
        assert_eq!(
            activity_line("web_fetch", &json!({})),
            "web_fetch: (no url)"
        );
        assert_eq!(activity_line("other_tool", &json!({})), "other_tool");
    }

    // parity: native-messages.ts probeHandoffOwed (1054-1063)
    #[test]
    fn probe_handoff_owed_reads_the_concluded_tail() {
        let assistant = json!({"id": "a1", "role": "assistant", "content": [
            {"type": "toolCall", "id": "d1", "name": "probe_done", "arguments": {}}]});
        let result = json!({"id": "r1", "role": "toolResult", "toolCallId": "d1",
            "toolName": "probe_done", "isError": false, "details": {"ok": true}, "content": []});
        assert!(lh_core::messages::probe_handoff_owed(&[
            assistant.clone(),
            result.clone()
        ]));
        // A later learner message supersedes the handoff.
        let user = json!({"id": "u1", "role": "user", "content": "hi", "timestamp": 2});
        assert!(!lh_core::messages::probe_handoff_owed(&[
            assistant.clone(),
            result.clone(),
            user
        ]));
        // No conclusion, no handoff.
        assert!(!lh_core::messages::probe_handoff_owed(&[assistant]));
        let refused = json!({"id": "r2", "role": "toolResult", "toolCallId": "d1",
            "toolName": "probe_done", "isError": false, "details": {"ok": false}, "content": []});
        let assistant2 = json!({"id": "a2", "role": "assistant", "content": [
            {"type": "toolCall", "id": "d1", "name": "probe_done", "arguments": {}}]});
        assert!(!lh_core::messages::probe_handoff_owed(&[
            assistant2, refused
        ]));
    }

    // ─── App-backed unit tests (dispatch / settle / delete / feed) ──

    fn faux_text(text: &str) -> FauxScript {
        FauxScript {
            steps: vec![lh_pi_protocol::FauxStep {
                content: vec![json!({"type": "text", "text": text})],
                ..Default::default()
            }],
        }
    }

    async fn test_app(
        turn_scripts: Vec<FauxScript>,
        job_scripts: Vec<(&str, Vec<FauxScript>)>,
    ) -> (App, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let mut map: HashMap<String, std::collections::VecDeque<FauxScript>> = HashMap::new();
        for (kind, scripts) in job_scripts {
            map.insert(kind.to_string(), std::collections::VecDeque::from(scripts));
        }
        let config = crate::app::AppConfig {
            data_dir: dir.path().join("data"),
            auth_file: dir.path().join("auth.json"),
            sidecar: lh_pi_client::SidecarConfig::discover(),
            faux_scripts: Some(Arc::new(Mutex::new(std::collections::VecDeque::from(
                turn_scripts,
            )))),
            job_faux_scripts: Some(Arc::new(Mutex::new(map))),
            enable_compaction: true,
            enable_extraction: true,
            prepare_stages: None,
        };
        (App::start(config).await.unwrap(), dir)
    }

    fn seed_chat(app: &App, id: &str) {
        let record = lh_core::chat::ChatRecord::new(
            id.to_string(),
            "Live chat".into(),
            "2026-01-01T00:00:00.000Z".into(),
        );
        app.inner.chats.save(&record).unwrap();
    }

    async fn wait_for<F: Fn() -> bool>(what: &str, pred: F) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while std::time::Instant::now() < deadline {
            if pred() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("timed out waiting for {what}");
    }

    fn result_text(result: &ToolResult) -> String {
        result
            .content
            .first()
            .and_then(|c| c.get("text"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    }

    // parity: learnharness/src/agent/tools/jobs.ts dispatch (98-122) —
    // dedupe by toolCallId (no second spawn on replay), ack text and
    // details both carry the dispatch string; the faux research run
    // finishes and its steer delivers through the wake turn.
    #[tokio::test]
    async fn dispatch_dedupes_by_tool_call_id_and_acks() {
        let (app, _dir) = test_app(
            vec![faux_text("Using the brief now.")],
            vec![(
                "research",
                vec![faux_text("Findings. [Source](https://example.test/s)")],
            )],
        )
        .await;
        seed_chat(&app, "chat_disp");
        let args = json!({"question": "What is true?"});
        let first = dispatch_job_tool(&app, "chat_disp", "call_r1", "research", &args);
        assert!(!first.is_error, "ack is not an error: {first:?}");
        let ack = result_text(&first);
        assert!(ack.starts_with("Dispatched (job job_"), "ack prefix: {ack}");
        assert!(ack.ends_with(RESEARCH_ACK), "ack suffix exact: {ack}");
        assert_eq!(first.details, Value::String(ack.clone()));
        let second = dispatch_job_tool(&app, "chat_disp", "call_r1", "research", &args);
        assert_eq!(result_text(&second), ack, "replay acks the existing job");
        assert_eq!(app.inner.jobs.list_jobs("chat_disp").len(), 1);

        let job_id = app.inner.jobs.list_jobs("chat_disp")[0].id().to_string();
        let app2 = app.clone();
        let steer_id = format!("steer_{job_id}");
        let closure_job_id = job_id.clone();
        wait_for("research steer delivered", move || {
            let done = app2.inner.jobs.get_job(&closure_job_id).is_some_and(|j| {
                j.status() == "done"
                    && j.delivery()
                        .is_some_and(|d| d.status == lh_core::jobs::DeliveryStatus::Delivered)
            });
            let in_record = app2
                .load_chat("chat_disp")
                .map(|r| {
                    r.messages()
                        .iter()
                        .any(|m| m.get("id").and_then(Value::as_str) == Some(steer_id.as_str()))
                })
                .unwrap_or(false);
            done && in_record
        })
        .await;
        let job = app.inner.jobs.get_job(&job_id).unwrap();
        assert_eq!(
            job.result().map(|r| r["sources"].clone()),
            Some(json!([{"title": "Source", "url": "https://example.test/s"}]))
        );
    }

    // parity: jobs.ts admission (152-222) — pdf path and visual
    // image/pdf gates fail the CALL (no job created); a blank image
    // normalizes away before the both-set check.
    #[tokio::test]
    async fn dispatch_admission_failures_create_no_job() {
        let (app, _dir) = test_app(vec![], vec![]).await;
        seed_chat(&app, "chat_adm");
        let pdf = dispatch_job_tool(
            &app,
            "chat_adm",
            "call_p1",
            "pdf",
            &json!({"path": "/definitely/missing/manual.pdf", "question": "q?"}),
        );
        assert!(pdf.is_error);
        assert!(
            result_text(&pdf).starts_with("Cannot open PDF "),
            "{}",
            result_text(&pdf)
        );
        let both = dispatch_job_tool(
            &app,
            "chat_adm",
            "call_v1",
            "visual",
            &json!({"brief": "b", "image": "/tmp/x.png", "pdf": {"path": "/tmp/x.pdf", "page": 1}}),
        );
        assert!(both.is_error);
        assert_eq!(result_text(&both), "Pass either image or pdf, not both.");
        // Blank image "" means no image: normalization runs first, so
        // the pdf check (not the both-set error) reports.
        let blank = dispatch_job_tool(
            &app,
            "chat_adm",
            "call_v2",
            "visual",
            &json!({"brief": "b", "image": "", "pdf": {"path": "/definitely/missing/x.pdf", "page": 2}}),
        );
        assert!(blank.is_error);
        assert!(
            result_text(&blank).starts_with("Cannot open PDF "),
            "{}",
            result_text(&blank)
        );
        assert!(app.inner.jobs.list_jobs("chat_adm").is_empty());
    }

    // parity: pdf-figure.ts checkPdfPage (105-110) + learner-image.ts
    // checkLearnerImage (16-29) — D4 admission deepening: visual pdf
    // page range validated against the opened PDF; image admission is
    // magic-byte sniffing, never the extension.
    #[tokio::test]
    async fn dispatch_visual_admission_checks_page_and_image_magic() {
        let (app, _dir) = test_app(vec![], vec![]).await;
        seed_chat(&app, "chat_adm2");
        let fixture = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../learnharness/tests/fixtures/sample-3page.pdf"
        );
        let canonical = std::fs::canonicalize(fixture).unwrap();
        // Out-of-range page: fails the CALL with the TS range message.
        let oor = dispatch_job_tool(
            &app,
            "chat_adm2",
            "call_vpage9",
            "visual",
            &json!({"brief": "b", "pdf": {"path": fixture, "page": 9}}),
        );
        assert!(oor.is_error, "{oor:?}");
        assert_eq!(
            result_text(&oor),
            format!(
                "PDF {} has 3 pages; page 9 does not exist",
                canonical.display()
            )
        );
        assert!(app.inner.jobs.list_jobs("chat_adm2").is_empty());
        // In-range page passes admission (job created).
        let ok = dispatch_job_tool(
            &app,
            "chat_adm2",
            "call_vpage2",
            "visual",
            &json!({"brief": "b", "pdf": {"path": fixture, "page": 2}}),
        );
        assert!(!ok.is_error, "in-range page admitted: {ok:?}");
        assert!(app
            .inner
            .jobs
            .find_job_by_tool_call_id("chat_adm2", "call_vpage2")
            .is_some());

        // Magic-byte mismatch: text bytes in a .png fail the sniff.
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("fake.png");
        std::fs::write(&fake, b"this is not an image").unwrap();
        let bad = dispatch_job_tool(
            &app,
            "chat_adm2",
            "call_vimg1",
            "visual",
            &json!({"brief": "b", "image": fake.to_string_lossy()}),
        );
        assert!(bad.is_error);
        assert!(
            result_text(&bad).contains("not a supported image (jpg, png, gif, webp, or bmp)"),
            "{}",
            result_text(&bad)
        );
        // Real PNG bytes under a .txt name pass (sniff, not extension).
        const PNG_1PX: &[u8] = &[
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9c, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
        ];
        let real = dir.path().join("real.txt");
        std::fs::write(&real, PNG_1PX).unwrap();
        let good = dispatch_job_tool(
            &app,
            "chat_adm2",
            "call_vimg2",
            "visual",
            &json!({"brief": "b", "image": real.to_string_lossy()}),
        );
        assert!(
            !good.is_error,
            "magic bytes pass regardless of extension: {good:?}"
        );
    }

    // parity: learnharness/tests/researcher-pdf.test.ts — web_fetch_pdf
    // download+triage and the path-scoped follow-up tools, driven through
    // the same handler shapes the job loop routes to (no network: the
    // fetcher is a stub returning the committed fixture's bytes).
    struct StubBytesFetch {
        pages: HashMap<String, crate::search::FetchedBytes>,
        calls: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait::async_trait]
    impl crate::search::WebFetch for StubBytesFetch {
        async fn get(
            &self,
            _url: &str,
            _accept: &str,
        ) -> Result<crate::search::FetchedPage, String> {
            Err("text fetch unused in this stub".to_string())
        }
        async fn get_bytes(
            &self,
            url: &str,
            _accept: &str,
            _max_bytes: u64,
            _timeout: std::time::Duration,
        ) -> Result<crate::search::FetchedBytes, String> {
            self.calls.lock().unwrap().push(url.to_string());
            self.pages
                .get(url)
                .cloned()
                .ok_or_else(|| format!("no stub page for {url}"))
        }
    }

    fn fixture_pdf_bytes() -> Vec<u8> {
        std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../learnharness/tests/fixtures/sample-3page.pdf"
        ))
        .unwrap()
    }

    #[tokio::test]
    async fn web_fetch_pdf_downloads_triages_and_tools_read_it_scoped() {
        let dir = tempfile::tempdir().unwrap();
        let url = "https://example.com/paper.pdf";
        let bytes = fixture_pdf_bytes();
        let fetcher = StubBytesFetch {
            pages: HashMap::from([(
                url.to_string(),
                crate::search::FetchedBytes {
                    status: 200,
                    status_text: "OK".into(),
                    final_url: url.into(),
                    content_type: "application/pdf".into(),
                    content_length: Some(bytes.len() as u64),
                    body: bytes.clone(),
                },
            )]),
            calls: Arc::new(Mutex::new(Vec::new())),
        };
        let result = crate::search::execute_web_fetch_pdf(&fetcher, url, dir.path()).await;
        assert!(!result.is_error, "{result:?}");
        let summary = result.details.clone();
        assert_eq!(summary["page_count"], 3);
        assert_eq!(summary["size_class"], "short");
        assert_eq!(summary["flagged_pages"], json!([]));
        let path = summary["path"].as_str().unwrap().to_string();
        assert!(path.ends_with(".pdf"), "{path}");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            bytes,
            "the PDF bytes land on disk"
        );
        assert_eq!(fetcher.calls.lock().unwrap().as_slice(), [url]);
        assert!(path.ends_with("paper-000000.pdf"), "{path}");
        // A second download of the same URL takes the next free suffix.
        let again = crate::search::execute_web_fetch_pdf(&fetcher, url, dir.path()).await;
        let path2 = again.details["path"].as_str().unwrap().to_string();
        assert!(path2.ends_with("paper-000001.pdf"), "{path2}");

        // Follow-up tools read the download page-level.
        let extract = researcher_pdf_tool(
            "pdf_extract",
            &json!({"path": path, "pages": "2"}),
            dir.path(),
        );
        let extract_text = extract.content[0]["text"].as_str().unwrap_or_default();
        assert!(extract_text.contains("--- Page 2 ---"), "{extract_text}");
        assert!(extract_text.contains("force equals"), "{extract_text}");
        let search = researcher_pdf_tool(
            "pdf_search",
            &json!({"path": path, "query": "force"}),
            dir.path(),
        );
        assert_eq!(search.details["hits"][0]["page"], 2);
        let info = researcher_pdf_tool("pdf_info", &json!({"path": path}), dir.path());
        assert_eq!(info.details["page_count"], 3);
        assert_eq!(info.details["size_class"], "short");

        // The temp-dir wall (researcher-pdf.test.ts:144-152).
        let wall = researcher_pdf_tool("pdf_info", &json!({"path": "/etc/passwd"}), dir.path());
        assert_eq!(
            wall.content[0]["text"],
            "pdf_info failed: path must stay inside this job's download dir"
        );
        let traversal = researcher_pdf_tool(
            "pdf_extract",
            &json!({"path": "../../etc/passwd", "pages": "1"}),
            dir.path(),
        );
        assert_eq!(
            traversal.content[0]["text"],
            "pdf_extract failed: path must stay inside this job's download dir"
        );
    }

    // parity: researcher-pdf.test.ts:126-140 — non-PDF and non-http(s)
    // downloads are error STRINGS, never error results.
    #[tokio::test]
    async fn web_fetch_pdf_rejects_non_pdf_and_bad_scheme_as_strings() {
        let dir = tempfile::tempdir().unwrap();
        let url = "https://example.com/doc";
        let fetcher = StubBytesFetch {
            pages: HashMap::from([(
                url.to_string(),
                crate::search::FetchedBytes {
                    status: 200,
                    status_text: "OK".into(),
                    final_url: url.into(),
                    content_type: "text/html".into(),
                    content_length: None,
                    body: b"<html>just a page</html>".to_vec(),
                },
            )]),
            calls: Arc::new(Mutex::new(Vec::new())),
        };
        let not_pdf = crate::search::execute_web_fetch_pdf(&fetcher, url, dir.path()).await;
        assert!(!not_pdf.is_error);
        let text = not_pdf.content[0]["text"].as_str().unwrap();
        assert!(text.contains("web_fetch_pdf failed"), "{text}");
        assert!(text.contains("Not a PDF"), "{text}");
        let ftp =
            crate::search::execute_web_fetch_pdf(&fetcher, "ftp://example.com/x.pdf", dir.path())
                .await;
        assert!(!ftp.is_error);
        assert!(ftp.content[0]["text"]
            .as_str()
            .unwrap()
            .contains("invalid URL"));
    }

    // parity: learnharness/src/agent/subagents/pi-run.ts:136 —
    // spec/spikes/subscription-cycle.md §1.3 (S2c): unadmitted DD-2
    // usage folds nothing into the job record; absent annotation
    // (BYOK) folds as before. Assistant `data:`-shaped usage rides
    // the same Pi usage object the TS subscriber sees.
    #[tokio::test]
    async fn job_usage_accumulate_gates_on_dd2_annotation() {
        let (app, _dir) = test_app(vec![], vec![]).await;
        seed_chat(&app, "chat_money");
        let usage_slot = Arc::new(Mutex::new(None));
        let handler = JobHandler {
            app: app.clone(),
            job_id: "job_money".into(),
            kind: "research".into(),
            model_stamp: "chatgpt:gpt-5".into(),
            cancel: CancellationToken::new(),
            usage: usage_slot.clone(),
            ctx: Mutex::new(lh_agent::ToolContext {
                plan: None,
                home: dirs_home(),
                sensitive_extra: vec![],
                question_posed: false,
                probe_done: false,
                plan_changed: false,
                active_problem: false,
            }),
            fetched_urls: None,
            pdf_dir: None,
            driver_stub: false,
            demo_state: None,
        };
        let usage_obj = json!({"input": 10, "output": 3, "cacheRead": 0, "cacheWrite": 0});
        let unadmitted = json!({
            "type": "message_end",
            "message": {"role": "assistant", "stopReason": "stop",
                        "lhUsageAdmitted": false, "usage": usage_obj.clone()}
        });
        <JobHandler as RunHandler>::on_event(&handler, unadmitted);
        assert!(
            usage_slot.lock().unwrap().is_none(),
            "unadmitted usage must not accumulate"
        );
        let admitted = json!({
            "type": "message_end",
            "message": {"role": "assistant", "stopReason": "stop",
                        "lhUsageAdmitted": true, "usage": usage_obj.clone()}
        });
        <JobHandler as RunHandler>::on_event(&handler, admitted);
        assert!(usage_slot.lock().unwrap().is_some(), "admitted folds");
        let byok = json!({
            "type": "message_end",
            "message": {"role": "assistant", "stopReason": "stop", "usage": usage_obj}
        });
        <JobHandler as RunHandler>::on_event(&handler, byok);
        let folded = usage_slot.lock().unwrap().clone().expect("folded");
        assert_eq!(folded.model, "chatgpt:gpt-5");
        assert_eq!(folded.steps, 2, "admitted + BYOK folds, unadmitted skipped");
    }

    // parity: learnharness/src/server/jobs.ts:389-394 (registry half) —
    // spec/spikes/subscription-cycle.md §1.2 step 7 (S2c): restore
    // marks the run automatic-deferred and un-hands only the automatic
    // entries handed to it; other entries keep their hand.
    #[tokio::test]
    async fn restore_uncommitted_automatic_unhands_automatic_only() {
        let (app, _dir) = test_app(vec![], vec![]).await;
        seed_chat(&app, "chat_restore");
        register_live_agent(&app, "chat_restore", "run_r", true, None);
        let auto = queue_steer(
            &app,
            "chat_restore",
            json!({"id": "auto_1", "role": "custom", "customType": "subagent-result"}),
            false,
        );
        let keep = queue_steer(
            &app,
            "chat_restore",
            json!({"id": "learner_1", "role": "user", "content": "hi"}),
            false,
        );
        auto.flags.lock().unwrap().handed_to = Some("run_r".to_string());
        keep.flags.lock().unwrap().handed_to = Some("run_r".to_string());

        restore_uncommitted_automatic(&app, "chat_restore", "run_r", &["auto_1".to_string()], &[])
            .await;

        assert_eq!(auto.flags.lock().unwrap().handed_to, None);
        assert_eq!(
            keep.flags.lock().unwrap().handed_to.as_deref(),
            Some("run_r"),
            "non-automatic hand is untouched"
        );
        assert!(app
            .inner
            .wake
            .lock()
            .unwrap()
            .automatic_deferred
            .contains("run_r"));
    }

    // parity: learnharness/src/server/jobs.ts:656-667 (un-hand half) —
    // spec/spikes/subscription-cycle.md §3.3 (S2c): on a consent change
    // that leaves automatic follow-ups disallowed, unconsumed handed
    // entries for a live subscription run pull back to pending. The
    // disabled registry is the production consent read (S1 flip OFF),
    // so a chatgpt conversation is exactly the disallowed case.
    #[tokio::test]
    async fn subscription_change_unhands_unconsumed_automatic() {
        let (app, _dir) = test_app(vec![], vec![]).await;
        app.set_model_slot("strong", "chatgpt", "gpt-5", None).unwrap();
        seed_chat(&app, "chat_consent");
        register_live_agent(&app, "chat_consent", "run_c", true, None);
        let entry = queue_steer(
            &app,
            "chat_consent",
            json!({"id": "auto_c", "role": "custom", "customType": "subagent-result"}),
            false,
        );
        entry.flags.lock().unwrap().handed_to = Some("run_c".to_string());

        on_subscription_change(&app).await;

        assert_eq!(
            entry.flags.lock().unwrap().handed_to,
            None,
            "unconsumed handed automatic work pulls back on consent-off"
        );
    }

    // parity: jobs.ts settleSteers (414-438) — a marker handed to the
    // settling run but never injected returns to pending (handedTo
    // cleared, by run_id identity); a later settlement carrying the
    // marker completes it and acknowledges delivery.
    #[tokio::test]
    async fn settle_steers_requeues_stranded_and_completes_delivered() {
        let (app, _dir) = test_app(vec![faux_text("ok")], vec![]).await;
        seed_chat(&app, "chat_settle");
        let job = app
            .job_create(CreateJobInit {
                kind: "research".into(),
                chat_id: "chat_settle".into(),
                tool_call_id: "call_s1".into(),
                input: Some(json!({"question": "q?"})),
                activity: None,
                plugin: None,
            })
            .unwrap();
        app.job_update(
            job.id(),
            &patch(vec![
                ("status", json!("error")),
                ("error", json!("Aborted by learner")),
                ("activity", json!("aborted")),
                ("delivery", json!({"kind": "abort", "status": "pending"})),
            ]),
        );
        register_live_agent(&app, "chat_settle", "run_1", true, None);
        let steer = build_abort_steer(&job);
        let entry = queue_steer(&app, "chat_settle", steer.clone(), false);
        {
            let mut flags = entry.flags.lock().unwrap();
            flags.handed_to = Some("run_1".to_string());
            flags.deferred = true; // keep the pump parked during the unit settle
        }
        // Settled by a DIFFERENT run: the marker is not this run's to clear.
        settle_steers(&app, "chat_settle", &[], false, Some("run_other"));
        assert_eq!(
            entry.flags.lock().unwrap().handed_to.as_deref(),
            Some("run_1")
        );
        // Settled by run_1 without the marker: handed clears, entry stays.
        settle_steers(&app, "chat_settle", &[], false, Some("run_1"));
        assert_eq!(entry.flags.lock().unwrap().handed_to, None);
        assert_eq!(queue_entries(&app, "chat_settle").len(), 1);
        // Settlement carrying the marker completes + acknowledges.
        settle_steers(
            &app,
            "chat_settle",
            std::slice::from_ref(&steer),
            false,
            Some("run_1"),
        );
        assert!(queue_entries(&app, "chat_settle").is_empty());
        let job = app.inner.jobs.get_job(job.id()).unwrap();
        assert_eq!(
            job.delivery(),
            Some(lh_core::jobs::Delivery {
                kind: lh_core::jobs::DeliveryKind::Abort,
                status: lh_core::jobs::DeliveryStatus::Delivered,
            })
        );
        assert_eq!(job.error(), Some("Aborted by learner"));
    }

    // parity: jobs.ts session deletion (discard + deleteJobsForChat)
    // and observability.ts activityFeed job slice (90-111).
    #[tokio::test]
    async fn delete_chat_refused_while_job_live_and_activity_feed_joins() {
        let (app, _dir) = test_app(vec![], vec![]).await;
        seed_chat(&app, "chat_live");
        let job = app
            .job_create(CreateJobInit {
                kind: "research".into(),
                chat_id: "chat_live".into(),
                tool_call_id: "call_l1".into(),
                input: Some(json!({"question": "q?"})),
                activity: None,
                plugin: None,
            })
            .unwrap();
        app.job_update(
            job.id(),
            &patch(vec![(
                "usage",
                json!({"model": "faux:faux", "inputTokens": 10, "outputTokens": 2, "steps": 1}),
            )]),
        );
        app.inner.job_runs.lock().unwrap().insert(
            job.id().to_string(),
            JobRunEntry {
                run_id: "run_live".to_string(),
                cancel: CancellationToken::new(),
            },
        );
        assert!(matches!(app.delete_chat("chat_live"), Err(AppError::Busy)));
        let feed = app.activity_feed();
        assert_eq!(feed.len(), 1);
        assert_eq!(feed[0].job.id(), job.id());
        assert_eq!(feed[0].title, "Live chat");
        assert_eq!(
            feed[0].cost_usd, None,
            "faux model is unpriced, never fake $0"
        );
        assert_eq!(feed[0].context_limit, None);
        app.inner.job_runs.lock().unwrap().remove(job.id());
        app.job_update(job.id(), &patch(vec![("status", json!("done"))]));
        app.delete_chat("chat_live").unwrap();
        assert!(app.inner.jobs.list_jobs("chat_live").is_empty());
        assert!(app.load_chat("chat_live").is_err());
    }

    // parity: learnharness/src/server/custom-provider.ts:46 readiness via the
    // shared attach helper; providerKeyPresent(custom) = provider available
    // (keys.ts:200), so a stale binding refuses as a missing key.
    #[tokio::test]
    async fn resolve_job_model_attaches_ready_custom_spec() {
        let (app, dir) = test_app(vec![], vec![]).await;
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let id = "0123456789abcdef0123456789abcdef";
        let base = "http://127.0.0.1:11434/v1";
        let settings = json!({
            "version": 1,
            "models": {"cheap": {"model": {"provider": "custom", "id": "m1"}}},
            "customProvider": {
                "credentialBindingId": id, "authMode": "keyless", "baseUrl": base,
                "models": [{"id": "m1"}]
            }
        })
        .to_string();
        std::fs::write(data.join("settings.json"), settings).unwrap();
        let binding = json!({
            "version": 1, "id": id, "baseUrl": base, "authMode": "keyless"
        })
        .to_string();
        let auth = json!({"__learnharness_custom_provider_binding": binding}).to_string();
        std::fs::write(&app.inner.config.auth_file, auth).unwrap();

        assert!(provider_key_present(&app, "custom"));
        let spec = match resolve_job_model(&app, "research") {
            Ok(spec) => spec,
            Err(_) => panic!("keyless custom job resolves"),
        };
        assert_eq!(spec.provider, "custom");
        let custom = spec.custom_provider.expect("shared attach ran");
        assert!(custom.keyless);
        assert_eq!(custom.base_url, base);

        // Break the binding nonce: availability and resolution refuse.
        let binding = json!({
            "version": 1, "id": "ffffffffffffffffffffffffffffffff",
            "baseUrl": base, "authMode": "keyless"
        })
        .to_string();
        let auth = json!({"__learnharness_custom_provider_binding": binding}).to_string();
        std::fs::write(&app.inner.config.auth_file, auth).unwrap();
        assert!(!provider_key_present(&app, "custom"));
        assert!(matches!(
            resolve_job_model(&app, "research"),
            Err(JobRefusal::KeyMissing(_))
        ));
    }

    // ─── V3 demo-builder tools (demo-builder.ts:99-147) ──────────────────
    // Handler-level pins: exact result strings (ERROR: lines are
    // ordinary text, never isError — tool-execute.ts toToolResult),
    // activity lines, and state stamps. The job-level gate is pinned
    // in tests/demo.rs.
    struct UnavailableDemoVerifier;

    #[async_trait::async_trait]
    impl lh_browser::DemoVerifier for UnavailableDemoVerifier {
        fn unavailable_reason(&self) -> Option<String> {
            Some("no chrome here".to_string())
        }
        async fn run_demo(
            &self,
            _html: &str,
            _opts: lh_browser::RunDemoOptions,
        ) -> Result<lh_browser::DemoRunResult, lh_browser::BrowserError> {
            Err(lh_browser::BrowserError::Protocol(
                "should not run".to_string(),
            ))
        }
    }

    async fn demo_test_handler(
        app: &App,
        chat_id: &str,
    ) -> (Arc<JobHandler>, Arc<Mutex<DemoBuilderState>>, String) {
        seed_chat(app, chat_id);
        let job = app
            .job_create(CreateJobInit {
                kind: "demo".into(),
                chat_id: chat_id.into(),
                tool_call_id: "call_demo_unit".into(),
                input: Some(json!({"title": "T", "brief": "b"})),
                activity: None,
                plugin: None,
            })
            .unwrap();
        let state = Arc::new(Mutex::new(DemoBuilderState::default()));
        let engine = ModelSpec {
            provider: "faux".to_string(),
            id: "faux".to_string(),
            thinking_level: None,
            faux: None,
            custom_provider: None,
        };
        let handler = make_job_handler(
            app,
            &job,
            &engine,
            &CancellationToken::new(),
            Arc::new(Mutex::new(None)),
            None,
            None,
            false,
            Some(state.clone()),
        );
        (handler, state, job.id().to_string())
    }

    async fn exec_demo_tool(handler: &JobHandler, name: &str, args: Value) -> ToolResult {
        <JobHandler as RunHandler>::execute_tool(
            handler,
            ToolExecuteParams {
                run_id: "run_demo_unit".to_string(),
                tool_call_id: "call_demo_unit".to_string(),
                tool_name: name.to_string(),
                args,
            },
        )
        .await
    }

    fn job_activity(app: &App, job_id: &str) -> String {
        app.inner
            .jobs
            .get_job(job_id)
            .map(|j| j.activity().to_string())
            .unwrap_or_default()
    }

    // parity: demo-builder.ts:112-144 — write/run happy path, empty
    // write, run-before-write, KB + clean activity lines, state stamps.
    #[tokio::test]
    async fn demo_tools_write_run_strings_activity_and_state() {
        let (app, _dir) = test_app(vec![], vec![]).await;
        let fake = Arc::new(lh_browser::fake::FakeVerifier::ok());
        app.set_demo_verifier(fake.clone());
        let (handler, state, job_id) = demo_test_handler(&app, "chat_demo_tools").await;

        // run_demo before write_demo: ERROR string, not an error result.
        let early = exec_demo_tool(&handler, "run_demo", json!({})).await;
        assert!(!early.is_error, "{early:?}");
        assert_eq!(
            result_text(&early),
            "ERROR: nothing to run — call write_demo first."
        );

        // Blank write: ERROR string, state untouched; the activity
        // keeps the bare tool-start line (onToolStart, :215).
        let blank = exec_demo_tool(&handler, "write_demo", json!({"html": "   "})).await;
        assert!(!blank.is_error, "{blank:?}");
        assert_eq!(
            result_text(&blank),
            "ERROR: empty document — write the full HTML."
        );
        assert_eq!(blank.details, Value::String(result_text(&blank)));
        assert!(state.lock().unwrap().html.is_none());
        assert_eq!(job_activity(&app, &job_id), "write_demo");

        // Real write: KB activity (JS toFixed(1)) + Saved text.
        let html = "x".repeat(2048);
        let saved = exec_demo_tool(&handler, "write_demo", json!({"html": html})).await;
        assert_eq!(
            result_text(&saved),
            "Saved (2048 bytes). Now call run_demo to test it — never deliver untested."
        );
        assert_eq!(job_activity(&app, &job_id), "write_demo: 2.0 KB");
        assert_eq!(state.lock().unwrap().html.as_deref(), Some(html.as_str()));

        // Clean run: PASSED text, clean activity, tested stamps.
        let ran = exec_demo_tool(&handler, "run_demo", json!({})).await;
        assert_eq!(
            result_text(&ran),
            "PASSED: no console errors, no uncaught errors, no failed requests. If you are satisfied, finish with your notes; otherwise keep improving and re-test."
        );
        assert_eq!(job_activity(&app, &job_id), "run_demo: clean");
        {
            let guard = state.lock().unwrap();
            assert_eq!(guard.tested_html.as_deref(), Some(html.as_str()));
            assert!(guard.last_result.as_ref().is_some_and(|r| r.ok));
        }
        assert_eq!(fake.calls().len(), 1);
        assert_eq!(fake.calls()[0].html, html);
        assert_eq!(fake.calls()[0].probe, None);
    }

    // parity: demo-builder.ts:140-143 (counts activity + FAILED text)
    // and :133-137 (browser error string + activity, state untouched).
    #[tokio::test]
    async fn demo_run_failure_counts_and_browser_error() {
        let (app, _dir) = test_app(vec![], vec![]).await;
        let (handler, state, job_id) = demo_test_handler(&app, "chat_demo_fail").await;
        let html = "<!doctype html><html><body>broken</body></html>";
        app.set_demo_verifier(Arc::new(lh_browser::fake::FakeVerifier::new(
            lh_browser::DemoRunResult::new(
                vec!["Uncaught ReferenceError: foo is not defined".to_string()],
                vec![],
                vec![],
                None,
                false,
            ),
        )));
        let _ = exec_demo_tool(&handler, "write_demo", json!({"html": html})).await;
        let ran = exec_demo_tool(&handler, "run_demo", json!({})).await;
        assert!(!ran.is_error, "{ran:?}");
        assert_eq!(job_activity(&app, &job_id), "run_demo: 1 console error");
        assert_eq!(
            result_text(&ran),
            "FAILED: 1 console error.\nConsole errors:\n- Uncaught ReferenceError: foo is not defined\nFix the document (write_demo) and re-test (run_demo)."
        );

        // Verifier throw: browser-error string, state stamps untouched.
        app.set_demo_verifier(Arc::new(lh_browser::fake::FakeVerifier::failing("kaput")));
        let crashed = exec_demo_tool(&handler, "run_demo", json!({})).await;
        assert!(!crashed.is_error, "{crashed:?}");
        assert_eq!(
            result_text(&crashed),
            "HEADLESS ERROR (retrying may help): CDP protocol error: kaput"
        );
        assert_eq!(job_activity(&app, &job_id), "run_demo: browser error");
        let guard = state.lock().unwrap();
        assert_eq!(guard.tested_html.as_deref(), Some(html));
        assert!(
            guard.last_result.as_ref().is_some_and(|r| !r.ok),
            "the earlier failed run is still the last completed stamp"
        );
    }

    // parity: demo-builder.ts:128-129 — unavailable mid-loop is a
    // result string; the run's stamps stay untouched.
    #[tokio::test]
    async fn demo_run_unavailable_is_a_result_string() {
        let (app, _dir) = test_app(vec![], vec![]).await;
        app.set_demo_verifier(Arc::new(UnavailableDemoVerifier));
        let (handler, state, _job_id) = demo_test_handler(&app, "chat_demo_unavail").await;
        let _ = exec_demo_tool(&handler, "write_demo", json!({"html": "<p>x</p>"})).await;
        let ran = exec_demo_tool(&handler, "run_demo", json!({})).await;
        assert!(!ran.is_error, "{ran:?}");
        assert_eq!(result_text(&ran), "HEADLESS UNAVAILABLE: no chrome here");
        let guard = state.lock().unwrap();
        assert!(guard.tested_html.is_none() && guard.last_result.is_none());
    }

    // ─── V4 visual-maker tools (visual-maker.ts:353-469) ──────────────
    // Handler-level pins: exact result strings, isError law, activity
    // lines, and state stamps. The job-level loop is pinned in
    // tests/visual.rs.

    // parity: visual-maker.ts:211-214 + headless.ts:683-685 — the
    // unavailable quirk fails the maker before any model call when no
    // browser executable is found, even though rendering is native.
    #[test]
    fn visual_unavailable_quirk_branches() {
        assert_eq!(
            visual_unavailable_reason(false),
            Some(lh_browser::UNAVAILABLE_MESSAGE.to_string())
        );
        assert_eq!(visual_unavailable_reason(true), None);
        // The production probe is the lh-browser discovery existence.
        let _ = lh_browser::find_browser_exe();
    }

    fn visual_tool_text(results: &[Value], idx: usize) -> &str {
        results[idx]["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
    }

    // parity: visual-maker.ts:353-420 — write/edit exact strings and
    // state stamps in draw mode.
    #[tokio::test]
    async fn visual_tools_write_edit_exact_strings_and_state() {
        let (app, _dir) = test_app(vec![], vec![]).await;
        seed_chat(&app, "chat_visual_tools");
        let job = app
            .job_create(CreateJobInit {
                kind: "visual".into(),
                chat_id: "chat_visual_tools".into(),
                tool_call_id: "call_visual_unit".into(),
                input: Some(json!({"brief": "b"})),
                activity: None,
                plugin: None,
            })
            .unwrap();
        let job_id = job.id().to_string();
        let envelope = lh_media::ResizeEnvelope::default();
        let cancel = CancellationToken::new();
        let mut state = VisualState::default();
        let mut results: Vec<Value> = Vec::new();
        let exec = |state: &mut VisualState, results: &mut Vec<Value>, name: &str, args: Value| {
            let call = json!({"id": "c", "name": name, "arguments": args});
            execute_visual_call(
                &app,
                &job_id,
                state,
                lh_agent::VisualMode::Draw,
                None,
                None,
                None,
                &envelope,
                &call,
                results,
                &cancel,
            )
            .unwrap();
        };

        exec(
            &mut state,
            &mut results,
            "edit_svg",
            json!({"old_text": "a", "new_text": "b"}),
        );
        assert_eq!(
            visual_tool_text(&results, 0),
            "ERROR: nothing to edit — call write_svg first."
        );
        assert_eq!(results[0]["isError"], true);

        exec(
            &mut state,
            &mut results,
            "write_svg",
            json!({"svg": "hello"}),
        );
        assert_eq!(
            visual_tool_text(&results, 1),
            "ERROR: expected a complete <svg>…</svg> document in the `svg` field."
        );
        assert!(state.current_svg.is_none());

        let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100\" height=\"80\"><text>dup and dup</text></svg>";
        exec(&mut state, &mut results, "write_svg", json!({"svg": svg}));
        assert_eq!(
            visual_tool_text(&results, 2),
            format!(
                "Saved ({} bytes). Call render_svg to look at it.",
                svg.len()
            )
        );
        assert!(job_activity(&app, &job_id).starts_with("write_svg: "));

        exec(
            &mut state,
            &mut results,
            "edit_svg",
            json!({"old_text": "dup", "new_text": "XXX"}),
        );
        assert_eq!(
            visual_tool_text(&results, 3),
            "ERROR: old_text appears 2 times — it must match EXACTLY ONCE. Include more surrounding context to make it unique."
        );
        assert_eq!(state.current_svg.as_deref(), Some(svg), "not applied");

        exec(
            &mut state,
            &mut results,
            "edit_svg",
            json!({"old_text": "missing words", "new_text": "x"}),
        );
        assert!(
            visual_tool_text(&results, 4)
                .starts_with("ERROR: old_text not found. Closest line for reference:\n1 | <svg"),
            "{}",
            visual_tool_text(&results, 4)
        );

        exec(
            &mut state,
            &mut results,
            "edit_svg",
            json!({"old_text": "dup and dup", "new_text": "unique"}),
        );
        assert_eq!(
            visual_tool_text(&results, 5),
            "OK — replaced 1 occurrence. Call render_svg to look at the edited SVG."
        );
        assert!(state
            .current_svg
            .as_deref()
            .is_some_and(|s| s.contains("unique")));
        assert_eq!(job_activity(&app, &job_id), "edit_svg: applied");

        exec(&mut state, &mut results, "bogus", json!({}));
        assert_eq!(
            visual_tool_text(&results, 6),
            "ERROR: unknown tool \"bogus\". Use write_svg, edit_svg, or render_svg."
        );
    }

    // parity: annotation-svg.ts:7-41 via visual-maker.ts:359-363 — a
    // placement problem rejects the write with the exact protocol
    // string and leaves nothing saved.
    #[tokio::test]
    async fn visual_write_placement_reject_exact_strings() {
        let (app, _dir) = test_app(vec![], vec![]).await;
        seed_chat(&app, "chat_visual_place");
        let job = app
            .job_create(CreateJobInit {
                kind: "visual".into(),
                chat_id: "chat_visual_place".into(),
                tool_call_id: "call_visual_place".into(),
                input: Some(json!({"brief": "b"})),
                activity: None,
                plugin: None,
            })
            .unwrap();
        let job_id = job.id().to_string();
        let envelope = lh_media::ResizeEnvelope::default();
        let cancel = CancellationToken::new();
        let mut state = VisualState {
            learner: Some(VisualLearnerImage {
                path: "x.png".to_string(),
                snapshot_id: "0".repeat(64),
                mime: "image/png".to_string(),
                data_base64: String::new(),
                bytes: Vec::new(),
                width: 4,
                height: 3,
                page: None,
                crop: None,
            }),
            ..Default::default()
        };
        let mut results: Vec<Value> = Vec::new();
        let exec = |state: &mut VisualState, results: &mut Vec<Value>, svg: &str| {
            let call = json!({"id": "c", "name": "write_svg", "arguments": {"svg": svg}});
            execute_visual_call(
                &app,
                &job_id,
                state,
                lh_agent::VisualMode::Image,
                None,
                None,
                None,
                &envelope,
                &call,
                results,
                &cancel,
            )
            .unwrap();
        };

        exec(
            &mut state,
            &mut results,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"10\"><image href=\"learner-image\" x=\"0\" y=\"0\" width=\"4\" height=\"3\"/><script>alert(1)</script></svg>",
        );
        assert_eq!(
            visual_tool_text(&results, 0),
            "ERROR: annotation SVGs must use static SVG marks and inline styling."
        );
        assert!(state.current_svg.is_none(), "rejected write is not saved");

        exec(
            &mut state,
            &mut results,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"10\"><rect width=\"10\" height=\"10\"/></svg>",
        );
        assert_eq!(
            visual_tool_text(&results, 1),
            "ERROR: the SVG must place the learner's image exactly once with <image href=\"learner-image\" …/> (found 0)."
        );
        assert!(state.current_svg.is_none());
    }
}
