//! [`App`]: the in-process LearnHarness service.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use lh_core::chat::{ChatRecord, SideChatThread};
use lh_core::question::QuestionAnswer;
use lh_pi_client::{PiClient, SidecarConfig};
use lh_pi_protocol::{FauxScript, ModelInfo};
use serde_json::Value;
use tokio::sync::broadcast;

use crate::pricing::PriceCatalog;
use crate::view::{ChatSummary, SessionView};

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// A turn is already running for this chat (TS: HTTP 409).
    #[error("a turn is already running for this session")]
    Busy,
    #[error("session not found")]
    NotFound,
    /// No model configured for the needed slot (TS: `models_not_configured`, 503).
    #[error("no model is configured; choose one in Settings → Models")]
    ModelsNotConfigured,
    /// The side conversation already has a live answer (TS: side-chat
    /// ask 409, `{"error":"This side conversation is still being answered"}`).
    #[error("This side conversation is still being answered")]
    SideBusy,
    /// The resolved provider has no key (TS: `provider_key_missing`,
    /// 503; settings.ts:172-180 envelope wording via the jobs helper).
    #[error("{}", crate::jobs::provider_key_missing_error(provider))]
    ProviderKeyMissing {
        provider: String,
        slots: Vec<String>,
    },
    /// No such side thread on the chat (TS ask/watch 404,
    /// `{"error":"Unknown side conversation"}`).
    #[error("Unknown side conversation")]
    SideThreadNotFound,
    #[error("{0}")]
    Invalid(String),
    #[error("storage: {0}")]
    Store(String),
    #[error("Pi sidecar: {0}")]
    Pi(String),
}

/// Where data lives and how to reach Pi.
#[derive(Clone)]
pub struct AppConfig {
    /// `LH_DATA_DIR` (chats/, settings.json, …).
    pub data_dir: PathBuf,
    /// `LH_AUTH_FILE` (flat `{ENV_VAR: key}` map).
    pub auth_file: PathBuf,
    pub sidecar: SidecarConfig,
    /// Test seam: when set, every turn uses Pi's faux provider with the next
    /// script from this queue instead of the configured model.
    pub faux_scripts: Option<Arc<Mutex<std::collections::VecDeque<FauxScript>>>>,
    /// Test seam (D2): per-job-kind faux script queues for background
    /// sub-agent runs, keyed by kind string (`"research"`, `"pdf"`, …).
    /// A job run pops the front script of its kind's queue first
    /// (mirrors TS's per-kind `researchModelOverride` etc.
    /// test seams, runner.ts:63-66); `None` (production) resolves
    /// engines from settings.
    pub job_faux_scripts: Option<Arc<Mutex<HashMap<String, VecDeque<FauxScript>>>>>,
    /// The compaction master switch (default `true`). Mirrors TS's
    /// `NODE_ENV !== "test"` service skip: production gate/kick are
    /// inert while it is `false`, but an *injected* summarizer still
    /// runs (TS's `process.env.NODE_ENV === "test" && !deps.summarize`
    /// shape in `ensureCompacted`, compaction.ts:312) — the service is
    /// pinned directly with injected summarizers in tests.
    pub enable_compaction: bool,
    /// The extraction master switch for the TURN-SETTLEMENT trigger
    /// (default `true`). Manual `start_extraction` calls ignore it,
    /// exactly as TS's manual route ignores `graph.enabled`
    /// (spec 04 §2.4) — the `NODE_ENV === "test"` trigger skip's Rust
    /// analogue.
    pub enable_extraction: bool,
    /// Test seam: awaited under a `queued` row during extraction
    /// admission (catalog hydration in production). `None` = no
    /// preparation await. See `crate::extraction::PrepareStages`.
    pub prepare_stages: Option<crate::extraction::PrepareStages>,
}

impl std::fmt::Debug for AppConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppConfig")
            .field("data_dir", &self.data_dir)
            .field("auth_file", &self.auth_file)
            .field("sidecar", &self.sidecar)
            .field("faux_scripts", &self.faux_scripts.is_some())
            .field("job_faux_scripts", &self.job_faux_scripts.is_some())
            .field("enable_compaction", &self.enable_compaction)
            .field("enable_extraction", &self.enable_extraction)
            .field("prepare_stages", &self.prepare_stages.is_some())
            .finish()
    }
}

impl AppConfig {
    /// `LH_DATA_DIR` / `LH_AUTH_FILE`, defaulting to the Electron app's
    /// locations so existing users' data is found.
    pub fn from_env() -> Self {
        let paths = lh_store::Paths::from_env();
        Self {
            data_dir: paths.data_dir,
            auth_file: paths.auth_file,
            sidecar: SidecarConfig::discover(),
            faux_scripts: None,
            job_faux_scripts: None,
            enable_compaction: true,
            enable_extraction: true,
            prepare_stages: None,
        }
    }
}

/// Events for UIs. Cheap to clone; a UI re-reads [`App::view`] on most of them.
#[derive(Debug, Clone)]
pub enum AppEvent {
    /// The chat list changed (created, renamed, deleted, updated).
    ChatsChanged,
    TurnStarted {
        chat_id: String,
    },
    /// Partial assistant text while streaming (full text so far, not a delta).
    Streaming {
        chat_id: String,
        text: String,
    },
    /// A message was added or a tool ran; re-read the view.
    Updated {
        chat_id: String,
    },
    /// The turn ended. `error` is set when it failed.
    TurnSettled {
        chat_id: String,
        error: Option<String>,
    },
    /// A compaction summary run started (`running: true`) or ended
    /// (`false`) for a chat. TS: `compaction-changed {chatId, running}`
    /// (src/core/events.ts; emitted by src/server/compaction.ts:248,298).
    CompactionChanged {
        chat_id: String,
        running: bool,
    },
    /// A background job record changed (create/update/delete through
    /// the `lh-server` job wrappers). TS: `jobs-changed {chatId}`,
    /// emitted post-write (`src/server/jobs.ts`, jobs store law,
    /// spec 03 §4.1).
    JobsChanged {
        chat_id: String,
    },
    /// An extraction run for a chat changed phase (`running: true`) or
    /// finished (`false`). TS: `activity-changed` emissions from the
    /// extraction registry (`extraction.ts:1022,1030,1364`).
    ExtractionChanged {
        chat_id: String,
        running: bool,
    },
    /// Side-chat threads or a live side run changed for a chat. TS:
    /// `side-chats-changed {chatId}` (src/core/events.ts; emitted by
    /// the side-chat service on ask/settle/setOpen).
    SideChatsChanged {
        chat_id: String,
    },
}

#[derive(Debug, Clone, Default)]
pub struct SettingsSummary {
    /// `(provider, id, thinking level)` per slot.
    pub strong: Option<(String, String, Option<String>)>,
    pub cheap: Option<(String, String, Option<String>)>,
    pub vision: Option<(String, String, Option<String>)>,
    /// Env var names that have a saved or environment key.
    pub keys_present: Vec<String>,
    /// The runtime dictation engine selection (TS `dictationEngine`,
    /// `app/api/settings/route.ts:30-32`): the saved engine, else
    /// Deepgram when its key is present, else `None`. Never persisted.
    pub dictation_engine: Option<String>,
}

pub(crate) struct ChatRuntime {
    pub running: bool,
    pub streaming: Option<String>,
    pub error: Option<String>,
    pub run_id: Option<String>,
}

pub(crate) struct Inner {
    pub config: AppConfig,
    pub chats: lh_store::ChatStore,
    pub settings: lh_store::SettingsStore,
    pub auth: lh_store::AuthStore,
    pub pi: PiClient,
    pub events: broadcast::Sender<AppEvent>,
    pub runtime: Mutex<HashMap<String, ChatRuntime>>,
    /// Serializes read-modify-write of one chat file.
    pub chat_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Pi catalog rates (from one `models.list` fetch at startup),
    /// `None` until that fetch lands; reads never call the sidecar.
    pub catalog: Arc<Mutex<Option<Arc<PriceCatalog>>>>,
    /// Compaction registry: chat_id → in-flight run entry (TS
    /// `__lhCompaction.inFlight`, compaction.ts:129-135). The mutex is
    /// held only to clone/insert/remove entries — never across awaits.
    pub compactions: Mutex<HashMap<String, Arc<crate::compaction::CompactionEntry>>>,
    /// Compaction summarizer slot. `App::start` wires the production
    /// Pi-backed one here; `set_compaction_summarizer` replaces it
    /// with an injected override (tests). A `None` slot means
    /// compaction runs are safe no-ops (logged) — see
    /// `crate::compaction`.
    pub compaction_summarizer: Mutex<Option<Arc<dyn crate::compaction::Summarize>>>,
    /// Whether the slot holds an explicit override set via
    /// `set_compaction_summarizer`, as opposed to the production
    /// summarizer wired at start. The deps builder attaches the
    /// production summarizer only while `enable_compaction` is on,
    /// but an injected override still runs with the switch off
    /// (the B2 injected-bypass law).
    pub compaction_summarizer_injected: Mutex<bool>,
    /// Background job records (`<data>/jobs/*.json`). All writes go
    /// through the wrappers in `crate::jobs` (which emit
    /// `JobsChanged`) — never bare store calls outside that module.
    pub jobs: lh_store::JobStore,
    /// Live job-run registry: job_id → {run_id, cancellation}. TS:
    /// `__lhJobAborts` (aborts.ts); `isJobLive` reads this map.
    pub job_runs: Mutex<HashMap<String, crate::jobs::JobRunEntry>>,
    /// Wake-pipeline registry (TS `__lhWakePipeline`, jobs.ts:144-149):
    /// steer queues, live agents, pump flags, failed handoffs.
    pub wake: Mutex<crate::jobs::WakeStateInner>,
    /// Wake-turn seam: production is `turn::start_wake_turn`;
    /// `set_wake_runner` injects a scripted runner in tests.
    pub wake_runner: Mutex<Option<Arc<dyn crate::jobs::WakeRunner>>>,
    /// Search-provider slot (D3). `None` + not injected = resolve live
    /// from settings/keys per call (`crate::search::live_search_provider`);
    /// an explicit injection (even `None`) wins — the keyless seam.
    pub search_provider: Mutex<Option<Arc<dyn crate::search::SearchProvider>>>,
    /// Whether the search slot holds an explicit injection via
    /// `set_search_provider` (the compaction injected-flag pattern).
    pub search_provider_injected: Mutex<bool>,
    /// Web-fetch seam slot: `None` = the production reqwest fetcher;
    /// `set_web_fetch` injects a stub in tests.
    pub web_fetch: Mutex<Option<Arc<dyn crate::search::WebFetch>>>,
    /// The graph ledger store (`<data>/graph`). All graph writes go
    /// through `crate::extraction` (the sole graph writer).
    pub graph: lh_store::GraphStore,
    /// The extraction registry: run rows, single-flight claims,
    /// stored errors, the audit gate (TS `__lhExtractionRuns`).
    pub extraction: Arc<crate::extraction::ExtractionRuntime>,
    /// Extraction auditor override slot. `None` = the runtime's
    /// production auditor (the real Pi identity loop); `set_auditor`
    /// replaces it (tests inject blocking doubles to pin the
    /// audit-gate serialization, abort, and deletion-guard laws).
    pub extraction_auditor: Mutex<Option<Arc<dyn crate::extraction::Auditor>>>,
    /// Source organization (`<data>/graph/source-organization.json`):
    /// folders + placements, sharing the graph store (one format
    /// stamp). Written by the notes import door's admission
    /// (`register_imported_source`, TS `sourceDirectory.registerImport`)
    /// and read by `App::source_directory`.
    pub source_organization: lh_store::SourceOrganizationStore,
    /// Demo-verifier slot (V3). `None` = the production
    /// `lh_browser::SystemChromeVerifier`, created once and cached
    /// back into this slot by `demo_verifier_seam` (the TS
    /// `realHeadless` singleton, headless.ts:92-94,677);
    /// `set_demo_verifier` replaces it (tests inject
    /// `lh_browser::fake::FakeVerifier` — the `headlessOverride`
    /// seam, headless.ts:89-90).
    pub demo_verifier: Mutex<Option<Arc<dyn lh_browser::DemoVerifier>>>,
    /// Deepgram grant slot (STT1). `None` = the production
    /// `ReqwestDeepgramGrant`; `set_deepgram_grant` injects a stub in
    /// tests (mirrors the `search_provider` slot above — an Inner
    /// slot, not an `AppConfig` field, so config literals are stable).
    pub deepgram_grant: Mutex<Option<Arc<dyn crate::stt::DeepgramGrant>>>,
    /// Live side-answer registry: (chat_id, thread_id) → run (TS
    /// `__lhSideChatService` runs map, side-chat.ts:64). The mutex is
    /// held across dedupe-check + persist + insert in `ask` (brief
    /// synchronous store IO, no awaits inside).
    pub side_runs: Mutex<HashMap<(String, String), Arc<crate::side_chat::SideRun>>>,
    /// Side answerer slot. `App::start` wires the production
    /// `PiSideAnswerer`; `set_side_answerer` replaces it (tests inject
    /// blocking/immediate doubles — TS's `engineFor` seam).
    pub side_answerer: Mutex<Option<Arc<dyn crate::side_chat::SideAnswerer>>>,
    /// Side-chat stopper slot (DEL2): `Main` session deletion calls it
    /// after the chat record dies (TS `sideChats.stopAll`). `None`
    /// until the side-chat service registers its implementation;
    /// deletion falls back to the synchronous side-run cancellation
    /// while the slot is empty (see `crate::deletion`).
    pub side_stopper: Mutex<Option<Arc<dyn crate::deletion::SideChatStopper>>>,
    /// Plugin host slot (P1b). `App::start` builds the host after the
    /// `Inner` exists and stores it here; the host holds only a weak
    /// `Inner` back-reference, so this is not a reference cycle.
    /// `plugin_host()` creates it lazily if the slot is ever empty.
    pub plugin_host: Mutex<Option<Arc<crate::plugin_host::PluginHost>>>,
}

/// The LearnHarness service. Clone freely.
#[derive(Clone)]
pub struct App {
    pub(crate) inner: Arc<Inner>,
}

impl App {
    /// Open the data directory and start the Pi sidecar.
    pub async fn start(config: AppConfig) -> Result<App, AppError> {
        let chats = lh_store::ChatStore::new(&config.data_dir);
        let settings = lh_store::SettingsStore::new(&config.data_dir);
        let auth = lh_store::AuthStore::new(&config.auth_file);
        let mut sidecar = config.sidecar.clone();
        sidecar.env.extend(auth.env_for_providers());
        let pi = PiClient::spawn(sidecar)
            .await
            .map_err(|e| AppError::Pi(e.to_string()))?;
        let (events, _) = broadcast::channel(1024);
        // Fetch the Pi price catalog once, in the background: the
        // stats path (`view`) is synchronous and must never make a
        // per-request sidecar call. Until it lands (or if it fails),
        // costs price as unpriced (`None` in the view), never wrong.
        let catalog: Arc<Mutex<Option<Arc<PriceCatalog>>>> = Arc::new(Mutex::new(None));
        {
            let slot = catalog.clone();
            let pi = pi.clone();
            tokio::spawn(async move {
                match pi.list_models().await {
                    Ok(models) => {
                        let priced = Arc::new(PriceCatalog::from_models(&models));
                        *slot.lock().unwrap() = Some(priced);
                    }
                    Err(e) => {
                        tracing::warn!("model catalog fetch failed; costs stay unpriced: {e}")
                    }
                }
            });
        }
        // B3 production wiring: the compaction slot carries the
        // Pi-backed summarizer from the start (the seam the deps
        // builder reads). Direct slot initialization — not via
        // `set_compaction_summarizer` — so the slot is NOT marked
        // injected: the production summarizer stays subject to the
        // `enable_compaction` switch, an explicit override does not.
        let production_summarizer: Arc<dyn crate::compaction::Summarize> =
            Arc::new(crate::compaction::PiSummarizer::with_faux_scripts(
                pi.clone(),
                config.faux_scripts.clone(),
            ));
        // Production side answerer (TS `streamSideAnswer` over the
        // sidecar): slot-initialized like the summarizer so an
        // injected override simply replaces it.
        let production_side_answerer: Arc<dyn crate::side_chat::SideAnswerer> = Arc::new(
            crate::side_chat::PiSideAnswerer::new(pi.clone(), config.faux_scripts.clone()),
        );
        let jobs = lh_store::JobStore::new(&config.data_dir);
        let graph = lh_store::GraphStore::new(&config.data_dir);
        let source_organization =
            lh_store::SourceOrganizationStore::with_graph_store(graph.clone());
        // Production layout settler (S4): the real `settleGraphLayout`
        // inside the audit lock, replacing the no-op default.
        let extraction = Arc::new(crate::extraction::ExtractionRuntime::with_settler(
            Arc::new(crate::extraction::GraphLayoutSettler {
                graph: graph.clone(),
            }),
        ));
        let app = App {
            inner: Arc::new(Inner {
                config,
                chats,
                settings,
                auth,
                pi,
                events,
                runtime: Mutex::new(HashMap::new()),
                chat_locks: Mutex::new(HashMap::new()),
                catalog,
                compactions: Mutex::new(HashMap::new()),
                compaction_summarizer: Mutex::new(Some(production_summarizer)),
                compaction_summarizer_injected: Mutex::new(false),
                jobs,
                job_runs: Mutex::new(HashMap::new()),
                wake: Mutex::new(crate::jobs::WakeStateInner::default()),
                wake_runner: Mutex::new(None),
                search_provider: Mutex::new(None),
                search_provider_injected: Mutex::new(false),
                web_fetch: Mutex::new(None),
                graph,
                extraction,
                extraction_auditor: Mutex::new(None),
                source_organization,
                demo_verifier: Mutex::new(None),
                deepgram_grant: Mutex::new(None),
                side_runs: Mutex::new(HashMap::new()),
                side_answerer: Mutex::new(Some(production_side_answerer)),
                side_stopper: Mutex::new(None),
                plugin_host: Mutex::new(None),
            }),
        };
        // Plugin host wiring (P1b): production roots beside the
        // executable + this data dir; no native plugins registered in
        // this build (core plugins land in P3). Lazy `plugin_host()`
        // covers any `App` built without this path.
        let roots =
            crate::plugin_host::HostRoots::for_data_dir(&app.inner.config.data_dir);
        *app.inner.plugin_host.lock().unwrap() = Some(Arc::new(
            crate::plugin_host::PluginHost::new(app.clone(), roots),
        ));
        Ok(app)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<AppEvent> {
        self.inner.events.subscribe()
    }

    pub(crate) fn emit(&self, e: AppEvent) {
        let _ = self.inner.events.send(e);
    }

    pub fn config(&self) -> &AppConfig {
        &self.inner.config
    }

    /// Inject the compaction summarizer (the one-shot summary call),
    /// replacing the production Pi-backed summarizer wired at
    /// `App::start`. Tests inject scripted summarizers; an explicit
    /// injection is honored by the deps builder even with
    /// `enable_compaction` off (marked injected — see the slot
    /// fields). Setting `None` makes compaction runs safe no-ops
    /// (logged) — see `crate::compaction`.
    pub fn set_compaction_summarizer(
        &self,
        summarizer: Option<Arc<dyn crate::compaction::Summarize>>,
    ) {
        *self.inner.compaction_summarizer.lock().unwrap() = summarizer;
        *self.inner.compaction_summarizer_injected.lock().unwrap() = true;
    }

    /// The compaction summarizer currently in the slot, if any
    /// (production by default; an injected override after
    /// `set_compaction_summarizer`).
    pub(crate) fn compaction_summarizer(&self) -> Option<Arc<dyn crate::compaction::Summarize>> {
        self.inner.compaction_summarizer.lock().unwrap().clone()
    }

    /// Whether the slot holds an explicit injection (vs the
    /// production default) — the deps builder's enable-switch seam.
    pub(crate) fn compaction_summarizer_injected(&self) -> bool {
        *self.inner.compaction_summarizer_injected.lock().unwrap()
    }

    /// Inject the search provider (or, with `None`, pin search to
    /// honestly-unavailable). Tests inject stub providers; production
    /// never calls this — the live resolver composes per call. Marked
    /// injected so an explicit `None` means keyless, not "resolve".
    pub fn set_search_provider(&self, provider: Option<Arc<dyn crate::search::SearchProvider>>) {
        *self.inner.search_provider.lock().unwrap() = provider;
        *self.inner.search_provider_injected.lock().unwrap() = true;
    }

    /// The search provider for one tool call: the injected override
    /// when set, else the live settings/keys resolution (fresh).
    /// TS: the runner's `searchProvider` seam (runner.ts:379).
    pub(crate) fn search_provider_seam(&self) -> Option<Arc<dyn crate::search::SearchProvider>> {
        if *self.inner.search_provider_injected.lock().unwrap() {
            self.inner.search_provider.lock().unwrap().clone()
        } else {
            crate::search::live_search_provider(self)
        }
    }

    /// Inject the web-fetch seam (tests stub HTTP here; no network).
    /// `None` restores the production reqwest fetcher.
    pub fn set_web_fetch(&self, fetcher: Option<Arc<dyn crate::search::WebFetch>>) {
        *self.inner.web_fetch.lock().unwrap() = fetcher;
    }

    /// Inject the Deepgram token-grant seam (tests stub the wire call;
    /// no network). `None` restores the production reqwest grant.
    /// Mirrors `set_search_provider`. TS: the token route's `fetch`
    /// (`app/api/stt/token/route.ts:39`).
    pub fn set_deepgram_grant(&self, grant: Option<Arc<dyn crate::stt::DeepgramGrant>>) {
        *self.inner.deepgram_grant.lock().unwrap() = grant;
    }

    /// Mint a short-lived Deepgram dictation token (TS
    /// `GET /api/stt/token`): the real key stays server-side; failures
    /// carry the TS status + exact message in [`crate::stt::SttError`].
    pub async fn mint_deepgram_token(&self) -> Result<String, crate::stt::SttError> {
        let injected = self.inner.deepgram_grant.lock().unwrap().clone();
        match injected {
            Some(grant) => crate::stt::mint_deepgram_token(self, grant.as_ref()).await,
            None => {
                let prod = crate::stt::ReqwestDeepgramGrant::new();
                crate::stt::mint_deepgram_token(self, &prod).await
            }
        }
    }

    /// The runtime dictation engine selection for the settings
    /// summary (TS `dictationEngine`, `app/api/settings/route.ts:30-32`),
    /// including the malformed-record snapshot gate.
    pub fn dictation_engine(&self) -> Option<lh_core::dictation::DictationEngine> {
        crate::stt::dictation_engine(self)
    }

    /// Whether a custom-STT credential is bound to the currently
    /// saved custom transcription URL. TS: `customSttKeyGet`
    /// (`src/server/custom-stt-key.ts:23-27`).
    pub fn custom_stt_key_present(&self) -> bool {
        crate::stt::custom_stt_key_present(self)
    }

    /// Set (`Some(key)`) or clear (`None`) the credential bound to
    /// `base_url`, which must normalize to the saved dictation URL
    /// (else the TS 409). TS: `customSttKeyMutation`
    /// (`src/server/custom-stt-key.ts:29-55`).
    pub fn set_custom_stt_key(
        &self,
        base_url: &str,
        key: Option<&str>,
    ) -> Result<(), crate::stt::SttError> {
        crate::stt::set_custom_stt_key(self, base_url, key)
    }

    /// Replace the dictation settings section from a JSON body:
    /// strict parse, then clear-on-rebind (the previous custom-STT
    /// credential is cleared BEFORE the settings write when the URL
    /// changes; a failed clear aborts the write). TS:
    /// `parseDictationSettingsBody` + the section route's rebind hook
    /// (`src/server/settings-body.ts:480-489`,
    /// `app/api/settings/[section]/route.ts:148-156`).
    pub fn set_dictation_settings(
        &self,
        body: &Value,
    ) -> Result<lh_core::settings::DictationSettings, crate::stt::SttError> {
        crate::stt::set_dictation_settings(self, body)
    }

    /// Inject the extraction auditor, replacing the production Pi
    /// identity loop (`crate::extraction::PiAuditor`). Tests inject
    /// blocking doubles; production never calls this. The runtime's
    /// own auditor stays the fallback when the slot is empty — TS's
    /// direct `auditor` engine seam (extraction.ts:818).
    pub fn set_auditor(&self, auditor: Arc<dyn crate::extraction::Auditor>) {
        *self.inner.extraction_auditor.lock().unwrap() = Some(auditor);
    }

    /// Inject the demo verifier, replacing the production
    /// system-Chrome verifier. Tests inject `FakeVerifier` doubles;
    /// production never calls this. Mirrors `set_auditor`. TS:
    /// `headlessOverride` (headless.ts:89-90).
    pub fn set_demo_verifier(&self, verifier: Arc<dyn lh_browser::DemoVerifier>) {
        *self.inner.demo_verifier.lock().unwrap() = Some(verifier);
    }

    /// The demo verifier for one builder run: the injected override
    /// when set, else the production system-Chrome verifier — created
    /// once and cached back into the slot, because the verifier owns
    /// a persistent serialized browser session (TS `realHeadless` /
    /// `getHeadless`, headless.ts:92-94,677). TS: `getHeadless()`.
    pub(crate) fn demo_verifier_seam(&self) -> Arc<dyn lh_browser::DemoVerifier> {
        let mut slot = self.inner.demo_verifier.lock().unwrap();
        if let Some(verifier) = slot.as_ref() {
            return verifier.clone();
        }
        let created: Arc<dyn lh_browser::DemoVerifier> =
            Arc::new(lh_browser::SystemChromeVerifier::new());
        *slot = Some(created.clone());
        created
    }

    /// The web-fetch seam for one tool call (production reqwest by
    /// default). TS: `safeFetch` (web.ts:84) behind its test override.
    pub(crate) fn web_fetch_seam(&self) -> Arc<dyn crate::search::WebFetch> {
        self.inner
            .web_fetch
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| Arc::new(crate::search::ReqwestWebFetch::new()))
    }

    /// Inject the side answerer (the tool-less side call), replacing
    /// the production `PiSideAnswerer` wired at `App::start`. Tests
    /// inject immediate/blocking doubles; production never calls this.
    /// TS: the `engineFor` seam (side-chat.ts:32-37).
    pub fn set_side_answerer(&self, answerer: Arc<dyn crate::side_chat::SideAnswerer>) {
        *self.inner.side_answerer.lock().unwrap() = Some(answerer);
    }

    /// Register the side-chat stopper invoked by session deletion once
    /// the chat record is gone (TS `sideChats.stopAll`,
    /// `chats.ts:187`). Mirrors `set_auditor`; production wiring (the
    /// side-chat service's own stop-all) lands with that service —
    /// until then deletion uses the synchronous cancellation fallback.
    pub fn set_side_stopper(&self, stopper: Arc<dyn crate::deletion::SideChatStopper>) {
        *self.inner.side_stopper.lock().unwrap() = Some(stopper);
    }

    /// The side answerer for one ask: the injected override when set,
    /// else the production Pi-backed one from the slot.
    pub(crate) fn side_answerer_seam(&self) -> Arc<dyn crate::side_chat::SideAnswerer> {
        self.inner
            .side_answerer
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| {
                Arc::new(crate::side_chat::PiSideAnswerer::new(
                    self.inner.pi.clone(),
                    self.inner.config.faux_scripts.clone(),
                ))
            })
    }

    /// Side threads + live-streaming texts by thread id (TS service
    /// `list`, side-chat.ts:67-76).
    pub fn list_side_chats(
        &self,
        chat_id: &str,
    ) -> Result<(Vec<SideChatThread>, HashMap<String, String>), AppError> {
        crate::side_chat::list_side_chats(self, chat_id)
    }

    /// Ask (or retry) a side question and attach to the run (TS
    /// service `ask`). Awaits any in-flight compaction first.
    pub async fn ask_side_chat(
        &self,
        chat_id: &str,
        input: lh_core::side_chat::SideAskInput,
    ) -> Result<crate::side_chat::SideAskAttach, AppError> {
        crate::side_chat::ask_side_chat(self, chat_id, input).await
    }

    /// Attach to a thread's live run, or report it finished (TS
    /// service `watch`).
    pub fn attach_side_chat(
        &self,
        chat_id: &str,
        thread_id: &str,
    ) -> Result<crate::side_chat::SideAskAttach, AppError> {
        crate::side_chat::attach_side_chat(self, chat_id, thread_id)
    }

    /// Persist a thread's open/closed state (TS service `setOpen`).
    pub fn set_side_open(
        &self,
        chat_id: &str,
        thread_id: &str,
        open: bool,
    ) -> Result<SideChatThread, AppError> {
        crate::side_chat::set_side_open(self, chat_id, thread_id, open)
    }

    /// Stop one live side answer (partial text is kept, `stopped`).
    /// Returns whether a run was live (TS service `stop`).
    pub async fn stop_side_chat(&self, chat_id: &str, thread_id: &str) -> bool {
        crate::side_chat::stop_side_chat(self, chat_id, thread_id).await
    }

    /// Stop every live side answer for a chat (TS service `stopAll`).
    pub async fn stop_all_side_chats(&self, chat_id: &str) {
        crate::side_chat::stop_all_side_chats(self, chat_id).await;
    }

    /// Await a thread's live run settling (no-op when none is live).
    pub async fn side_chat_settled(&self, chat_id: &str, thread_id: &str) {
        crate::side_chat::side_chat_settled(self, chat_id, thread_id).await;
    }

    /// Newest first.
    pub fn list_chats(&self) -> Result<Vec<ChatSummary>, AppError> {
        let records = self
            .inner
            .chats
            .list()
            .map_err(|e| AppError::Store(e.to_string()))?;
        Ok(records
            .iter()
            .map(|r| {
                let practice = r.kind() == lh_core::chat::ChatKind::Practice;
                ChatSummary {
                    id: r.id().to_string(),
                    title: r.title().to_string(),
                    updated_at: r.updated_at().to_string(),
                    practice,
                    pending_question: crate::project::has_pending_question(r.messages()),
                    pending_problem: practice && crate::project::has_pending_problem(r.messages()),
                    busy: self.is_running(r.id()),
                }
            })
            .collect())
    }

    pub fn load_chat(&self, chat_id: &str) -> Result<ChatRecord, AppError> {
        self.inner
            .chats
            .load(chat_id)
            .map_err(|e| AppError::Store(e.to_string()))?
            .ok_or(AppError::NotFound)
    }

    pub fn view(&self, chat_id: &str) -> Result<SessionView, AppError> {
        let record = self.load_chat(chat_id)?;
        let catalog = self.price_catalog();
        let rt = self.inner.runtime.lock().unwrap();
        let state = rt.get(chat_id);
        Ok(crate::project::project_view(
            &record,
            &catalog,
            state.map(|s| s.running).unwrap_or(false),
            state.and_then(|s| s.streaming.clone()),
            state.and_then(|s| s.error.clone()),
        ))
    }

    /// The cached Pi price catalog (empty until the startup fetch
    /// lands). Reading it never calls the sidecar.
    pub(crate) fn price_catalog(&self) -> Arc<PriceCatalog> {
        self.inner
            .catalog
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| Arc::new(PriceCatalog::empty()))
    }

    pub fn is_running(&self, chat_id: &str) -> bool {
        self.inner
            .runtime
            .lock()
            .unwrap()
            .get(chat_id)
            .map(|s| s.running)
            .unwrap_or(false)
    }

    /// Delete a session with an explicit graph mode (primary surface).
    /// Gates (running turn/jobs) refuse as outcome values, the chat's
    /// extraction is aborted and wound down, then the ledgers purge
    /// under the audit gate and the chat record dies last.
    /// parity: `deleteChatSession` (`src/server/chats.ts:105-133`) —
    /// spec 04 §2.15. The HTTP mode validation stays route-side (TS
    /// requires the mode; there is no default at the route).
    pub async fn delete_chat_session(
        &self,
        chat_id: &str,
        mode: crate::deletion::ChatDeleteMode,
    ) -> Result<crate::deletion::ChatDeleteOutcome, AppError> {
        crate::deletion::delete_chat_session(self, chat_id, mode).await
    }

    /// Legacy synchronous delete (preserve-graph): kept for the
    /// pre-DEL2 sync callers (the `lh-app` runtime bridge, in-crate
    /// tests). Refused `Busy` while a turn computes, a job computes,
    /// or extraction is winding down (aborted, retryable — a sync
    /// caller cannot wait the wind-down out; use
    /// [`Self::delete_chat_session`] for the full choreography).
    /// `NotFound` for an unknown chat, as before.
    pub fn delete_chat(&self, chat_id: &str) -> Result<(), AppError> {
        crate::deletion::delete_chat_legacy(self, chat_id)
    }

    /// Rename a session's title on disk (TS `PUT /api/chats/:id {title}`).
    pub async fn rename_chat(&self, chat_id: &str, title: &str) -> Result<(), AppError> {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return Err(AppError::Invalid("title cannot be empty".into()));
        }
        // updatedAt is deliberately not bumped: a rename must not reorder the
        // sidebar (TS `app/api/chats/[id]/route.ts` PUT).
        let lock = self.chat_lock(chat_id);
        let _g = lock.lock().await;
        let mut record = self.load_chat(chat_id)?;
        record
            .0
            .insert("title".to_string(), Value::String(trimmed.to_string()));
        self.inner
            .chats
            .save(&record)
            .map_err(|e| AppError::Store(e.to_string()))?;
        self.emit(AppEvent::ChatsChanged);
        self.emit(AppEvent::Updated {
            chat_id: chat_id.to_string(),
        });
        Ok(())
    }

    /// Update a session's bound model / thinking level (TS `PUT /api/chats/:id/settings`:
    /// replace-whole, so a cleared level never comes back). The level is not
    /// clamped here; the sidecar clamps it to the model at run time.
    pub async fn set_chat_model(
        &self,
        chat_id: &str,
        provider: &str,
        id: &str,
        thinking_level: Option<&str>,
    ) -> Result<(), AppError> {
        let lock = self.chat_lock(chat_id);
        let _g = lock.lock().await;
        let mut record = self.load_chat(chat_id)?;
        let mut obj = serde_json::Map::new();
        obj.insert(
            "model".to_string(),
            serde_json::json!({ "provider": provider, "id": id }),
        );
        if let Some(level) = thinking_level {
            obj.insert(
                "thinkingLevel".to_string(),
                Value::String(level.to_string()),
            );
        }
        record.0.insert("settings".to_string(), Value::Object(obj));
        self.inner
            .chats
            .save(&record)
            .map_err(|e| AppError::Store(e.to_string()))?;
        self.emit(AppEvent::Updated {
            chat_id: chat_id.to_string(),
        });
        Ok(())
    }

    /// Create a session and start its first turn with `first_message`.
    /// Returns the new chat id immediately; the turn runs in the background.
    pub async fn create_chat(
        &self,
        practice: bool,
        first_message: String,
    ) -> Result<String, AppError> {
        crate::turn::create_chat(self, practice, first_message).await
    }

    /// Send learner text and start a turn.
    pub async fn send_message(&self, chat_id: &str, text: String) -> Result<(), AppError> {
        crate::turn::send_message(self, chat_id, text).await
    }

    /// Send learner text with explicit byte images and start a turn.
    /// Admission validates/sniffs/resizes the images against the
    /// conversation model before anything is appended (TS
    /// `prepareSubmissionImages`, spec 03 §1.3 step 10); a refusal
    /// keeps the input and appends nothing. Internal-API split (the
    /// `send_message` text-only form delegates here with no images) —
    /// the unified input-event parsing belongs to a future lh-http.
    pub async fn send_message_with_images(
        &self,
        chat_id: &str,
        text: String,
        images: Vec<lh_core::submission_images::ImageContent>,
    ) -> Result<(), AppError> {
        crate::turn::send_message_with_images(self, chat_id, text, images).await
    }

    /// Answer a pending question; when no other question is pending, the turn continues.
    pub async fn answer_question(
        &self,
        chat_id: &str,
        tool_call_id: &str,
        answer: QuestionAnswer,
    ) -> Result<(), AppError> {
        crate::turn::answer_question(self, chat_id, tool_call_id, answer).await
    }

    /// Answer a pending question with explicit answer/thinking/
    /// reading-thinking image channels (prepared at admission; the
    /// saved toolResult carries labelled channel blocks — TS
    /// `nativeAnswerContent`). `answer_question` delegates here with
    /// empty channels.
    pub async fn answer_question_with_images(
        &self,
        chat_id: &str,
        tool_call_id: &str,
        answer: QuestionAnswer,
        images: lh_core::submission_images::SubmissionImageChannels,
    ) -> Result<(), AppError> {
        crate::turn::answer_question_with_images(self, chat_id, tool_call_id, answer, images).await
    }

    /// Re-run after a failed turn.
    pub async fn retry(&self, chat_id: &str) -> Result<(), AppError> {
        crate::turn::retry(self, chat_id).await
    }

    /// Stop the running turn (partial output is kept).
    pub async fn abort(&self, chat_id: &str) -> Result<(), AppError> {
        let run_id = self
            .inner
            .runtime
            .lock()
            .unwrap()
            .get(chat_id)
            .and_then(|s| s.run_id.clone());
        if let Some(run_id) = run_id {
            self.inner
                .pi
                .abort(&run_id)
                .await
                .map_err(|e| AppError::Pi(e.to_string()))?;
        }
        Ok(())
    }

    /// The Pi model catalog with key presence. The custom provider is
    /// synced to its current ready state first (TS `piModels()` sync on
    /// every catalog access, `agent/models.ts:123`): ready → installed,
    /// otherwise deleted sidecar-side.
    pub async fn models(&self) -> Result<Vec<ModelInfo>, AppError> {
        self.sync_custom_key_env().await;
        let custom = crate::turn::custom_provider_spec(self);
        self.inner
            .pi
            .list_models_for(None, custom, true)
            .await
            .map_err(|e| AppError::Pi(e.to_string()))
    }

    /// Reflect the effective custom key (`CUSTOM_OPENAI_API_KEY`, env-wins
    /// unless `LH_IGNORE_ENV_KEYS=1`, else the bound file key) into the
    /// sidecar's environment — the env.set fill-gap mirror TS's
    /// `persistCustomAuth` performs (`server/custom-provider-auth.ts:36-43`).
    /// The key value travels only to the long-lived sidecar process env,
    /// never on the run/catalog params. Best-effort: a dead sidecar fails
    /// the real call next anyway.
    pub(crate) async fn sync_custom_key_env(&self) {
        let key = crate::turn::custom_effective_key(self);
        let _ = self
            .inner
            .pi
            .set_env(&[(
                lh_store::auth_keys::CUSTOM_PROVIDER_ENV_VAR.to_string(),
                key,
            )])
            .await;
    }

    /// The active theme (built-in or `<data>/themes/<id>.json`) with the
    /// settings overrides applied, plus typography settings.
    pub fn appearance(&self) -> crate::Appearance {
        let s = self.inner.settings.load().unwrap_or_default();
        let customs = lh_store::ThemeStore::new(&self.inner.config.data_dir).list();
        crate::Appearance::resolve(s.0.get("appearance"), &customs)
    }

    pub fn settings_summary(&self) -> SettingsSummary {
        let s = self.inner.settings.load().unwrap_or_default();
        let slot = |name: &str| {
            s.model_slot(name)
                .map(|m| (m.provider, m.id, m.thinking_level))
        };
        SettingsSummary {
            strong: slot("strong"),
            cheap: slot("cheap"),
            vision: slot("vision"),
            keys_present: self.inner.auth.present_keys(),
            dictation_engine: self.dictation_engine().map(|e| e.id().to_string()),
        }
    }

    /// Set a model slot (`"strong"`, `"cheap"`, `"vision"`).
    pub fn set_model_slot(
        &self,
        slot: &str,
        provider: &str,
        id: &str,
        thinking_level: Option<&str>,
    ) -> Result<(), AppError> {
        let mut s = self
            .inner
            .settings
            .load()
            .map_err(|e| AppError::Store(e.to_string()))?;
        s.set_model_slot(slot, provider, id, thinking_level);
        self.inner
            .settings
            .save(&s)
            .map_err(|e| AppError::Store(e.to_string()))
    }

    /// Save (or with `None`, remove) a provider key, e.g. `("OPENROUTER_API_KEY", Some(..))`,
    /// and pass it to the sidecar.
    pub async fn set_api_key(&self, env_var: &str, value: Option<String>) -> Result<(), AppError> {
        // TS `saveKey`: trim; empty means delete.
        let value = value
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        self.inner
            .auth
            .set(env_var, value.clone())
            .map_err(|e| AppError::Store(e.to_string()))?;
        // A real environment variable wins over the file: saving or deleting never touches it.
        if std::env::var_os(env_var).is_some_and(|v| !v.is_empty()) {
            return Ok(());
        }
        self.inner
            .pi
            .set_env(&[(env_var.to_string(), value)])
            .await
            .map_err(|e| AppError::Pi(e.to_string()))
    }

    pub(crate) fn chat_lock(&self, chat_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.inner
            .chat_locks
            .lock()
            .unwrap()
            .entry(chat_id.to_string())
            .or_default()
            .clone()
    }

    /// Raw record access for the CLI and tests.
    pub fn raw_record(&self, chat_id: &str) -> Result<Value, AppError> {
        Ok(Value::Object(self.load_chat(chat_id)?.0))
    }
}

// ─── notes import + source directory (F2d) ──────────────────────────────────

impl App {
    /// Import notes files through the extraction pipeline: per file,
    /// validate + decode/convert, then claim → prepare → readiness →
    /// register placement → upsert source → chunked extract/audit/
    /// merge. One file's refusal or failure never blocks the others;
    /// results are per-file (`ImportFileResult`, mirroring the TS
    /// route's wire shape). An empty batch is the one whole-request
    /// refusal (`"no files"`).
    /// parity: app/api/graph/import/route.ts (per-file outcomes) +
    /// extraction.ts:1634-1673 (`importNotes`), spec 04 §2.11/§2.16.
    /// `graph.enabled` does not gate imports (TS law).
    pub async fn import_notes(
        &self,
        files: Vec<crate::extraction::ImportedFile>,
    ) -> Result<Vec<crate::extraction::ImportFileResult>, crate::extraction::NotesImportError> {
        crate::extraction::import_notes_batch(self, files).await
    }

    /// Import ONE already-decoded notes text (the TS
    /// `extraction.importNotes({filePath, text})` door): busy,
    /// readiness, placement registration, and source upsert happen
    /// under the per-source claim, in TS order. Returns the merged
    /// stats or the typed `NotesImportError` (busy/aborted/partial/
    /// failed carries the partial merge stats; readiness refusals
    /// pass through as `Admission`).
    pub async fn import_notes_text(
        &self,
        file_path: &str,
        text: &str,
    ) -> Result<lh_core::graph::EmissionStats, crate::extraction::NotesImportError> {
        crate::extraction::import_notes_text(self, file_path, text).await
    }

    /// The source directory: organization folders/placements plus
    /// every source entry (chats with live titles, notes files with
    /// placement-or-file labels, and `missing` ghosts for graph
    /// provenance whose chat record is gone).
    /// parity: src/server/source-organization.ts:15-28 (`read()`),
    /// spec 04 §2.17. The `change()` half is deferred: organization
    /// actions are store-level (`SourceOrganizationStore`), chat
    /// renames go through `rename_chat`.
    pub fn source_directory(
        &self,
    ) -> Result<lh_store::source_organization::SourceDirectory, String> {
        crate::extraction::source_directory(self)
    }
}

// ─── graph read model (F3) ──────────────────────────────────────────────────

impl App {
    /// The home graph view payload (`GET /api/graph`): propositions plus
    /// derived implication nodes, edges, stored chains, session/file
    /// provenance, birth-session clusters, and resting positions when
    /// present. Fresh store reads on every call (no caching).
    /// parity: `graphView`/`graphSnapshot`
    /// (`src/server/graph.ts:22-26`, `src/core/graph.ts:510-607`) — spec 04 §2.14.
    pub fn graph_view(&self) -> Result<Value, AppError> {
        crate::graph_read::graph_view(self)
    }

    /// The graph pipeline cost pill (`GET /api/graph/costs`): extraction
    /// stage totals plus recent runs, folded read-time from the chat and
    /// notes extraction logs against the startup catalog.
    /// parity: `graphCosts` (`src/server/graph.ts:34-48`) +
    /// `graphCostSummary` (`src/core/cost-summary.ts:124-192`).
    pub fn graph_costs(&self) -> Value {
        crate::graph_read::graph_costs(self)
    }

    /// [`Self::graph_costs`] priced against an explicit catalog (test
    /// seam; production reads the startup catalog).
    pub fn graph_costs_with_catalog(&self, catalog: &crate::pricing::PriceCatalog) -> Value {
        crate::graph_read::graph_costs_with_catalog(self, catalog)
    }

    /// In-flight extraction runs, oldest first (`GET /api/graph/status`):
    /// `{runs: [{id, chatId, title, phase, startedAt, usage}]}`.
    /// parity: `app/api/graph/status/route.ts:14-35` — spec 04 §2.12.
    pub fn graph_status(&self) -> Value {
        crate::graph_read::graph_status(self)
    }

    /// The graph version stamp: max mtime (ms) across the ledgers and
    /// positions. parity: `graphRevision` (`src/server/graph.ts:57-73`).
    pub fn graph_revision(&self) -> f64 {
        crate::graph_read::graph_revision(self)
    }
}

// ─── dictation transcription (STT2) ─────────────────────────────────────────

impl App {
    /// Batch-transcribe one recording's PCM (TS `batchTranscriptionPost`,
    /// `src/server/batch-stt.ts:132-194`): `engine_id` is the route engine,
    /// `config_snapshot` the recording-time settings header value (strictly
    /// validated, then stale-checked against live settings), `pcm` the
    /// s16le mono bytes the capture buffered. Errors carry the TS status +
    /// exact message in [`crate::stt::SttError`]. Production deps: reqwest
    /// upload; on-device Parakeet stays honestly unavailable until STT4
    /// (tests inject via `crate::stt::transcribe_batch` + `BatchDeps`).
    pub async fn transcribe_batch(
        &self,
        engine_id: &str,
        config_snapshot: &Value,
        pcm: Vec<u8>,
    ) -> Result<String, crate::stt::SttError> {
        crate::stt::transcribe_batch_app(
            self,
            engine_id,
            config_snapshot,
            pcm,
            &crate::stt::BatchDeps::production(),
        )
        .await
    }

    /// Open a Deepgram streaming session for the saved dictation language
    /// (TS `startDictationSession` deepgram arm,
    /// `components/dictation-engines.ts:200-205`, server-hosted): the warm
    /// token mint kicks off now; the socket connects when the recorder
    /// captures audio and calls `start()` on the handle.
    pub fn start_deepgram_session(
        &self,
    ) -> Result<crate::stt::DeepgramSessionHandle, crate::stt::SttError> {
        crate::stt::start_deepgram_session(self)
    }
}

// ─── HTTP P0 surface (H1: lh-http prerequisites) ────────────────────────────

/// A freshly created session's identity. TS: `POST /api/chats` returns
/// `{id, title}` (`app/api/chats/route.ts:70`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedChat {
    pub id: String,
    pub title: String,
}

/// A `{provider, id}` model pin. TS: `ChatSettings.model`
/// (`src/core/contracts/chat.ts`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRef {
    pub provider: String,
    pub id: String,
}

/// The outcome of [`App::replace_chat_settings`]: the stored settings on
/// success, or the catalog gate's refusal (TS `validateChatSettings`,
/// `src/server/model-catalog.ts:263-281` — `supported` rides along for the
/// route envelope and stays empty today, exactly as TS's verdict never
/// sets it).
#[derive(Debug, Clone, PartialEq)]
pub enum ChatSettingsOutcome {
    /// The settings object now stored on the record (level-clamped).
    Ok(Value),
    /// The provider is not in the catalog's provider set.
    UnknownProvider {
        error: String,
        supported: Vec<String>,
    },
    /// The provider is known but the model id is not in its catalog.
    UnknownModel {
        error: String,
        supported: Vec<String>,
    },
}

/// TS `FILE_ACCESS_ERROR` (`src/store/settings.ts:32`).
const FILE_ACCESS_ERROR: &str = "File-access configuration cannot be read reliably. Learner-file access is blocked. Repair File access in Settings → Agent → Tools.";

/// TS `isFileAccessFolder` (`src/core/file-access.ts:10-12`).
fn is_file_access_folder(folder: &str) -> bool {
    let b = folder.as_bytes();
    let drive = b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && matches!(b[2], b'\\' | b'/');
    !folder.contains('\0')
        && (folder == "~"
            || folder.starts_with("~/")
            || folder.starts_with('/')
            || folder.starts_with("\\\\")
            || drive)
}

/// TS `parseFileAccessSettings` strictness plus the server-filesystem
/// absolute-path law (`src/store/settings.ts:45`).
fn file_access_policy_readable(value: &Value) -> bool {
    let Some(map) = value.as_object() else {
        return false;
    };
    if map.keys().any(|k| k != "restricted" && k != "folders") {
        return false;
    }
    if let Some(restricted) = map.get("restricted") {
        if !restricted.is_boolean() {
            return false;
        }
    }
    if let Some(folders) = map.get("folders") {
        let Some(list) = folders.as_array() else {
            return false;
        };
        for entry in list {
            let Some(folder) = entry.as_str().map(str::trim) else {
                return false;
            };
            if !is_file_access_folder(folder) {
                return false;
            }
            if !(folder == "~"
                || folder.starts_with("~/")
                || std::path::Path::new(folder).is_absolute())
            {
                return false;
            }
        }
    }
    true
}

/// TS `chainsForSelection` + `formatChainLine`
/// (`src/core/chains.ts:34-93`): stored chains whose conclusion and every
/// premise are picked, singletons for the rest, sorted by chain id;
/// each formatted as premise NAMES → conclusion name.
fn graph_context_chain_lines(
    picked_ids: &[String],
    nodes: &[lh_core::graph::GraphNode],
    chains: &[lh_core::graph::GraphChain],
) -> Vec<String> {
    let names: HashMap<String, String> = nodes
        .iter()
        .map(|n| (n.id.clone(), n.name.clone()))
        .collect();
    let selected: std::collections::HashSet<&str> =
        picked_ids.iter().map(String::as_str).collect();
    let mut chained: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut included: Vec<(String, Vec<String>, String)> = Vec::new();
    for chain in chains {
        if !selected.contains(chain.conclusion.as_str()) {
            continue;
        }
        if !chain.premises.iter().all(|p| selected.contains(p.as_str())) {
            continue;
        }
        let mut premises = chain.premises.clone();
        premises.sort();
        chained.insert(chain.conclusion.as_str());
        for premise in &chain.premises {
            chained.insert(premise.as_str());
        }
        included.push((chain.id.clone(), premises, chain.conclusion.clone()));
    }
    for id in picked_ids {
        if !chained.contains(id.as_str()) {
            included.push((id.clone(), Vec::new(), id.clone()));
        }
    }
    included.sort_by(|a, b| a.0.cmp(&b.0));
    included
        .iter()
        .map(|(_, premises, conclusion)| {
            lh_core::graph::format_chain_line(premises, conclusion, &names)
        })
        .collect()
}

/// Pi `clampThinkingLevel` (`pi-ai` models): the requested level when
/// supported, else the next supported level at or above it, else the
/// nearest below; an unknown level takes the first supported. An empty
/// supported list (model not in the catalog) rides unchecked.
fn clamp_thinking_level(level: &str, supported: &[String]) -> String {
    if supported.iter().any(|s| s == level) {
        return level.to_string();
    }
    if supported.is_empty() {
        return level.to_string();
    }
    const ORDER: [&str; 7] = [
        "off", "minimal", "low", "medium", "high", "xhigh", "max",
    ];
    let Some(idx) = ORDER.iter().position(|l| *l == level) else {
        return supported[0].clone();
    };
    for candidate in ORDER.iter().skip(idx) {
        if supported.iter().any(|s| s == candidate) {
            return (*candidate).to_string();
        }
    }
    for candidate in ORDER.iter().take(idx).rev() {
        if supported.iter().any(|s| s == candidate) {
            return (*candidate).to_string();
        }
    }
    supported[0].clone()
}

impl App {
    /// Create a session record only — no turn (TS `POST /api/chats`,
    /// `app/api/chats/route.ts:22-71`): the title is
    /// `titleFromPrompt(title ?? "Untitled session")`, a practice kind is
    /// stamped when asked, the strong slot's model+level are stamped
    /// verbatim when configured (the birth default; none configured → no
    /// stamp and the turn gate refuses later), and picked graph
    /// propositions (≤64 ids) ride a `graph-context` marker message
    /// before any learner message. Emits `ChatsChanged` like the store's
    /// `createChat`.
    ///
    /// DEV-H1: `graph_context` carries proposition IDS only (the route
    /// has already applied TS's pick filter). Existing nodes contribute
    /// their graph name/statement; a pick whose node has since died
    /// records its id as its own name with an empty statement — the
    /// client-seen text TS would carry cannot be recovered from ids.
    pub fn create_session(
        &self,
        title: Option<String>,
        kind: Option<lh_core::chat::ChatKind>,
        graph_context: Option<Vec<String>>,
    ) -> Result<CreatedChat, AppError> {
        let title_in = title.unwrap_or_default();
        let prompt = if title_in.is_empty() {
            "Untitled session"
        } else {
            title_in.as_str()
        };
        let titled = lh_core::title::title_from_prompt(prompt);
        let title = if titled.trim().is_empty() {
            "Untitled session".to_string()
        } else {
            titled
        };
        let id = lh_core::ids::new_id("chat");
        let mut record = ChatRecord::new(id.clone(), title.clone(), lh_core::ids::now_iso());
        if kind == Some(lh_core::chat::ChatKind::Practice) {
            record.0.insert("kind".into(), Value::String("practice".into()));
        }
        // Strong-slot stamp (route :36-42): verbatim provider/id + level.
        // The version key is placed before `settings` to mirror the TS
        // disk order (createChat's write stamps `version`, the settings
        // save appends after it).
        let settings = self.inner.settings.load().unwrap_or_default();
        if let Some(slot) = settings.model_slot("strong") {
            record
                .0
                .entry("version".to_string())
                .or_insert_with(|| Value::from(lh_core::chat::CURRENT_CHAT_VERSION));
            let mut model = serde_json::Map::new();
            model.insert("provider".into(), Value::String(slot.provider));
            model.insert("id".into(), Value::String(slot.id));
            let mut obj = serde_json::Map::new();
            obj.insert("model".into(), Value::Object(model));
            if let Some(level) = slot.thinking_level {
                obj.insert("thinkingLevel".into(), Value::String(level));
            }
            record.0.insert("settings".into(), Value::Object(obj));
        }
        let pick_ids: Vec<String> = graph_context
            .unwrap_or_default()
            .into_iter()
            .take(64)
            .collect();
        if !pick_ids.is_empty() {
            let nodes = self
                .inner
                .graph
                .read_nodes()
                .map_err(|e| AppError::Store(e.to_string()))?;
            let chains = self
                .inner
                .graph
                .read_chains()
                .map_err(|e| AppError::Store(e.to_string()))?;
            let by_id: HashMap<&str, &lh_core::graph::GraphNode> =
                nodes.iter().map(|n| (n.id.as_str(), n)).collect();
            let picked_nodes: Vec<lh_core::graph::GraphNode> = pick_ids
                .iter()
                .filter_map(|id| by_id.get(id.as_str()).map(|n| (*n).clone()))
                .collect();
            let chain_lines = graph_context_chain_lines(
                &picked_nodes.iter().map(|n| n.id.clone()).collect::<Vec<_>>(),
                &nodes,
                &chains,
            );
            let mut lines: Vec<String> = vec![
                "[Session context] — picked from the learner's knowledge map when starting this session:".to_string(),
                String::new(),
                "Propositions (id — name: statement; the problem tool's target field uses these ids):".to_string(),
            ];
            let mut picks = Vec::with_capacity(pick_ids.len());
            for pick_id in &pick_ids {
                let (name, statement) = match by_id.get(pick_id.as_str()) {
                    Some(node) => (node.name.clone(), node.statement.clone()),
                    None => (pick_id.clone(), String::new()),
                };
                lines.push(format!("- [{pick_id}] {name}: {statement}"));
                let mut pick = serde_json::Map::new();
                pick.insert("id".into(), Value::String(pick_id.clone()));
                pick.insert("name".into(), Value::String(name));
                pick.insert("statement".into(), Value::String(statement));
                picks.push(Value::Object(pick));
            }
            if !chain_lines.is_empty() {
                lines.push(String::new());
                lines.push("Reasoning chains among them (premises → conclusion):".to_string());
                for line in &chain_lines {
                    lines.push(format!("- {line}"));
                }
            }
            let mut details = serde_json::Map::new();
            details.insert(
                "propositions".into(),
                Value::Array(picks),
            );
            details.insert(
                "chains".into(),
                Value::Array(
                    chain_lines.into_iter().map(Value::String).collect(),
                ),
            );
            let mut marker = serde_json::Map::new();
            marker.insert("id".into(), Value::String(lh_core::ids::new_id("msg")));
            marker.insert("role".into(), Value::String("custom".into()));
            marker.insert(
                "customType".into(),
                Value::String("graph-context".into()),
            );
            marker.insert("content".into(), Value::String(lines.join("\n")));
            marker.insert("display".into(), Value::Bool(true));
            marker.insert("details".into(), Value::Object(details));
            marker.insert(
                "timestamp".into(),
                Value::from(lh_core::ids::now_ms()),
            );
            record.messages_mut().push(Value::Object(marker));
            // TS `saveMessages` bumps updatedAt (store/chats.ts:138).
            record.touch(lh_core::ids::now_iso());
        }
        self.inner
            .chats
            .save(&record)
            .map_err(|e| AppError::Store(e.to_string()))?;
        self.emit(AppEvent::ChatsChanged);
        Ok(CreatedChat { id, title })
    }

    /// The raw (sanitized) settings record, `None` on first boot or an
    /// unreadable/corrupt/non-object file. TS: `readSettings`
    /// (`src/store/settings.ts:126-128`) — `null` first boot, never a
    /// fabricated default object.
    pub fn settings_record(&self) -> Option<Value> {
        let path = self.inner.config.data_dir.join("settings.json");
        let bytes = std::fs::read(&path).ok()?;
        let parsed = lh_store::parse_ts_json(&String::from_utf8_lossy(&bytes)).ok()?;
        if !parsed.is_object() {
            return None;
        }
        let settings = self.inner.settings.load().ok()?;
        Some(Value::Object(settings.0))
    }

    /// The file-access configuration error for the settings surface
    /// (`Some` only when the stored policy cannot be read reliably).
    /// TS: `fileAccessConfigurationError`
    /// (`src/server/file-access.ts:24-27`) over `readFileAccessSettings`
    /// (`src/store/settings.ts:73-83`). DEV-H1: a dangling-symlink
    /// settings path reads as absent here; TS's ancestor-walk
    /// (`settingsAreAbsent`) distinguishes that edge.
    pub fn file_access_error(&self) -> Option<String> {
        let path = self.inner.config.data_dir.join("settings.json");
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(_) => return Some(FILE_ACCESS_ERROR.to_string()),
        };
        let parsed = match lh_store::parse_ts_json(&String::from_utf8_lossy(&bytes)) {
            Ok(value) => value,
            Err(_) => return Some(FILE_ACCESS_ERROR.to_string()),
        };
        let Some(record) = parsed.as_object() else {
            return Some(FILE_ACCESS_ERROR.to_string());
        };
        let Some(agent) = record.get("agent") else {
            return None;
        };
        let Some(agent) = agent.as_object() else {
            return Some(FILE_ACCESS_ERROR.to_string());
        };
        let Some(policy) = agent.get("fileAccess") else {
            return None;
        };
        if file_access_policy_readable(policy) {
            None
        } else {
            Some(FILE_ACCESS_ERROR.to_string())
        }
    }

    /// Read-time session pricing over the record's `turns` log. TS:
    /// `sessionCost` (`src/server/pricing.ts:45-47`), `None` when the
    /// chat is gone.
    pub fn session_pricing(
        &self,
        chat_id: &str,
    ) -> Option<crate::pricing::SessionPricing> {
        let record = self.inner.chats.load(chat_id).ok()??;
        let turns: Vec<lh_core::chat::TurnUsage> = record
            .0
            .get("turns")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|v| serde_json::from_value(v.clone()).ok())
                    .collect()
            })
            .unwrap_or_default();
        Some(self.price_catalog().session_cost(&turns))
    }

    /// The retained settlement-failure notice for a chat. TS:
    /// `turnFailure` (`src/server/turn-runs.ts:55-57`): set on a failed
    /// settlement, cleared when the next turn claims — the runtime
    /// error slot (`turn.rs claim` clears it) carries the same lifecycle.
    pub fn turn_failure(&self, chat_id: &str) -> Option<String> {
        self.inner
            .runtime
            .lock()
            .unwrap()
            .get(chat_id)
            .and_then(|s| s.error.clone())
    }

    /// Replace-whole per-chat settings (TS `PUT /api/chats/[id]/settings`,
    /// `app/api/chats/[id]/settings/route.ts:27-48`): the stored object
    /// becomes exactly what was sent — `{}` clears both fields. The
    /// HTTP route translates absent keys to `Some(None)`; an outer
    /// `None` leaves that field's stored value untouched (in-process
    /// callers), `Some(None)` clears it, `Some(Some(..))` sets it.
    ///
    /// A set model must exist in the catalog (TS `validateChatSettings`:
    /// unknown provider / unknown model refuse with the TS strings).
    /// A set thinking level never rejects: it clamps on write against
    /// the body's model, else the strong slot (`clampChatLevel`).
    /// `updatedAt` is not bumped and nothing is emitted (the store's
    /// `saveSettings` is silent).
    pub async fn replace_chat_settings(
        &self,
        chat_id: &str,
        model: Option<Option<ModelRef>>,
        thinking: Option<Option<String>>,
    ) -> Result<ChatSettingsOutcome, AppError> {
        let peek = self.load_chat(chat_id)?;
        let current_model = peek.model_override().map(|(provider, id)| ModelRef {
            provider,
            id,
        });
        let current_thinking = peek.thinking_override();
        let desired_model: Option<ModelRef> = match &model {
            None => current_model.clone(),
            Some(None) => None,
            Some(Some(m)) => Some(m.clone()),
        };
        let setting_model = matches!(&model, Some(Some(_)));
        // Catalog fetch only when the gate or the clamp needs it.
        let catalog: Vec<ModelInfo> = if setting_model || matches!(&thinking, Some(Some(_))) {
            self.models().await?
        } else {
            Vec::new()
        };
        if setting_model {
            if let Some(m) = &desired_model {
                let mut providers: Vec<String> = Vec::new();
                for entry in &catalog {
                    if !providers.contains(&entry.provider) {
                        providers.push(entry.provider.clone());
                    }
                }
                if !providers.contains(&m.provider) {
                    return Ok(ChatSettingsOutcome::UnknownProvider {
                        error: format!(
                            "Unknown provider \"{}\" — configured: {}",
                            m.provider,
                            providers.join(", ")
                        ),
                        supported: Vec::new(),
                    });
                }
                if !catalog
                    .iter()
                    .any(|e| e.provider == m.provider && e.id == m.id)
                {
                    return Ok(ChatSettingsOutcome::UnknownModel {
                        error: format!(
                            "No model \"{}\" in the {} catalog",
                            m.id, m.provider
                        ),
                        supported: Vec::new(),
                    });
                }
            }
        }
        let desired_thinking: Option<String> = match &thinking {
            None => current_thinking.clone(),
            Some(None) => None,
            Some(Some(level)) => {
                // Clamp against the body's model, else the strong slot.
                let target: Option<(String, String)> = match &desired_model {
                    Some(m) if setting_model => Some((m.provider.clone(), m.id.clone())),
                    _ => self
                        .inner
                        .settings
                        .load()
                        .unwrap_or_default()
                        .model_slot("strong")
                        .map(|s| (s.provider, s.id)),
                };
                let supported: Vec<String> = target
                    .as_ref()
                    .and_then(|(provider, id)| {
                        catalog
                            .iter()
                            .find(|e| &e.provider == provider && &e.id == id)
                    })
                    .map(|e| e.thinking_levels.clone())
                    .unwrap_or_default();
                Some(clamp_thinking_level(level, &supported))
            }
        };
        let mut obj = serde_json::Map::new();
        if let Some(m) = &desired_model {
            let mut model_obj = serde_json::Map::new();
            model_obj.insert("provider".into(), Value::String(m.provider.clone()));
            model_obj.insert("id".into(), Value::String(m.id.clone()));
            obj.insert("model".into(), Value::Object(model_obj));
        }
        if let Some(level) = &desired_thinking {
            obj.insert("thinkingLevel".into(), Value::String(level.clone()));
        }
        let settings_value = Value::Object(obj);
        let lock = self.chat_lock(chat_id);
        let _g = lock.lock().await;
        let mut record = self.load_chat(chat_id)?;
        record
            .0
            .insert("settings".to_string(), settings_value.clone());
        self.inner
            .chats
            .save(&record)
            .map_err(|e| AppError::Store(e.to_string()))?;
        Ok(ChatSettingsOutcome::Ok(settings_value))
    }

    /// Persist a demo/visual steer message's `ui.inverted` switch (TS
    /// artifact-ui route via `setSteerUiInverted` + `saveMessages`):
    /// bumps `updatedAt`, emits nothing. Refuses when no demo/visual
    /// steer carries the id.
    pub async fn set_artifact_ui(
        &self,
        chat_id: &str,
        message_id: &str,
        inverted: bool,
    ) -> Result<(), AppError> {
        let lock = self.chat_lock(chat_id);
        let _g = lock.lock().await;
        let mut record = self.load_chat(chat_id)?;
        let target_ok = record.messages().iter().any(|m| {
            m.get("id").and_then(Value::as_str) == Some(message_id)
                && matches!(
                    m.get("details")
                        .and_then(Value::as_object)
                        .and_then(|d| d.get("kind"))
                        .and_then(Value::as_str),
                    Some("demo" | "visual")
                )
        });
        if !target_ok {
            return Err(AppError::Invalid(
                "No demo/figure steer with that message id".into(),
            ));
        }
        let messages = lh_core::jobs::set_steer_ui_inverted(
            record.messages(),
            message_id,
            inverted,
        );
        record
            .0
            .insert("messages".into(), Value::Array(messages));
        record.touch(lh_core::ids::now_iso());
        self.inner
            .chats
            .save(&record)
            .map_err(|e| AppError::Store(e.to_string()))?;
        Ok(())
    }
}

// ─── graph/source/folder deletion (DEL3) ────────────────────────────────────

impl App {
    /// Delete one graph node by id (full death; an `arg_` id deletes
    /// that argument's chains and spares its members). Refuses 409
    /// while any extraction runs (never aborted). parity:
    /// `deleteGraphNode` (`src/server/graph.ts:106-122`).
    pub async fn delete_graph_node(
        &self,
        node_id: &str,
    ) -> Result<crate::deletion::NodeDeleteOutcome, AppError> {
        crate::deletion::delete_graph_node(self, node_id).await
    }

    /// Delete a batch of sources/folders from the parsed request body
    /// (bounded-body transport stays route-side). parity:
    /// `deleteSources` (`src/server/source-deletion.ts:30-69`).
    pub async fn delete_sources(
        &self,
        raw: &Value,
    ) -> Result<crate::deletion::SourceDirectoryPlusRevision, crate::deletion::SourceDeletionError>
    {
        crate::deletion::delete_sources(self, raw).await
    }

    /// Delete a folder, its subfolders and every session inside, under
    /// the reviewed scope; `mode` is the route's raw query value
    /// (`"preserve-graph"` / `"delete-nodes"`, else the TS 400).
    /// parity: `deleteFolderWithSessions`
    /// (`src/server/source-deletion.ts:116-157`).
    pub async fn delete_folder_with_sessions(
        &self,
        folder_id: &str,
        mode_str: &str,
        raw_scope: &Value,
    ) -> Result<crate::deletion::FolderDeleteResult, crate::deletion::SourceDeletionError> {
        let mode = crate::deletion::parse_chat_delete_mode(mode_str)?;
        crate::deletion::delete_folder_with_sessions(self, folder_id, mode, raw_scope).await
    }
}

// ─── plugins (P1b host skeleton) ────────────────────────────────────────────

impl App {
    /// The plugin host, created at `App::start` (or lazily here).
    /// TS: `getPluginHost` (`src/server/plugins.ts:109-113`).
    pub fn plugin_host(&self) -> Arc<crate::plugin_host::PluginHost> {
        if let Some(host) = self.inner.plugin_host.lock().unwrap().clone() {
            return host;
        }
        let roots =
            crate::plugin_host::HostRoots::for_data_dir(&self.inner.config.data_dir);
        let host = Arc::new(crate::plugin_host::PluginHost::new(
            self.clone(),
            roots,
        ));
        let mut slot = self.inner.plugin_host.lock().unwrap();
        match &*slot {
            Some(existing) => existing.clone(),
            None => {
                *slot = Some(host.clone());
                host
            }
        }
    }

    /// Replace the plugin host (test seam: custom roots / registries
    /// before any discovery runs).
    pub fn install_plugin_host(&self, host: Arc<crate::plugin_host::PluginHost>) {
        *self.inner.plugin_host.lock().unwrap() = Some(host);
    }

    /// Register one compile-time native plugin with the host.
    pub fn register_native_plugin(&self, plugin: Arc<dyn crate::plugin_host::NativePlugin>) {
        self.plugin_host().register_native(plugin);
    }

    /// Discover packages and return their infos, sorted by id
    /// (discovery rescans on every call in P1b). TS: `GET
    /// /api/plugins` list + `refresh` (plugin-host.ts:746-749,864).
    pub async fn list_plugins(
        &self,
    ) -> Result<Vec<lh_core::plugins::PluginInfo>, crate::plugin_host::HostError> {
        self.plugin_host().discover().await
    }

    /// Enable/disable one package (persists state, activates native
    /// plugins). TS: `setEnabled` (plugin-host.ts:828-863).
    pub async fn set_plugin_enabled(
        &self,
        id: &str,
        enabled: bool,
    ) -> Result<lh_core::plugins::PluginInfo, crate::plugin_host::HostError> {
        self.plugin_host().set_enabled(id, enabled).await
    }

    /// Toggle Community mode (fences before persisting when turning
    /// off). TS: `disableCommunity` / `setCommunityEnabled`
    /// (plugin-host.ts:552-579,801-827).
    pub async fn set_community_plugins_enabled(
        &self,
        enabled: bool,
    ) -> Result<(), crate::plugin_host::HostError> {
        self.plugin_host().set_community_enabled(enabled).await
    }

    /// Whether Community plugin code may run in this process.
    pub fn plugin_community_enabled(&self) -> bool {
        self.plugin_host().community_enabled()
    }

    /// Call one loaded plugin operation. TS: `call`
    /// (plugin-host.ts:865-873); `undefined` results are `null`.
    pub async fn call_plugin(
        &self,
        id: &str,
        operation: &str,
        input: Option<Value>,
    ) -> Result<Value, crate::plugin_host::HostError> {
        self.plugin_host().call(id, operation, input).await
    }

    /// The per-turn contributions snapshot for one agent kind.
    /// TS: `agentContributions` (plugin-host.ts:607-712).
    pub fn plugin_contributions(
        &self,
        kind: lh_agent::AgentKind,
        reserved: &std::collections::HashSet<String>,
    ) -> lh_agent::PluginContributions {
        self.plugin_host().contributions(kind, reserved)
    }

    /// The host-global worker registry (background-tool seam, P2);
    /// per-plugin registries live on the loaded packages
    /// (`plugin_worker_registry`).
    pub fn plugin_workers(&self) -> Arc<crate::plugin_host::WorkerRegistry> {
        self.plugin_host().global_workers()
    }

    /// The live worker registry of one loaded plugin, if any.
    pub fn plugin_worker_registry(
        &self,
        plugin_id: &str,
    ) -> Option<Arc<crate::plugin_host::WorkerRegistry>> {
        self.plugin_host().worker_registry_for(plugin_id)
    }
}
