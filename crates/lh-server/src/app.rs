//! [`App`]: the in-process LearnHarness service.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use lh_core::chat::{ChatRecord, SideChatThread};
use lh_core::dictation::WarmMinter;
use lh_core::question::QuestionAnswer;
use lh_core::submission_images::{ImageContent, SubmissionImageChannels};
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
    /// A chat record changed WITHOUT a turn: compaction marker,
    /// silent/parked dismissal, parallel-question write-ahead,
    /// side-chat settle. TS: `record-changed {chatId}`
    /// (src/core/events.ts:31; emitted post-write at
    /// src/server/compaction.ts:291, dismissal-park.ts:82,
    /// app/api/chats/[id]/dismiss/route.ts:80, plugin-questions.ts:240,
    /// side-chat.ts:228, chat-handler.ts:572). Emitted ONLY at those
    /// parity sites — never derived from [`AppEvent::Updated`].
    RecordChanged {
        chat_id: String,
    },
    /// Source inventory, display names, or organizational folders
    /// changed. TS: `sources-changed {}` (src/core/events.ts:25;
    /// every organization store write, src/store/source-organization.ts:28;
    /// import per-file finally, app/api/graph/import/route.ts:140;
    /// DELETE-route finallys).
    SourcesChanged,
    /// The activity dock changed via plugin-worker rows. TS:
    /// `activity-changed {}` (src/core/events.ts:21; worker rows at
    /// src/server/plugin-worker-activity.ts:38,47,56). Extraction-registry
    /// sites ride [`AppEvent::ExtractionChanged`] (already mapped to
    /// `activity-changed`); this variant is for worker-row mutations.
    ActivityChanged,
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
    /// The running turn's compacted wire log (TS `__lhTurnRuns`,
    /// turn-runs.ts:34-42): created at claim, taken + closed at
    /// release (unregister-last: settlement already persisted).
    pub turn_log: Option<Arc<crate::turnlog::TurnLog>>,
    /// Monotonic count of claimed turns for this chat; the
    /// `handle_chat_input` sibling detection reads its delta.
    pub started_seq: u64,
}

/// One `POST /api/chat` input-event dispatch (the H4 subset: TS
/// `text` / `answer` / `retry` `input-events.ts` variants). Other TS
/// variants remain lh-http 400s until their dispatchers land.
#[derive(Debug, Clone)]
pub enum ChatInput {
    /// Learner text (+ optional byte images), write-ahead then a turn.
    Text {
        text: String,
        images: Vec<ImageContent>,
    },
    /// Answer one pending question; when a sibling question remains
    /// open no turn starts (TS chat-handler.ts:565-573).
    Answer {
        tool_call_id: String,
        answer: QuestionAnswer,
        images: SubmissionImageChannels,
    },
    /// Re-run after a failed tail.
    Retry,
}

/// Outcome of [`App::handle_chat_input`]: `Started` → the HTTP ack
/// `{ok:true}` (TS chat-handler.ts:987); `SettledNoTurn` → the SSE
/// settled terminal (the sibling-answer path, :573).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatInputOutcome {
    Started,
    SettledNoTurn,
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
    /// Shared Deepgram warm-token cache (STT3b, D64): every
    /// `AppDeepgramMint` built for this `App` shares this `WarmMinter`
    /// (3 min TTL, TS `dictation-engines.ts:7,41`), so a token minted for
    /// one recording is reused by the next instead of dying with the
    /// per-session mint. Held directly (not via an `Arc<AppDeepgramMint>`)
    /// to avoid an `Inner → mint → App → Inner` reference cycle.
    pub deepgram_warm: Arc<Mutex<WarmMinter>>,
    // ─── STT4a (STT4A) ─── Parakeet local-model service: the App-owned
    /// status/download/remove state machine (`crate::local_stt`), built
    /// in `App::start` from `config.data_dir` — download progress, the
    /// recorded error and the removal fence must persist across calls
    /// (TS `globalThis` singleton, `local-stt/http.ts:13-21`).
    pub local_stt: Arc<crate::local_stt::LocalSttService>,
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
        // S2c (spike DD-3): the sidecar subscription owner resolves its
        // credential file beside `LH_AUTH_FILE`; sync the resolved path
        // (only a path string — lease material never crosses) so the
        // lease works against pre-existing credential files even when
        // the host process env did not carry the variable (the child
        // would otherwise inherit nothing). Absent ⇒ sidecar owner is
        // present-but-unavailable, the TS web-owner shape.
        // parity: sidecar/pi-host/src/chatgpt-owner.mjs:79-83 —
        // spec/spikes/subscription-cycle.md §5 DD-3
        if !sidecar.env.iter().any(|(k, _)| k == "LH_AUTH_FILE") {
            sidecar.env.push((
                "LH_AUTH_FILE".to_string(),
                config.auth_file.to_string_lossy().into_owned(),
            ));
        }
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
        // ─── STT4a (STT4A) ─── Parakeet model service over this data dir.
        let local_stt = Arc::new(crate::local_stt::LocalSttService::new(&config.data_dir));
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
                deepgram_warm: Arc::new(Mutex::new(WarmMinter::new())),
                local_stt,
                side_runs: Mutex::new(HashMap::new()),
                side_answerer: Mutex::new(Some(production_side_answerer)),
                side_stopper: Mutex::new(None),
                plugin_host: Mutex::new(None),
            }),
        };
        // Subscription-change wire (S3a): the sidecar forwards bridge
        // `onChange` events as `subscription.change` notifications;
        // TS invokes its jobs listener synchronously on each
        // (jobs.ts:656-671). The listener captures a WEAK `Inner` (a
        // strong capture would cycle App → PiClient → listener → App
        // and leak the sidecar child), upgrades per notification, and
        // spawns the async re-pump/un-hand law off the reader task.
        {
            let weak_inner = Arc::downgrade(&app.inner);
            app.inner
                .pi
                .add_subscription_change_listener(Arc::new(move || {
                    let Some(inner) = weak_inner.upgrade() else {
                        return;
                    };
                    let app = App { inner };
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn(async move {
                            crate::jobs::on_subscription_change(&app).await;
                        });
                    }
                }))
                .await;
        }
        // Plugin host wiring (P1b): production roots beside the
        // executable + this data dir; no native plugins registered in
        // this build (core plugins land in P3). Lazy `plugin_host()`
        // covers any `App` built without this path.
        let roots = crate::plugin_host::HostRoots::for_data_dir(&app.inner.config.data_dir);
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

    /// The monotonic claimed-turn counter for a chat (0 when the chat
    /// has never claimed). `handle_chat_input` detects a started turn
    /// by its delta across the dispatch: `claim` is the only
    /// increment, and the sibling-answer path never claims.
    pub(crate) fn turn_started_seq(&self, chat_id: &str) -> u64 {
        self.inner
            .runtime
            .lock()
            .unwrap()
            .get(chat_id)
            .map(|s| s.started_seq)
            .unwrap_or(0)
    }

    /// Unified `POST /api/chat` dispatch (TS `handleChatInput`,
    /// chat-handler.ts:565-573,987): route one input event to its
    /// existing admission path and report whether a turn started.
    /// Sibling detection: the answer path returns `Ok` without
    /// claiming when another question stays open — the started-seq
    /// delta separates that (`SettledNoTurn`) from a claimed turn
    /// (`Started`) even if the turn settles before this returns.
    pub async fn handle_chat_input(
        &self,
        chat_id: &str,
        input: ChatInput,
    ) -> Result<ChatInputOutcome, AppError> {
        let before = self.turn_started_seq(chat_id);
        match input {
            ChatInput::Text { text, images } => {
                self.send_message_with_images(chat_id, text, images).await?;
            }
            ChatInput::Answer {
                tool_call_id,
                answer,
                images,
            } => {
                if images.is_empty() {
                    self.answer_question(chat_id, &tool_call_id, answer).await?;
                } else {
                    self.answer_question_with_images(chat_id, &tool_call_id, answer, images)
                        .await?;
                }
            }
            ChatInput::Retry => {
                self.retry(chat_id).await?;
            }
        }
        if self.turn_started_seq(chat_id) > before {
            Ok(ChatInputOutcome::Started)
        } else {
            Ok(ChatInputOutcome::SettledNoTurn)
        }
    }

    /// Attach to the chat's running turn log (TS `runningTurn`
    /// resolution, turn-runs.ts:78-80; `subscribe` attach-then-replay,
    /// ui-stream.ts:344-345): `Some((replay, live))` while a turn is
    /// registered, `None` once settled/unregistered.
    pub fn subscribe_turn(
        &self,
        chat_id: &str,
    ) -> Option<(Vec<Value>, broadcast::Receiver<Value>)> {
        let log = self
            .inner
            .runtime
            .lock()
            .unwrap()
            .get(chat_id)
            .and_then(|s| s.turn_log.clone())?;
        Some(log.subscribe())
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
        // (The file value above is always persisted — TS `saveKey` — the
        // env copy simply shadows it; LH_IGNORE_ENV_KEYS=1 hides env keys.)
        let env_ignored = std::env::var_os("LH_IGNORE_ENV_KEYS").is_some_and(|v| v == "1");
        if !env_ignored && std::env::var_os(env_var).is_some() {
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
    /// upload; on-device Parakeet via the App-owned `LocalSttService`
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
            &crate::stt::BatchDeps::production(
                self.inner.local_stt.clone() as Arc<dyn crate::stt::LocalTranscriber>
            ),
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
    let drive =
        b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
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
    let selected: std::collections::HashSet<&str> = picked_ids.iter().map(String::as_str).collect();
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
    const ORDER: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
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
            record
                .0
                .insert("kind".into(), Value::String("practice".into()));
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
                &picked_nodes
                    .iter()
                    .map(|n| n.id.clone())
                    .collect::<Vec<_>>(),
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
            details.insert("propositions".into(), Value::Array(picks));
            details.insert(
                "chains".into(),
                Value::Array(chain_lines.into_iter().map(Value::String).collect()),
            );
            let mut marker = serde_json::Map::new();
            marker.insert("id".into(), Value::String(lh_core::ids::new_id("msg")));
            marker.insert("role".into(), Value::String("custom".into()));
            marker.insert("customType".into(), Value::String("graph-context".into()));
            marker.insert("content".into(), Value::String(lines.join("\n")));
            marker.insert("display".into(), Value::Bool(true));
            marker.insert("details".into(), Value::Object(details));
            marker.insert("timestamp".into(), Value::from(lh_core::ids::now_ms()));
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
    pub fn session_pricing(&self, chat_id: &str) -> Option<crate::pricing::SessionPricing> {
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
        let current_model = peek
            .model_override()
            .map(|(provider, id)| ModelRef { provider, id });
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
                        error: format!("No model \"{}\" in the {} catalog", m.id, m.provider),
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
        let messages =
            lh_core::jobs::set_steer_ui_inverted(record.messages(), message_id, inverted);
        record.0.insert("messages".into(), Value::Array(messages));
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
        let roots = crate::plugin_host::HostRoots::for_data_dir(&self.inner.config.data_dir);
        let host = Arc::new(crate::plugin_host::PluginHost::new(self.clone(), roots));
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

    /// The per-turn contributions snapshot with generation tokens
    /// (the `requireActive` execution guard; P2b turn wiring).
    pub(crate) fn plugin_turn_contributions(
        &self,
        kind: lh_agent::AgentKind,
        reserved: &std::collections::HashSet<String>,
    ) -> crate::plugin_host::PluginTurnContributions {
        self.plugin_host().contributions_full(kind, reserved)
    }

    /// Answer the pending synthesized plugin question (TS
    /// `plugin-question-answer` input, server/plugin-questions.ts):
    /// validates against the saved answer schema, runs the type's
    /// `gradeAnswer` when grading was frozen in at pose, appends the
    /// `plugin-question` answer record, and continues the turn
    /// unless a sibling question stays open.
    pub async fn answer_plugin_question(
        &self,
        chat_id: &str,
        tool_call_id: &str,
        answer: Value,
        thinking: Option<String>,
        reading_thinking: Option<String>,
    ) -> Result<(), AppError> {
        crate::turn::answer_plugin_question(
            self,
            chat_id,
            tool_call_id,
            answer,
            thinking,
            reading_thinking,
        )
        .await
    }

    /// Dismiss the pending synthesized plugin question (TS
    /// `dismiss-plugin-question` input): appends the
    /// `plugin-question-cancelled` record with reason `dismissed`
    /// (posed or unreadable-with-identity) and continues the turn
    /// unless a sibling stays open.
    pub async fn dismiss_plugin_question(
        &self,
        chat_id: &str,
        tool_call_id: &str,
    ) -> Result<(), AppError> {
        crate::turn::dismiss_plugin_question(self, chat_id, tool_call_id).await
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

// ─── HTTP H2 surface (settings/models/keys/prompts/custom/claude/search) ─────
//
// P0 methods for the lh-http adapter (Batch H2). TS truth:
// `app/api/settings/**`, `app/api/models|keys|custom-provider|claude-code|
// search/route.ts`, `src/server/settings-body.ts`, `src/server/model-catalog.ts`,
// `src/server/keys.ts`, `src/server/custom-provider-http.ts`.

use serde::Serialize;
use serde_json::{json, Map as JsonMap};

/// TS `SETTINGS_SECTIONS` keys (`src/server/settings-body.ts:532-542`), in
/// declaration order (the unknown-section 404's `supported` list).
pub const SETTINGS_SECTIONS: [&str; 9] = [
    "general",
    "chat",
    "agent",
    "appearance",
    "graph",
    "compaction",
    "models",
    "dictation",
    "claudeCode",
];

/// A section-write refusal. `Invalid` carries the TS parser/gate string
/// (400) plus the optional route-level `supported` list; `Stt` rides the
/// dictation section's own status+message mapping; `App` is a storage /
/// catalog failure (500).
#[derive(Debug, thiserror::Error)]
pub enum SectionWriteError {
    #[error("unknown settings section \"{section}\"")]
    UnknownSection {
        section: String,
        supported: Vec<String>,
    },
    #[error("{error}")]
    Invalid {
        error: String,
        supported: Option<Vec<String>>,
    },
    #[error("{0}")]
    Stt(crate::stt::SttError),
    #[error("{0}")]
    App(AppError),
}

fn h2_invalid(error: impl Into<String>) -> SectionWriteError {
    SectionWriteError::Invalid {
        error: error.into(),
        supported: None,
    }
}

/// JS string length (UTF-16 code units).
fn h2_js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn h2_js_trim(s: &str) -> &str {
    lh_core::custom_provider_auth::js_trim(s)
}

fn h2_is_hex_color(s: &str) -> bool {
    let b = s.as_bytes();
    (b.len() == 4 || b.len() == 7)
        && b.first() == Some(&b'#')
        && b[1..].iter().all(|c| c.is_ascii_hexdigit())
}

/// TS `parseHexOrNull` (settings-body.ts:235-241): `Ok(Value::Null)` for
/// null, `Ok(String)` for a hex color, else the 400 string.
fn h2_parse_hex_or_null(value: &Value, field: &str) -> Result<Value, String> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    match value.as_str() {
        Some(s) if h2_is_hex_color(s) => Ok(Value::String(s.to_string())),
        _ => Err(format!("{field} must be a #hex color or null")),
    }
}

fn h2_is_positive_safe_int(value: &Value) -> bool {
    const MAX_SAFE: u64 = 9_007_199_254_740_991;
    if let Some(u) = value.as_u64() {
        return u > 0 && u <= MAX_SAFE;
    }
    if let Some(i) = value.as_i64() {
        return i > 0 && (i as u64) <= MAX_SAFE;
    }
    value.as_f64().is_some_and(|f| {
        f.is_finite() && f.fract() == 0.0 && f > 0.0 && f < 9_007_199_254_740_992.0
    })
}

fn h2_floor_int_value(n: f64) -> Value {
    let f = n.floor();
    if f.is_finite() && f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0 {
        Value::from(f as i64)
    } else {
        serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number)
    }
}

fn h2_integer_in_range(value: &Value, lo: f64, hi: f64) -> bool {
    value
        .as_f64()
        .is_some_and(|n| n.is_finite() && n.fract() == 0.0 && (lo..=hi).contains(&n))
}

/// TS `parseRoleOverride` (settings-body.ts:113-138).
fn h2_parse_role_override(value: &Value, role: &str) -> Result<JsonMap<String, Value>, String> {
    let raw = value
        .as_object()
        .ok_or_else(|| format!("{role} must be an object"))?;
    let mut out = JsonMap::new();
    if let Some(model) = raw.get("model") {
        let parsed = model
            .as_object()
            .and_then(|m| Some((m.get("provider")?.as_str()?, m.get("id")?.as_str()?)));
        let Some((provider, id)) = parsed else {
            return Err(format!("{role}.model must be {{provider, id}}"));
        };
        let mut model_obj = JsonMap::new();
        model_obj.insert("provider".into(), Value::String(provider.to_string()));
        model_obj.insert("id".into(), Value::String(id.to_string()));
        out.insert("model".into(), Value::Object(model_obj));
    }
    if let Some(level) = raw.get("thinkingLevel") {
        let Some(level) = level.as_str() else {
            return Err(format!("{role}.thinkingLevel must be a string"));
        };
        out.insert("thinkingLevel".into(), Value::String(level.to_string()));
    }
    Ok(out)
}

/// TS `parseBooleanMap` (settings-body.ts:141-151).
fn h2_parse_boolean_map(
    value: Option<&Value>,
    field: &str,
) -> Result<Option<JsonMap<String, Value>>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let raw = value
        .as_object()
        .ok_or_else(|| format!("{field} must be an object"))?;
    let mut out = JsonMap::new();
    for (key, entry) in raw {
        let Some(b) = entry.as_bool() else {
            return Err(format!("{field}.{key} must be a boolean"));
        };
        out.insert(key.clone(), Value::Bool(b));
    }
    Ok(Some(out))
}

/// TS `parseFileAccessSettings` (core/file-access.ts:20-41): the strict
/// read/write parser shared by the section write and the store.
fn h2_parse_file_access(value: &Value) -> Result<Value, String> {
    let Some(map) = value.as_object() else {
        return Err("fileAccess must be an object".to_string());
    };
    if map.keys().any(|k| k != "restricted" && k != "folders") {
        return Err("fileAccess contains unsupported fields".to_string());
    }
    if let Some(restricted) = map.get("restricted") {
        if !restricted.is_boolean() {
            return Err("fileAccess.restricted must be a boolean".to_string());
        }
    }
    if let Some(folders) = map.get("folders") {
        if !folders.is_array() {
            return Err("fileAccess.folders must be an array".to_string());
        }
    }
    let entries_error =
        "fileAccess.folders entries must be absolute paths (or start with ~/), without NUL characters";
    let mut folders: Vec<String> = Vec::new();
    if let Some(list) = map.get("folders").and_then(Value::as_array) {
        for entry in list {
            let Some(s) = entry.as_str() else {
                return Err(entries_error.to_string());
            };
            let folder = h2_js_trim(s);
            if !is_file_access_folder(folder) {
                return Err(entries_error.to_string());
            }
            if !folders.iter().any(|f| f == folder) {
                folders.push(folder.to_string());
            }
        }
    }
    Ok(json!({
        "restricted": map.get("restricted") == Some(&Value::Bool(true)),
        "folders": folders,
    }))
}

// ─── section parsers (TS settings-body.ts, one per section) ─────────────────

fn h2_parse_general(body: &Value) -> Result<JsonMap<String, Value>, String> {
    let raw = body
        .as_object()
        .ok_or_else(|| "Invalid JSON body".to_string())?;
    let mut out = JsonMap::new();
    if let Some(v) = raw.get("autoUpdate") {
        let Some(b) = v.as_bool() else {
            return Err("autoUpdate must be a boolean".to_string());
        };
        out.insert("autoUpdate".into(), Value::Bool(b));
    }
    Ok(out)
}

fn h2_parse_claude_code(body: &Value) -> Result<JsonMap<String, Value>, String> {
    let raw = body
        .as_object()
        .ok_or_else(|| "Invalid JSON body".to_string())?;
    let mut out = JsonMap::new();
    if let Some(v) = raw.get("enabled") {
        let Some(b) = v.as_bool() else {
            return Err("enabled must be a boolean".to_string());
        };
        out.insert("enabled".into(), Value::Bool(b));
    }
    Ok(out)
}

/// TS `parseSettingsBody` (settings-body.ts:44-75) — the chat section.
fn h2_parse_chat(body: &Value) -> Result<JsonMap<String, Value>, String> {
    let raw = body
        .as_object()
        .ok_or_else(|| "Invalid JSON body".to_string())?;
    let mut out = JsonMap::new();
    if let Some(model) = raw.get("model") {
        let parsed = model
            .as_object()
            .and_then(|m| Some((m.get("provider")?.as_str()?, m.get("id")?.as_str()?)));
        let Some((provider, id)) = parsed else {
            return Err("model must be {provider, id}".to_string());
        };
        let mut model_obj = JsonMap::new();
        model_obj.insert("provider".into(), Value::String(provider.to_string()));
        model_obj.insert("id".into(), Value::String(id.to_string()));
        out.insert("model".into(), Value::Object(model_obj));
    }
    if let Some(level) = raw.get("thinkingLevel") {
        let Some(level) = level.as_str() else {
            return Err("thinkingLevel must be a string".to_string());
        };
        out.insert("thinkingLevel".into(), Value::String(level.to_string()));
    }
    Ok(out)
}

/// TS `parseAgentSettingsBody` (settings-body.ts:156-232).
fn h2_parse_agent(body: &Value) -> Result<JsonMap<String, Value>, String> {
    let raw = body
        .as_object()
        .ok_or_else(|| "Invalid JSON body".to_string())?;
    let mut out = JsonMap::new();
    if let Some(v) = raw.get("workerRequestConcurrency") {
        if !h2_is_positive_safe_int(v) {
            return Err(
                "workerRequestConcurrency must be a positive, safely representable whole number"
                    .to_string(),
            );
        }
        out.insert("workerRequestConcurrency".into(), v.clone());
    }
    if let Some(models) = raw.get("models") {
        let Some(models) = models.as_object() else {
            return Err("models must be an object".to_string());
        };
        let mut parsed = JsonMap::new();
        for (role, value) in models {
            if !lh_core::settings::BACKGROUND_MODEL_ROLES.contains(&role.as_str()) {
                return Err(format!(
                    "unknown role \"{role}\" (supported: {})",
                    lh_core::settings::BACKGROUND_MODEL_ROLES.join(", ")
                ));
            }
            let role_override = h2_parse_role_override(value, role)?;
            if !role_override.is_empty() {
                parsed.insert(role.clone(), Value::Object(role_override));
            }
        }
        if !parsed.is_empty() {
            out.insert("models".into(), Value::Object(parsed));
        }
    }
    if let Some(tools) = h2_parse_boolean_map(raw.get("tools"), "tools")? {
        const WRITABLE_TOOL_KEYS: [&str; 5] = ["research", "demo", "visual", "pdf", "explain"];
        for key in tools.keys() {
            if !WRITABLE_TOOL_KEYS.contains(&key.as_str()) {
                return Err(format!(
                    "unknown tool \"{key}\" (supported: {})",
                    WRITABLE_TOOL_KEYS.join(", ")
                ));
            }
        }
        out.insert("tools".into(), Value::Object(tools));
    }
    if let Some(prompts) = h2_parse_boolean_map(raw.get("prompts"), "prompts")? {
        out.insert("prompts".into(), Value::Object(prompts));
    }
    if let Some(search) = raw.get("search") {
        let Some(search) = search.as_object() else {
            return Err("search must be an object".to_string());
        };
        if let Some(engine) = search.get("engine") {
            const ENGINE_IDS: [&str; 5] = ["tavily", "brave", "exa", "firecrawl", "ollama"];
            let Some(engine) = engine.as_str().filter(|e| ENGINE_IDS.contains(e)) else {
                return Err(
                    "search.engine must be \"tavily\", \"brave\", \"exa\", \"firecrawl\", \"ollama\""
                        .to_string(),
                );
            };
            let mut search_obj = JsonMap::new();
            search_obj.insert("engine".into(), Value::String(engine.to_string()));
            out.insert("search".into(), Value::Object(search_obj));
        }
    }
    if let Some(graph_tools) = raw.get("graphTools") {
        let Some(graph_tools) = graph_tools.as_object() else {
            return Err("graphTools must be an object".to_string());
        };
        let mut gt = JsonMap::new();
        if let Some(enabled) = graph_tools.get("enabled") {
            let Some(b) = enabled.as_bool() else {
                return Err("graphTools.enabled must be a boolean".to_string());
            };
            gt.insert("enabled".into(), Value::Bool(b));
        }
        out.insert("graphTools".into(), Value::Object(gt));
    }
    if let Some(file_access) = raw.get("fileAccess") {
        let parsed = h2_parse_file_access(file_access)?;
        // The route's server-filesystem absolute-path law
        // ([section]/route.ts via settings-body.ts:226-228).
        let absolute_bad = parsed
            .get("folders")
            .and_then(Value::as_array)
            .is_some_and(|folders| {
                folders.iter().filter_map(Value::as_str).any(|folder| {
                    folder != "~"
                        && !folder.starts_with("~/")
                        && !std::path::Path::new(folder).is_absolute()
                })
            });
        if absolute_bad {
            return Err(
                "fileAccess.folders must be absolute on the server filesystem (or start with ~/)"
                    .to_string(),
            );
        }
        out.insert("fileAccess".into(), parsed);
    }
    Ok(out)
}

/// TS `parseAppearanceSettingsBody` (settings-body.ts:247-365).
fn h2_parse_appearance(body: &Value) -> Result<JsonMap<String, Value>, String> {
    const COLOR_KEYS: [&str; 9] = [
        "surface",
        "border",
        "text",
        "textMuted",
        "accent",
        "code",
        "error",
        "success",
        "warning",
    ];
    const DISCLOSURE: [&str; 3] = ["userThinking", "why", "agentThinking"];
    let raw = body
        .as_object()
        .ok_or_else(|| "Invalid JSON body".to_string())?;
    let mut out = JsonMap::new();
    if let Some(theme) = raw.get("theme") {
        let Some(theme) = theme.as_str().filter(|t| lh_core::themes::is_theme_id(t)) else {
            return Err("theme must be a theme id (lowercase slug)".to_string());
        };
        out.insert("theme".into(), Value::String(theme.to_string()));
    }
    if let Some(bg) = raw.get("background") {
        out.insert("background".into(), h2_parse_hex_or_null(bg, "background")?);
    }
    if let Some(colors) = raw.get("colors") {
        let Some(colors) = colors.as_object() else {
            return Err("colors must be an object".to_string());
        };
        let mut colors_out = JsonMap::new();
        for (key, value) in colors {
            if !COLOR_KEYS.contains(&key.as_str()) {
                return Err(format!(
                    "unknown color \"{key}\" (supported: {})",
                    COLOR_KEYS.join(", ")
                ));
            }
            colors_out.insert(
                key.clone(),
                h2_parse_hex_or_null(value, &format!("colors.{key}"))?,
            );
        }
        out.insert("colors".into(), Value::Object(colors_out));
    }
    if let Some(font) = raw.get("fontFamily") {
        let ok = font.is_null() || font.as_str().is_some_and(|s| !h2_js_trim(s).is_empty());
        if !ok {
            return Err("fontFamily must be a non-empty string or null".to_string());
        }
        out.insert("fontFamily".into(), font.clone());
    }
    if let Some(size) = raw.get("proseFontSize") {
        if !h2_integer_in_range(size, 12.0, 24.0) {
            return Err("proseFontSize must be an integer between 12 and 24".to_string());
        }
        out.insert("proseFontSize".into(), size.clone());
    }
    for key in ["codeLigatures", "sessionNameSerif", "compactSessionList"] {
        if let Some(v) = raw.get(key) {
            let Some(b) = v.as_bool() else {
                return Err(format!("{key} must be a boolean"));
            };
            out.insert(key.into(), Value::Bool(b));
        }
    }
    if let Some(width) = raw.get("transcriptMaxWidth") {
        let ok = width.as_f64().is_some_and(|n| {
            n.is_finite()
                && n.fract() == 0.0
                && (46.0..=120.0).contains(&n)
                && (n - 46.0) % 2.0 == 0.0
        });
        if !ok {
            return Err(
                "transcriptMaxWidth must be an even integer between 46 and 120 (rem); omit it for Full"
                    .to_string(),
            );
        }
        out.insert("transcriptMaxWidth".into(), width.clone());
    }
    if let Some(v) = raw.get("adaptiveQuestions") {
        let Some(b) = v.as_bool() else {
            return Err("adaptiveQuestions must be a boolean".to_string());
        };
        out.insert("adaptiveQuestions".into(), Value::Bool(b));
    }
    if let Some(md) = raw.get("mdRendering") {
        let Some(md) = md.as_object() else {
            return Err("mdRendering must be an object".to_string());
        };
        let mut rendering = JsonMap::new();
        if let Some(w) = md.get("headingWeight") {
            if !h2_integer_in_range(w, 100.0, 900.0) {
                return Err(
                    "mdRendering.headingWeight must be an integer between 100 and 900".to_string(),
                );
            }
            rendering.insert("headingWeight".into(), w.clone());
        }
        if let Some(c) = md.get("boldColor") {
            rendering.insert(
                "boldColor".into(),
                h2_parse_hex_or_null(c, "mdRendering.boldColor")?,
            );
        }
        if let Some(c) = md.get("italicColor") {
            rendering.insert(
                "italicColor".into(),
                h2_parse_hex_or_null(c, "mdRendering.italicColor")?,
            );
        }
        if !rendering.is_empty() {
            out.insert("mdRendering".into(), Value::Object(rendering));
        }
    }
    if let Some(expand) = raw.get("expandByDefault") {
        let Some(expand) = expand.as_object() else {
            return Err("expandByDefault must be an object".to_string());
        };
        let mut expand_out = JsonMap::new();
        for (kind, open) in expand {
            if !DISCLOSURE.contains(&kind.as_str()) {
                return Err(format!(
                    "unknown expandByDefault kind \"{kind}\" (supported: {})",
                    DISCLOSURE.join(", ")
                ));
            }
            let Some(b) = open.as_bool() else {
                return Err(format!("expandByDefault.{kind} must be a boolean"));
            };
            expand_out.insert(kind.clone(), Value::Bool(b));
        }
        out.insert("expandByDefault".into(), Value::Object(expand_out));
    }
    Ok(out)
}

/// TS `parseGraphSettingsBody` (settings-body.ts:372-407).
fn h2_parse_graph(body: &Value) -> Result<JsonMap<String, Value>, String> {
    let raw = body
        .as_object()
        .ok_or_else(|| "Invalid JSON body".to_string())?;
    let mut out = JsonMap::new();
    if let Some(v) = raw.get("enabled") {
        let Some(b) = v.as_bool() else {
            return Err("enabled must be a boolean".to_string());
        };
        out.insert("enabled".into(), Value::Bool(b));
    }
    if let Some(v) = raw.get("rendering") {
        let Some(b) = v.as_bool() else {
            return Err("rendering must be a boolean".to_string());
        };
        out.insert("rendering".into(), Value::Bool(b));
    }
    if let Some(v) = raw.get("extractionChunkTokens") {
        let Some(n) = v.as_f64().filter(|n| n.is_finite()) else {
            return Err("extractionChunkTokens must be a number".to_string());
        };
        let floored = n.floor();
        if floored < 500.0 {
            return Err(
                "extractionChunkTokens must be at least 500 (smaller batches waste the per-run graph overhead)"
                    .to_string(),
            );
        }
        out.insert("extractionChunkTokens".into(), h2_floor_int_value(floored));
    }
    Ok(out)
}

/// TS `parseModelsSettingsBody` (settings-body.ts:414-443).
fn h2_parse_models(body: &Value) -> Result<JsonMap<String, Value>, String> {
    const CACHE_RETENTIONS: [&str; 3] = ["none", "short", "long"];
    let raw = body
        .as_object()
        .ok_or_else(|| "Invalid JSON body".to_string())?;
    let mut out = JsonMap::new();
    for (key, value) in raw {
        if !lh_core::settings::MODEL_SLOTS.contains(&key.as_str()) {
            return Err(format!(
                "unknown slot \"{key}\" (supported: {})",
                lh_core::settings::MODEL_SLOTS.join(", ")
            ));
        }
        let mut slot = h2_parse_role_override(value, key)?;
        if !slot.contains_key("model") {
            return Err(format!(
                "slot \"{key}\" must set a model (thinkingLevel alone cannot run — absent slot = unset)"
            ));
        }
        if let Some(retention) = value.as_object().and_then(|o| o.get("cacheRetention")) {
            let Some(retention) = retention.as_str().filter(|r| CACHE_RETENTIONS.contains(r))
            else {
                return Err(format!("{key}.cacheRetention must be none, short, or long"));
            };
            slot.insert(
                "cacheRetention".into(),
                Value::String(retention.to_string()),
            );
        }
        out.insert(key.clone(), Value::Object(slot));
    }
    Ok(out)
}

/// TS `parseCompactionSettingsBody` (settings-body.ts:453-477).
fn h2_parse_compaction(body: &Value) -> Result<JsonMap<String, Value>, String> {
    let raw = body
        .as_object()
        .ok_or_else(|| "Invalid JSON body".to_string())?;
    let mut out = JsonMap::new();
    if let Some(v) = raw.get("includeReasoning") {
        let Some(b) = v.as_bool() else {
            return Err("includeReasoning must be true or false".to_string());
        };
        out.insert("includeReasoning".into(), Value::Bool(b));
    }
    if let Some(v) = raw.get("thresholdTokens") {
        let Some(n) = v.as_f64().filter(|n| n.is_finite()) else {
            return Err("thresholdTokens must be a number".to_string());
        };
        let floored = n.floor();
        if floored < 32_000.0 {
            return Err(
                "thresholdTokens must be at least 32000 (compaction keeps a ~20k-token recent tail — smaller budgets would churn it)"
                    .to_string(),
            );
        }
        out.insert("thresholdTokens".into(), h2_floor_int_value(floored));
    }
    Ok(out)
}

impl App {
    /// Replace ONE settings section (whole-section replace), TS
    /// `PUT /api/settings/[section]` (`app/api/settings/[section]/route.ts`):
    /// strict per-section parse, catalog gate for chat/models, theme
    /// existence for appearance (healing an unchanged saved theme),
    /// orphan-heal for agent prompt switches, clamp-on-write for thinking
    /// levels, and clear-on-rebind for dictation (delegated to STT1's
    /// `set_dictation_settings`). Returns the full sanitized record the
    /// route answers `{settings}` with. Unknown sections refuse before
    /// any body law runs, exactly as TS checks the parser first.
    pub async fn write_settings_section(
        &self,
        section: &str,
        body: &Value,
    ) -> Result<Value, SectionWriteError> {
        if !SETTINGS_SECTIONS.contains(&section) {
            return Err(SectionWriteError::UnknownSection {
                section: section.to_string(),
                supported: SETTINGS_SECTIONS.iter().map(|s| s.to_string()).collect(),
            });
        }
        if section == "dictation" {
            self.set_dictation_settings(body)
                .map_err(SectionWriteError::Stt)?;
            let record = self
                .inner
                .settings
                .load()
                .map_err(|e| SectionWriteError::App(AppError::Store(e.to_string())))?;
            return Ok(Value::Object(record.0));
        }
        let mut parsed: JsonMap<String, Value> = match section {
            "general" => h2_parse_general(body),
            "claudeCode" => h2_parse_claude_code(body),
            "chat" => h2_parse_chat(body),
            "agent" => h2_parse_agent(body),
            "appearance" => h2_parse_appearance(body),
            "graph" => h2_parse_graph(body),
            "compaction" => h2_parse_compaction(body),
            "models" => h2_parse_models(body),
            _ => unreachable!("section checked against SETTINGS_SECTIONS above"),
        }
        .map_err(h2_invalid)?;

        let record = self
            .inner
            .settings
            .load()
            .map_err(|e| SectionWriteError::App(AppError::Store(e.to_string())))?;

        match section {
            "chat" => {
                self.h2_gate_and_clamp_chat(&mut parsed, &record).await?;
            }
            "models" => {
                self.h2_gate_and_clamp_models(&mut parsed, &record).await?;
            }
            "appearance" => {
                if let Some(theme) = parsed.get("theme").and_then(Value::as_str) {
                    let theme = theme.to_string();
                    if !lh_core::themes::is_builtin_theme_id(&theme) {
                        let customs = lh_store::ThemeStore::new(&self.inner.config.data_dir).list();
                        if !customs.iter().any(|t| t.id == theme) {
                            let saved_theme = record
                                .0
                                .get("appearance")
                                .and_then(|a| a.get("theme"))
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            if saved_theme.as_deref() != Some(theme.as_str()) {
                                return Err(h2_invalid(format!("unknown theme \"{theme}\"")));
                            }
                            parsed.insert("theme".into(), Value::String("default".into()));
                        }
                    }
                }
            }
            "agent" => {
                self.h2_heal_agent_prompts(&mut parsed);
            }
            _ => {}
        }

        let mut next = record.0.clone();
        next.insert(section.to_string(), Value::Object(parsed));
        let next = lh_core::settings::Settings(next);
        self.inner
            .settings
            .save(&next)
            .map_err(|e| SectionWriteError::App(AppError::Store(e.to_string())))?;
        let stored = self
            .inner
            .settings
            .load()
            .map_err(|e| SectionWriteError::App(AppError::Store(e.to_string())))?;
        Ok(Value::Object(stored.0))
    }

    /// TS `validateChatSettings` + `clampChatLevel`
    /// (model-catalog.ts:263-281,357-363). DEV: the provider set and model
    /// lookup run over the sidecar catalog (`models()`), the H1 D67
    /// pattern extended to this section — chatgpt/subscription bridges
    /// are not ported.
    async fn h2_gate_and_clamp_chat(
        &self,
        parsed: &mut JsonMap<String, Value>,
        record: &lh_core::settings::Settings,
    ) -> Result<(), SectionWriteError> {
        let model_ref: Option<(String, String)> = parsed
            .get("model")
            .and_then(Value::as_object)
            .and_then(|m| {
                Some((
                    m.get("provider")?.as_str()?.to_string(),
                    m.get("id")?.as_str()?.to_string(),
                ))
            });
        let level = parsed
            .get("thinkingLevel")
            .and_then(Value::as_str)
            .map(str::to_string);
        if model_ref.is_none() && level.is_none() {
            return Ok(());
        }
        let catalog = self.models().await.map_err(SectionWriteError::App)?;
        if let Some((provider, id)) = &model_ref {
            let mut providers: Vec<String> = Vec::new();
            for entry in &catalog {
                if !providers.contains(&entry.provider) {
                    providers.push(entry.provider.clone());
                }
            }
            if !providers.contains(provider) {
                return Err(h2_invalid(format!(
                    "Unknown provider \"{provider}\" — configured: {}",
                    providers.join(", ")
                )));
            }
            if !catalog
                .iter()
                .any(|e| &e.provider == provider && &e.id == id)
            {
                return Err(h2_invalid(format!(
                    "No model \"{id}\" in the {provider} catalog"
                )));
            }
        }
        if let Some(level) = &level {
            let target = model_ref
                .clone()
                .or_else(|| record.model_slot("strong").map(|s| (s.provider, s.id)));
            if let Some((provider, id)) = target {
                if let Some(entry) = catalog
                    .iter()
                    .find(|e| e.provider == provider && e.id == id)
                {
                    let clamped = clamp_thinking_level(level, &entry.thinking_levels);
                    parsed.insert("thinkingLevel".into(), Value::String(clamped));
                }
            }
        }
        Ok(())
    }

    /// TS `validateModelsSettings` + `clampModelsLevels`
    /// (model-catalog.ts:288-350): unchanged saved slot pins skip the
    /// gate; every slot's pinned level clamps against its own model.
    async fn h2_gate_and_clamp_models(
        &self,
        parsed: &mut JsonMap<String, Value>,
        record: &lh_core::settings::Settings,
    ) -> Result<(), SectionWriteError> {
        fn slot_model_of(parsed: &JsonMap<String, Value>, name: &str) -> Option<(String, String)> {
            parsed
                .get(name)
                .and_then(|s| s.get("model"))
                .and_then(Value::as_object)
                .and_then(|m| {
                    Some((
                        m.get("provider")?.as_str()?.to_string(),
                        m.get("id")?.as_str()?.to_string(),
                    ))
                })
        }
        let needs_catalog = lh_core::settings::MODEL_SLOTS.iter().any(|name| {
            let Some(slot) = parsed.get(*name) else {
                return false;
            };
            let unchanged = record
                .model_slot(name)
                .is_some_and(|prev| Some((prev.provider, prev.id)) == slot_model_of(parsed, name));
            !unchanged || slot.get("thinkingLevel").is_some()
        });
        if !needs_catalog {
            return Ok(());
        }
        let catalog = self.models().await.map_err(SectionWriteError::App)?;
        let mut providers: Vec<String> = Vec::new();
        for entry in &catalog {
            if !providers.contains(&entry.provider) {
                providers.push(entry.provider.clone());
            }
        }
        for name in lh_core::settings::MODEL_SLOTS {
            let Some(slot) = parsed.get(name).cloned() else {
                continue;
            };
            let Some((provider, id)) = slot_model_of(parsed, name) else {
                continue;
            };
            let unchanged = record
                .model_slot(name)
                .is_some_and(|prev| prev.provider == provider && prev.id == id);
            if !unchanged {
                if !providers.contains(&provider) {
                    return Err(h2_invalid(format!(
                        "Unknown provider \"{provider}\" — configured: {}",
                        providers.join(", ")
                    )));
                }
                if !catalog.iter().any(|e| e.provider == provider && e.id == id) {
                    return Err(h2_invalid(format!(
                        "No model \"{id}\" in the {provider} catalog"
                    )));
                }
            }
            if let Some(level) = slot.get("thinkingLevel").and_then(Value::as_str) {
                let level = level.to_string();
                if let Some(entry) = catalog
                    .iter()
                    .find(|e| e.provider == provider && e.id == id)
                {
                    let clamped = clamp_thinking_level(&level, &entry.thinking_levels);
                    if let Some(slot_obj) = parsed.get_mut(name).and_then(Value::as_object_mut) {
                        slot_obj.insert("thinkingLevel".into(), Value::String(clamped));
                    }
                }
            }
        }
        Ok(())
    }

    /// TS orphan-heal (app/api/settings/[section]/route.ts:105-124): an
    /// ON prompt switch whose segment left the source tree or whose
    /// override file is gone drops to off inside the same write.
    fn h2_heal_agent_prompts(&self, parsed: &mut JsonMap<String, Value>) {
        let Some(prompts) = parsed.get("prompts").and_then(Value::as_object) else {
            return;
        };
        let segments = self.all_prompt_segment_paths();
        let dir = self.inner.config.data_dir.join("prompts");
        let orphans: Vec<String> = prompts
            .iter()
            .filter(|(path, on)| {
                **on == Value::Bool(true)
                    && (!segments.iter().any(|s| s == *path)
                        || lh_agent::read_prompt_override(&dir, path).is_none())
            })
            .map(|(path, _)| path.clone())
            .collect();
        if orphans.is_empty() {
            return;
        }
        let mut healed = prompts.clone();
        for path in &orphans {
            healed.shift_remove(path);
        }
        parsed.insert("prompts".into(), Value::Object(healed));
    }

    /// Whether the raw settings file's dictation routing is trustworthy
    /// (TS `readSettingsSnapshot` + `dictationRoutingValid`,
    /// `src/store/settings.ts:88-122`), so the settings GET can omit
    /// `dictationEngine` (invalid routing) vs emit `null` (valid routing,
    /// no selection). Mirrors the STT1 snapshot gate
    /// (`crate::stt::dictation_engine`); duplicated here because the
    /// gate helper is private to `stt.rs`.
    pub fn dictation_routing_valid(&self) -> bool {
        let file = self.inner.config.data_dir.join("settings.json");
        match std::fs::read(&file) {
            Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                Ok(raw) => lh_core::dictation::dictation_routing_valid(&raw),
                Err(_) => false,
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // TS `settingsAreAbsent`: the nearest existing ancestor
                // is a usable directory.
                let mut candidate = file.clone();
                loop {
                    if std::fs::symlink_metadata(&candidate).is_ok() {
                        return candidate != file
                            && std::fs::metadata(&candidate)
                                .map(|m| m.is_dir())
                                .unwrap_or(false);
                    }
                    match candidate.parent() {
                        Some(parent) => candidate = parent.to_path_buf(),
                        None => return false,
                    }
                }
            }
            Err(_) => false,
        }
    }
}

// ─── keys (GET/PUT/DELETE /api/keys) ────────────────────────────────────────
//
// TS: `src/server/keys.ts` + `src/core/auth-keys.ts`. DEV: the real-env
// set is read live from this process's environment per call (the task's
// H2 law; TS snapshots it at boot in `initAuthEnv`) — this process never
// writes keys into its own env, so live presence is the boot snapshot
// modulo test-time mutation. `LH_IGNORE_ENV_KEYS=1` hides env keys.
// DEV (provider table): `jobs.rs`'s provider table is module-private and
// jobs.rs is outside this batch's ownership, so the table is duplicated
// here from `core/auth-keys.ts` (same rows).

/// Curated key catalog metadata. TS: `AUTH_KEYS` (core/auth-keys.ts:32-69).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyInfo {
    pub id: String,
    pub label: String,
    pub description: String,
    pub docs_url: String,
}

/// One key status row. TS: `AuthKeyStatus` (core/auth-keys.ts:234-249).
/// `source` is `"env" | "file" | "none"`; `masked` is `null` when absent
/// (last-4 + length for ordinary keys, full redaction for the custom
/// endpoint's key).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyStatusRow {
    pub id: String,
    pub info: Option<KeyInfo>,
    pub present: bool,
    pub masked: Option<String>,
    pub source: String,
    pub shadowed_by_env: bool,
}

/// One provider-dropdown row. TS: `AuthProviderInfo`
/// (core/auth-keys.ts:80-86); `legacyEnvVar` is omitted when absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderKeyInfo {
    pub id: String,
    pub env_var: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub legacy_env_var: Option<String>,
    pub label: String,
}

const H2_CURATED_KEYS: [(&str, &str, &str, &str); 6] = [
    (
        "DEEPGRAM_API_KEY",
        "Deepgram",
        "Speech-to-text key for dictation — needs ≥ Member permission in the Deepgram console to mint tokens.",
        "https://console.deepgram.com/",
    ),
    (
        "TAVILY_API_KEY",
        "Tavily",
        "Web-search engine for the researcher sub-agent (AI-native search API). Setting the key activates it — no engine toggle needed.",
        "https://app.tavily.com/",
    ),
    (
        "BRAVE_API_KEY",
        "Brave Search",
        "Web-search engine for the researcher sub-agent — the alternative to Tavily. Setting the key activates it.",
        "https://brave.com/search/api/",
    ),
    (
        "EXA_API_KEY",
        "Exa",
        "Web-search engine for the researcher. Search requests use your Exa account and its pricing.",
        "https://dashboard.exa.ai/api-keys",
    ),
    (
        "FIRECRAWL_API_KEY",
        "Firecrawl",
        "Web-search engine for the researcher sub-agent — an alternative to Tavily and Brave. Setting the key activates it.",
        "https://www.firecrawl.dev/app/api-keys",
    ),
    (
        "OLLAMA_API_KEY",
        "Ollama",
        "Hosted web search at ollama.com — requires an Ollama API key. Setting it activates search, not local models.",
        "https://ollama.com/settings/keys",
    ),
];

/// TS `AUTH_PROVIDER_KEYS` (core/auth-keys.ts:108-145): (provider id,
/// env var, legacy env var, label). Duplicated from jobs.rs's private
/// table (see the section note above).
const H2_PROVIDER_KEYS: [(&str, &str, Option<&str>, &str); 36] = [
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

fn h2_env_keys_ignored() -> bool {
    std::env::var_os("LH_IGNORE_ENV_KEYS").is_some_and(|v| v == "1")
}

/// Live real-env presence (the env-wins snapshot, read per call).
fn h2_env_present(id: &str) -> bool {
    !h2_env_keys_ignored() && std::env::var_os(id).is_some()
}

fn h2_env_value(id: &str) -> Option<String> {
    if h2_env_keys_ignored() {
        return None;
    }
    std::env::var_os(id).map(|v| v.to_string_lossy().into_owned())
}

fn h2_is_provider_env_var(id: &str) -> bool {
    H2_PROVIDER_KEYS
        .iter()
        .any(|(_, env_var, legacy, _)| *env_var == id || *legacy == Some(id))
}

/// TS `maskKey` (core/auth-keys.ts:227-231).
fn h2_mask_key(value: &str) -> String {
    let v = h2_js_trim(value);
    if h2_js_len(v) <= 4 {
        format!("…{v}")
    } else {
        let tail: String = v
            .chars()
            .rev()
            .take(4)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        format!("…{tail}")
    }
}

/// TS `validateKeyShape` / `genericProviderKeyGuard`
/// (core/auth-keys.ts:186-222). Returns the trimmed value, or the TS
/// 400 string.
fn h2_validate_key_shape(id: &str, raw_value: &str) -> Result<String, String> {
    let value = h2_js_trim(raw_value);
    let no_ws = !value.chars().any(char::is_whitespace);
    let non_empty = |min: usize| -> Result<String, String> {
        if h2_js_len(value) >= min && no_ws {
            Ok(value.to_string())
        } else {
            Err(format!(
                "{id} must be at least {min} characters with no whitespace"
            ))
        }
    };
    if h2_is_provider_env_var(id) {
        return non_empty(12);
    }
    match id {
        "TAVILY_API_KEY" => {
            if value.starts_with("tvly-") {
                non_empty(20)
            } else {
                Err(format!(
                    "{id} must start with \"tvly-\" (Tavily's key format)"
                ))
            }
        }
        "BRAVE_API_KEY" | "DEEPGRAM_API_KEY" => non_empty(20),
        "EXA_API_KEY" | "OLLAMA_API_KEY" => non_empty(12),
        "FIRECRAWL_API_KEY" => {
            if value.starts_with("fc-") {
                non_empty(20)
            } else {
                Err(format!(
                    "{id} must start with \"fc-\" (Firecrawl's key format)"
                ))
            }
        }
        _ => Err(format!(
            "unknown key \"{id}\" (supported: {})",
            H2_CURATED_KEYS
                .iter()
                .map(|(id, _, _, _)| *id)
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

impl App {
    /// TS `isWritableAuthKey` (server/keys.ts:68-70): the curated
    /// catalog ∪ the model-provider env vars, minus the custom
    /// endpoint's reserved var and the custom binding record.
    pub fn is_writable_auth_key(&self, id: &str) -> bool {
        id != lh_store::auth_keys::CUSTOM_AUTH_BINDING
            && id != lh_store::auth_keys::CUSTOM_PROVIDER_ENV_VAR
            && (H2_CURATED_KEYS.iter().any(|(k, _, _, _)| *k == id) || h2_is_provider_env_var(id))
    }

    fn h2_key_row(
        &self,
        id: &str,
        file: &std::collections::BTreeMap<String, String>,
    ) -> KeyStatusRow {
        let env_value = if h2_env_present(id) {
            h2_env_value(id)
        } else {
            None
        };
        let file_value = file.get(id).cloned();
        let is_real_env = env_value.is_some();
        let live = env_value.clone().or_else(|| file_value.clone());
        let masked = live.as_ref().map(|v| {
            if id == lh_store::auth_keys::CUSTOM_PROVIDER_ENV_VAR {
                "••••".to_string()
            } else {
                format!("{} ({} chars)", h2_mask_key(v), h2_js_len(h2_js_trim(v)))
            }
        });
        KeyStatusRow {
            id: id.to_string(),
            info: H2_CURATED_KEYS.iter().find(|(k, _, _, _)| *k == id).map(
                |(i, label, description, docs_url)| KeyInfo {
                    id: i.to_string(),
                    label: label.to_string(),
                    description: description.to_string(),
                    docs_url: docs_url.to_string(),
                },
            ),
            present: live.is_some(),
            masked,
            source: if is_real_env {
                "env".to_string()
            } else if live.is_some() {
                "file".to_string()
            } else {
                "none".to_string()
            },
            shadowed_by_env: is_real_env && file_value.is_some() && env_value != file_value,
        }
    }

    /// The GET /api/keys rows. TS `resolveKeyStatuses`
    /// (server/keys.ts:138-173): every curated key (present or not),
    /// every file var (the custom binding record excluded; the
    /// custom-STT record is already excluded by the store projection),
    /// and present provider env vars (they never spam when absent).
    /// DEV: file-var order is the store's sorted projection, not file
    /// order.
    pub fn key_statuses(&self) -> Vec<KeyStatusRow> {
        let file = self.inner.auth.load();
        let mut ids: Vec<String> = Vec::new();
        let push = |id: &str, ids: &mut Vec<String>| {
            if !ids.iter().any(|existing| existing == id) {
                ids.push(id.to_string());
            }
        };
        for (id, _, _, _) in H2_CURATED_KEYS {
            push(id, &mut ids);
        }
        for id in file.keys() {
            if id != lh_store::auth_keys::CUSTOM_AUTH_BINDING {
                push(id, &mut ids);
            }
        }
        for (_, env_var, legacy, _) in H2_PROVIDER_KEYS {
            for var in [env_var, legacy.unwrap_or("")]
                .iter()
                .filter(|v| !v.is_empty())
            {
                if h2_env_present(var) || file.contains_key(*var) {
                    push(var, &mut ids);
                }
            }
        }
        let custom = lh_store::auth_keys::CUSTOM_PROVIDER_ENV_VAR;
        if h2_env_present(custom) || file.contains_key(custom) {
            push(custom, &mut ids);
        }
        ids.iter()
            .filter(|id| id.as_str() != lh_store::auth_keys::CUSTOM_AUTH_BINDING)
            .map(|id| self.h2_key_row(id, &file))
            .collect()
    }

    /// TS `providerKeyList` (server/keys.ts:76-78): every provider-key
    /// row sorted by provider id.
    pub fn provider_key_list(&self) -> Vec<ProviderKeyInfo> {
        let mut rows: Vec<ProviderKeyInfo> = H2_PROVIDER_KEYS
            .iter()
            .map(|(id, env_var, legacy, label)| ProviderKeyInfo {
                id: id.to_string(),
                env_var: env_var.to_string(),
                legacy_env_var: legacy.map(str::to_string),
                label: label.to_string(),
            })
            .collect();
        rows.sort_by(|a, b| a.id.cmp(&b.id));
        rows
    }

    /// Reflect a saved/deleted key into the sidecar env unless the real
    /// environment owns the name (env wins; a shadowed file value is
    /// persisted for later but never reflected — TS `saveKey`/`deleteKey`
    /// via the boot fill-gap record).
    async fn h2_reflect_key(&self, id: &str, value: Option<String>) {
        if h2_env_present(id) {
            return;
        }
        let _ = self.inner.pi.set_env(&[(id.to_string(), value)]).await;
    }

    /// Save one key (TS `saveKey`, server/keys.ts:215-228): shape gate
    /// first (400 strings via [`AppError::Invalid`]), then the file
    /// write (a corrupt auth file refuses as [`AppError::Store`] — the
    /// route maps it to the TS storage-unavailable 500), then the
    /// sidecar reflection unless the real env shadows the name. The
    /// returned row reports `shadowedByEnv` from env presence read at
    /// call time.
    pub async fn save_key(&self, id: &str, value: &str) -> Result<KeyStatusRow, AppError> {
        if id == lh_store::auth_keys::CUSTOM_PROVIDER_ENV_VAR
            || id == lh_store::auth_keys::CUSTOM_AUTH_BINDING
        {
            return Err(AppError::Invalid(
                "Use the custom endpoint editor".to_string(),
            ));
        }
        let trimmed = h2_validate_key_shape(id, value).map_err(AppError::Invalid)?;
        self.inner
            .auth
            .set(id, Some(trimmed.clone()))
            .map_err(|e| AppError::Store(e.to_string()))?;
        self.h2_reflect_key(id, Some(trimmed)).await;
        let file = self.inner.auth.load();
        Ok(self.h2_key_row(id, &file))
    }

    /// Remove one key (TS `deleteKey`, server/keys.ts:235-244):
    /// idempotent; the env copy is dropped only when the real env does
    /// not own the name. Returns the post-delete row (built directly
    /// for the id — a deleted provider var would otherwise have no row
    /// in the GET list; TS's `find(...)!` reads the same row while the
    /// fill-gap copy still existed).
    pub async fn delete_key(&self, id: &str) -> Result<KeyStatusRow, AppError> {
        if id == lh_store::auth_keys::CUSTOM_PROVIDER_ENV_VAR
            || id == lh_store::auth_keys::CUSTOM_AUTH_BINDING
        {
            return Err(AppError::Invalid(
                "Use the custom endpoint editor".to_string(),
            ));
        }
        self.inner
            .auth
            .set(id, None)
            .map_err(|e| AppError::Store(e.to_string()))?;
        self.h2_reflect_key(id, None).await;
        let file = self.inner.auth.load();
        Ok(self.h2_key_row(id, &file))
    }
}

// ─── model catalog (GET/POST /api/models) ───────────────────────────────────

/// TS `toModelDto` (server/model-catalog.ts:178-195): the client-safe
/// picker row. Cost and limits are null for the claude-code alias;
/// cost is also null for the custom endpoint.
fn h2_model_dto(model: &ModelInfo) -> Value {
    const CLAUDE_CODE_PROVIDER: &str = "claude-code";
    const CUSTOM_PROVIDER_ID: &str = "custom";
    let cost = if model.provider == CLAUDE_CODE_PROVIDER || model.provider == CUSTOM_PROVIDER_ID {
        Value::Null
    } else {
        match &model.cost {
            Some(cost) => json!({
                "input": cost.input,
                "output": cost.output,
                "cacheRead": cost.cache_read,
                "cacheWrite": cost.cache_write,
            }),
            None => Value::Null,
        }
    };
    json!({
        "id": model.id,
        "name": model.name.clone().unwrap_or_else(|| model.id.clone()),
        "provider": model.provider,
        "reasoning": model.reasoning,
        "input": model.input,
        "supportedLevels": model.thinking_levels,
        "cost": cost,
        "contextWindow": if model.provider == CLAUDE_CODE_PROVIDER { Value::Null } else { model.context_window.map(Value::from).unwrap_or(Value::Null) },
        "maxTokens": if model.provider == CLAUDE_CODE_PROVIDER { Value::Null } else { model.max_tokens.map(Value::from).unwrap_or(Value::Null) },
    })
}

fn h2_role_slot(role: &str) -> &'static str {
    match role {
        "visualMaker" => "vision",
        "researcher" | "demoBuilder" | "extractor" | "auditor" => "cheap",
        _ => "strong",
    }
}

impl App {
    /// The picker payload (TS `modelCatalogHttp`,
    /// server/model-catalog.ts:240-250): keyed providers' models as
    /// DTOs (sorted by provider then id), the strong-slot defaults,
    /// resolved role pins and slot pins, and the provider rows sorted
    /// by id. Key presence reads the main process (jobs'
    /// `provider_key_present`: file/env via the auth store, the custom
    /// endpoint's readiness, the claude-code enable switch) — the same
    /// truth the turn gates use. DEV: the chatgpt/subscription bridge
    /// models are not ported (their provider rows report disconnected,
    /// as in the jobs seam), and the sidecar catalog is the static
    /// builtin (see `refresh_model_catalog`).
    pub async fn model_catalog_http(&self) -> Result<Value, AppError> {
        let settings = self.inner.settings.load().unwrap_or_default();
        // Provider rows (TS catalogProviders, model-catalog.ts:152-168).
        let mut providers: Vec<Value> = Vec::new();
        let mut keyed: std::collections::HashSet<String> = std::collections::HashSet::new();
        let push_provider = |id: &str,
                             env_var: &str,
                             keyed: &mut std::collections::HashSet<String>,
                             providers: &mut Vec<Value>| {
            let present = crate::jobs::provider_key_present(self, id);
            if present {
                keyed.insert(id.to_string());
            }
            providers.push(json!({ "id": id, "envVar": env_var, "keyPresent": present }));
        };
        for (id, env_var, _, _) in H2_PROVIDER_KEYS {
            push_provider(id, env_var, &mut keyed, &mut providers);
        }
        push_provider("chatgpt", "", &mut keyed, &mut providers);
        push_provider("claude-code", "", &mut keyed, &mut providers);
        push_provider(
            "github-copilot-subscription",
            "",
            &mut keyed,
            &mut providers,
        );
        push_provider("xai-subscription", "", &mut keyed, &mut providers);
        let custom_usable = settings
            .custom_provider()
            .is_some_and(|cp| !cp.base_url.is_empty());
        if custom_usable {
            push_provider(
                "custom",
                lh_store::auth_keys::CUSTOM_PROVIDER_ENV_VAR,
                &mut keyed,
                &mut providers,
            );
        }
        providers.sort_by(|a, b| {
            let ka = a.get("id").and_then(Value::as_str).unwrap_or("");
            let kb = b.get("id").and_then(Value::as_str).unwrap_or("");
            ka.cmp(kb)
        });

        let mut models: Vec<ModelInfo> = self
            .models()
            .await?
            .into_iter()
            .filter(|m| keyed.contains(&m.provider))
            .collect();
        models.sort_by(|a, b| a.provider.cmp(&b.provider).then_with(|| a.id.cmp(&b.id)));
        let models: Vec<Value> = models.iter().map(h2_model_dto).collect();

        // defaults: the strong slot verbatim (TS catalogDefaults).
        let defaults = match settings.model_slot("strong") {
            Some(slot) => {
                let mut obj = json!({
                    "model": { "provider": slot.provider, "id": slot.id },
                });
                if let Some(level) = slot.thinking_level {
                    obj["thinkingLevel"] = Value::String(level);
                }
                obj
            }
            None => Value::Null,
        };
        // rolePins: override → role slot, field independent.
        let mut role_pins = JsonMap::new();
        for role in lh_core::settings::BACKGROUND_MODEL_ROLES {
            let slot = settings.model_slot(h2_role_slot(role));
            let over = settings.role_override(role);
            let model = over
                .as_ref()
                .and_then(|o| o.model.clone())
                .or_else(|| slot.as_ref().map(|s| (s.provider.clone(), s.id.clone())));
            let pin = match model {
                None => Value::Null,
                Some((provider, id)) => {
                    let mut obj = json!({ "model": { "provider": provider, "id": id } });
                    let level = over
                        .as_ref()
                        .and_then(|o| o.thinking_level.clone())
                        .or_else(|| slot.as_ref().and_then(|s| s.thinking_level.clone()));
                    if let Some(level) = level {
                        obj["thinkingLevel"] = Value::String(level);
                    }
                    obj
                }
            };
            role_pins.insert(role.to_string(), pin);
        }
        // slots: resolved pins incl. cacheRetention (TS catalogSlots).
        let mut slots = JsonMap::new();
        for name in lh_core::settings::MODEL_SLOTS {
            let pin = match settings.model_slot(name) {
                None => Value::Null,
                Some(slot) => {
                    let mut obj = json!({
                        "model": { "provider": slot.provider, "id": slot.id },
                    });
                    if let Some(level) = slot.thinking_level {
                        obj["thinkingLevel"] = Value::String(level);
                    }
                    let retention = settings
                        .0
                        .get("models")
                        .and_then(|m| m.get(name))
                        .and_then(|s| s.get("cacheRetention"))
                        .and_then(Value::as_str)
                        .filter(|r| ["none", "short", "long"].contains(r));
                    if let Some(retention) = retention {
                        obj["cacheRetention"] = Value::String(retention.to_string());
                    }
                    obj
                }
            };
            slots.insert(name.to_string(), pin);
        }

        Ok(json!({
            "models": models,
            "defaults": defaults,
            "rolePins": role_pins,
            "slots": slots,
            "providers": providers,
        }))
    }

    /// Manual catalog refresh (TS `POST /api/models` →
    /// `refreshModelCatalog`, server/remote-model-catalog.ts:255-259).
    /// DEV: the sidecar's catalog is pi-ai's static builtin — there is
    /// no pi.dev shard overlay to import in this build, so a refresh
    /// re-calls `models.list`, replaces the cached price catalog, and
    /// honestly reports `"unchanged"` (or `"no-providers"` when no
    /// provider-keyed provider is configured, mirroring TS's empty
    /// configured set).
    pub async fn refresh_model_catalog(&self) -> Result<String, AppError> {
        let configured = H2_PROVIDER_KEYS
            .iter()
            .any(|(id, _, _, _)| crate::jobs::provider_key_present(self, id));
        if !configured {
            return Ok("no-providers".to_string());
        }
        let models = self.models().await?;
        let priced = Arc::new(PriceCatalog::from_models(&models));
        *self.inner.catalog.lock().unwrap() = Some(priced);
        Ok("unchanged".to_string())
    }
}

// ─── prompt segments (GET/PUT/DELETE /api/settings/prompts) ─────────────────

/// One effective prompt segment view. TS: `PromptSegmentInfo`
/// (core/prompt-segments.ts) — path, both texts, the effective switch
/// state (switch on AND override file present), and shared-ness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptSegmentInfo {
    pub path: String,
    pub source_text: String,
    pub override_text: Option<String>,
    pub enabled: bool,
    pub shared: bool,
}

/// A prompt-override IO refusal (the route maps these to the TS 400s /
/// 500).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PromptOverrideError {
    #[error("invalid segment path")]
    InvalidPath,
    #[error("\"{path}\" is not a current source segment")]
    NotCurrent {
        path: String,
        supported: Vec<String>,
    },
    #[error("{0}")]
    Io(String),
}

/// The DELETE outcome (TS route body minus `path`, which the route
/// echoes): the file deletion is idempotent, so `deleted` is always
/// true (the TS literal); `switch_cleared` reports whether an on-switch
/// went off with the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptOverrideDelete {
    pub deleted: bool,
    pub switch_cleared: bool,
}

impl App {
    fn h2_prompt_dir(&self) -> PathBuf {
        self.inner.config.data_dir.join("prompts")
    }

    /// Every current source segment path across the three agents,
    /// sorted. TS `allSegmentPaths` (agent/prompt-segments.ts:128-134).
    pub fn all_prompt_segment_paths(&self) -> Vec<String> {
        let mut set = std::collections::BTreeSet::new();
        for kind in [
            lh_agent::AgentKind::Prober,
            lh_agent::AgentKind::Teacher,
            lh_agent::AgentKind::Practice,
        ] {
            for segment in lh_agent::source_segments(kind) {
                set.insert(segment.path);
            }
        }
        set.into_iter().collect()
    }

    /// TS `isValidSegmentPath` (core/prompt-segments.ts:45-50) — the
    /// mirror-layout grammar the routes check before any body law.
    pub fn prompt_segment_path_valid(&self, path: &str) -> bool {
        lh_agent::is_valid_segment_path(path)
    }

    /// The effective segment view for one agent kind
    /// (`"prober" | "teacher" | "practice"`). TS
    /// `effectivePromptSegments` (agent/prompt-segments.ts:105-125).
    pub fn prompt_segments(&self, kind: &str) -> Vec<PromptSegmentInfo> {
        let agent_kind = match kind {
            "prober" => lh_agent::AgentKind::Prober,
            "teacher" => lh_agent::AgentKind::Teacher,
            "practice" => lh_agent::AgentKind::Practice,
            _ => return Vec::new(),
        };
        let settings = self.inner.settings.load().unwrap_or_default();
        let switches = settings
            .0
            .get("agent")
            .and_then(|a| a.get("prompts"))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let dir = self.h2_prompt_dir();
        lh_agent::source_segments(agent_kind)
            .iter()
            .map(|segment| {
                let override_text = lh_agent::read_prompt_override(&dir, &segment.path);
                PromptSegmentInfo {
                    path: segment.path.clone(),
                    source_text: segment.source.to_string(),
                    enabled: switches.get(&segment.path) == Some(&Value::Bool(true))
                        && override_text.is_some(),
                    shared: segment.path == "system-prompt.md"
                        || segment.path.starts_with("shared/"),
                    override_text,
                }
            })
            .collect()
    }

    /// Write one override file (TS route: validity + current-segment
    /// laws, then `promptOverrides.writeOverride`). The switch is NOT
    /// touched here — it lives in `agent.prompts` (the agent section
    /// write). DEV: a plain fs write (the store's atomic writer is
    /// crate-private to lh-store); parent dirs are created.
    pub fn write_prompt_override(
        &self,
        segment: &str,
        text: &str,
    ) -> Result<(), PromptOverrideError> {
        if !lh_agent::is_valid_segment_path(segment) {
            return Err(PromptOverrideError::InvalidPath);
        }
        let supported = self.all_prompt_segment_paths();
        if !supported.iter().any(|p| p == segment) {
            return Err(PromptOverrideError::NotCurrent {
                path: segment.to_string(),
                supported,
            });
        }
        let mut file = self.h2_prompt_dir();
        for part in segment.split('/') {
            file.push(part);
        }
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).map_err(|e| PromptOverrideError::Io(e.to_string()))?;
        }
        std::fs::write(&file, text).map_err(|e| PromptOverrideError::Io(e.to_string()))
    }

    /// Delete one override: clear the record's switch FIRST, then
    /// unlink (crash-safe order, TS route contract). Idempotent.
    pub fn delete_prompt_override(
        &self,
        segment: &str,
    ) -> Result<PromptOverrideDelete, PromptOverrideError> {
        if !lh_agent::is_valid_segment_path(segment) {
            return Err(PromptOverrideError::InvalidPath);
        }
        let mut record = self
            .inner
            .settings
            .load()
            .map_err(|e| PromptOverrideError::Io(e.to_string()))?;
        let had_switch = record
            .0
            .get("agent")
            .and_then(|a| a.get("prompts"))
            .and_then(|p| p.get(segment))
            == Some(&Value::Bool(true));
        let has_switch = record
            .0
            .get("agent")
            .and_then(|a| a.get("prompts"))
            .and_then(|p| p.as_object())
            .is_some_and(|p| p.contains_key(segment));
        if has_switch {
            if let Some(prompts) = record
                .0
                .get_mut("agent")
                .and_then(Value::as_object_mut)
                .and_then(|a| a.get_mut("prompts"))
                .and_then(Value::as_object_mut)
            {
                prompts.shift_remove(segment);
            }
            self.inner
                .settings
                .save(&record)
                .map_err(|e| PromptOverrideError::Io(e.to_string()))?;
        }
        let mut file = self.h2_prompt_dir();
        for part in segment.split('/') {
            file.push(part);
        }
        // TS `deleteOverride` swallows unlink failures (absent = done).
        let _ = std::fs::remove_file(&file);
        Ok(PromptOverrideDelete {
            deleted: true,
            switch_cleared: had_switch,
        })
    }
}

// ─── search status (GET /api/search) ────────────────────────────────────────

impl App {
    /// `{available, engine, reason}` — never a key. TS `searchStatus`
    /// (server/search.ts:281-287) over the live provider resolution:
    /// a pinned engine wins but must be keyed (never falls back);
    /// unpinned → the first keyed engine in preference order.
    pub fn search_status(&self) -> Value {
        let settings = self.inner.settings.load().unwrap_or_default();
        let pinned = settings
            .0
            .get("agent")
            .and_then(|a| a.get("search"))
            .and_then(|s| s.get("engine"))
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(provider) = crate::search::live_search_provider(self) {
            let id = provider.id().to_string();
            let reason = if pinned.is_some() {
                format!("search engine: {id} (chosen)")
            } else {
                format!("search engine: {id} (auto)")
            };
            return json!({ "available": true, "engine": id, "reason": reason });
        }
        let reason = match &pinned {
            Some(id) => {
                let env_var = crate::search::SEARCH_ENGINES
                    .iter()
                    .find(|(eid, _, _)| eid == id)
                    .map(|(_, _, env)| *env)
                    .unwrap_or("undefined");
                format!(
                    "search engine is set to \"{id}\" but its API key is missing — set the {env_var} key"
                )
            }
            None => "no search engine configured — set a Tavily, Brave, Exa, Firecrawl, or Ollama search API key"
                .to_string(),
        };
        json!({ "available": false, "engine": null, "reason": reason })
    }
}

// ─── claude-code installation (GET /api/claude-code) ────────────────────────

/// TS `CLAUDE_CODE_MINIMUM_VERSION` (core/contracts/claude-code.ts:12).
const H2_CLAUDE_CODE_MINIMUM: [u64; 3] = [2, 1, 259];

/// Executable claude binary candidates: PATH entries then the known
/// install dirs (TS `getClaudeBinaryCandidates`,
/// agent/claude-code/binary.ts:50-126, POSIX spec; the Windows spec
/// mirrors the same shape with `claude.exe`).
fn h2_claude_binary_candidates() -> Vec<PathBuf> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(""));
    #[cfg(windows)]
    let (names, known_dirs): (Vec<&str>, Vec<PathBuf>) = {
        let local_app_data = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join("AppData").join("Local"));
        let scoop = std::env::var_os("SCOOP")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join("scoop"));
        let app_data = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"));
        let npm_prefix = std::env::var_os("npm_config_prefix")
            .map(PathBuf::from)
            .unwrap_or_else(|| app_data.join("npm"));
        (
            vec!["claude.exe"],
            vec![
                home.join(".local").join("bin"),
                home.join(".claude").join("local"),
                local_app_data
                    .join("Microsoft")
                    .join("WinGet")
                    .join("Links"),
                scoop.join("shims"),
                npm_prefix.clone(),
                npm_prefix
                    .join("node_modules")
                    .join("@anthropic-ai")
                    .join("claude-code")
                    .join("bin"),
            ],
        )
    };
    #[cfg(not(windows))]
    let (names, known_dirs): (Vec<&str>, Vec<PathBuf>) = {
        let npm_bin = std::env::var_os("npm_config_prefix")
            .map(|p| PathBuf::from(p).join("bin"))
            .unwrap_or_else(|| home.join(".npm-global").join("bin"));
        let mut dirs = vec![
            home.join(".local").join("bin"),
            home.join(".claude").join("local"),
            npm_bin,
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
        ];
        if let Some(user) = std::env::var_os("USER") {
            if !user.is_empty() {
                dirs.push(
                    PathBuf::from("/etc/profiles/per-user")
                        .join(&user)
                        .join("bin"),
                );
            }
        }
        dirs.push(home.join(".nix-profile").join("bin"));
        dirs.push(PathBuf::from("/run/current-system/sw/bin"));
        (vec!["claude"], dirs)
    };
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    let path_dirs: Vec<PathBuf> = std::env::split_paths(&path_var)
        .filter(|d| !d.as_os_str().is_empty())
        .collect();
    let is_executable = |p: &std::path::Path| -> bool {
        let Ok(meta) = std::fs::metadata(p) else {
            return false;
        };
        if !meta.is_file() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            true
        }
    };
    let mut out: Vec<PathBuf> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for name in &names {
        for dir in path_dirs.iter().chain(known_dirs.iter()) {
            let base = if dir.is_absolute() {
                dir.clone()
            } else {
                cwd.join(dir)
            };
            let candidate = base.join(name);
            let key = candidate.to_string_lossy().into_owned();
            if seen.contains(&key) || !is_executable(&candidate) {
                continue;
            }
            seen.insert(key);
            out.push(candidate);
        }
    }
    out
}

/// Parse a `--version` banner: `^(?:claude )?(\d+)\.(\d+)\.(\d+)(?:\.\d+)?(?: \(Claude Code\))?$`
/// over the trimmed output (installation.ts:57).
fn h2_parse_claude_version(output: &str) -> Option<[u64; 3]> {
    let trimmed = h2_js_trim(output);
    let rest = trimmed.strip_prefix("claude ").unwrap_or(trimmed);
    let rest = rest.strip_suffix(" (Claude Code)").unwrap_or(rest);
    let mut parts = [0u64; 3];
    let mut consumed = 0usize;
    for (i, part) in parts.iter_mut().enumerate() {
        let numbers_end = rest[consumed..]
            .find(|c: char| !(c.is_ascii_digit()))
            .map(|idx| consumed + idx)
            .unwrap_or(rest.len());
        let digits = &rest[consumed..numbers_end];
        if digits.is_empty() || digits.len() > 18 {
            return None;
        }
        *part = digits.parse().ok()?;
        consumed = numbers_end;
        if i < 2 {
            if rest[consumed..].starts_with('.') {
                consumed += 1;
                if consumed >= rest.len() {
                    return None;
                }
            } else {
                return None;
            }
        }
    }
    // Optional fourth numeric component, then the end.
    if consumed < rest.len() {
        if !rest[consumed..].starts_with('.') {
            return None;
        }
        consumed += 1;
        let start = consumed;
        while consumed < rest.len() && rest.as_bytes()[consumed].is_ascii_digit() {
            consumed += 1;
        }
        if consumed == start {
            return None;
        }
    }
    if consumed != rest.len() {
        return None;
    }
    Some(parts)
}

impl App {
    /// The explicit app-wide claude-code opt-in (TS `claudeCodeEnabled`,
    /// server/claude-code-config.ts:6-8).
    pub fn claude_code_enabled(&self) -> bool {
        let settings = self.inner.settings.load().unwrap_or_default();
        settings
            .0
            .get("claudeCode")
            .and_then(|c| c.get("enabled"))
            .and_then(Value::as_bool)
            == Some(true)
    }

    /// Installation/version only (TS `inspectClaudeInstallation`,
    /// agent/claude-code/installation.ts:76-81): probe each candidate
    /// with `--version` (5s, no shell, 4 KiB cap, tmp cwd, the desktop
    /// secrets stripped from the child env) and report the first
    /// version meeting the minimum, else the best outdated one, else
    /// `version-unchecked` (candidates existed) / `not-found`.
    pub async fn claude_code_status(&self) -> Value {
        let minimum = H2_CLAUDE_CODE_MINIMUM;
        let minimum_str = format!("{}.{}.{}", minimum[0], minimum[1], minimum[2]);
        let candidates = h2_claude_binary_candidates();
        let mut seen_any = false;
        let mut best_outdated: Option<([u64; 3], String)> = None;
        for binary in &candidates {
            seen_any = true;
            let output = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                tokio::process::Command::new(binary)
                    .arg("--version")
                    .current_dir(std::env::temp_dir())
                    .env_remove("LH_DESKTOP_API_SECRET")
                    .env_remove("LH_DESKTOP_SERVER")
                    .kill_on_drop(true)
                    .output(),
            )
            .await;
            let Ok(Ok(out)) = output else {
                continue;
            };
            if !out.status.success() || out.stdout.len() > 4096 {
                continue;
            }
            let text = String::from_utf8_lossy(&out.stdout);
            let Some(parts) = h2_parse_claude_version(&text) else {
                continue;
            };
            let version = format!("{}.{}.{}", parts[0], parts[1], parts[2]);
            if parts >= minimum {
                return json!({
                    "state": "meets-minimum",
                    "version": version,
                    "minimumVersion": minimum_str,
                });
            }
            let better = match &best_outdated {
                None => true,
                Some((best, _)) => parts > *best,
            };
            if better {
                best_outdated = Some((parts, version));
            }
        }
        if let Some((_, version)) = best_outdated {
            return json!({
                "state": "update-required",
                "version": version,
                "minimumVersion": minimum_str,
            });
        }
        json!({
            "state": if seen_any { "version-unchecked" } else { "not-found" },
            "version": null,
            "minimumVersion": minimum_str,
        })
    }
}

// ─── custom provider (GET/POST/PATCH/DELETE /api/custom-provider) ───────────
//
// TS: `src/server/custom-provider-http.ts` (snapshot/etag, authorized
// mutation flow, commit pair publication) + `discoverModels`/`extractModels`
// (`src/server/custom-provider.ts:129-259`) + `parseCustomModelOverridesBody`
// (`src/server/settings-body.ts:496-528`). The lh-http route owns the
// transport laws (trusted-origin authorization, content-type, the 64 KiB
// body bound, JSON syntax) and passes the parsed body + If-Match here;
// this module owns snapshot/commit/discovery. DEV: discover + extract
// live here as private helpers (lh-core's custom-provider module is a
// later-wave home; see the batch report). DEV (etag): the digest is a
// plain SHA-256 hex of the same `[cp, binding, readable]` tuple TS
// HMACs with its per-process secret — the value is an opaque
// optimistic-concurrency token either way.

/// A custom-provider mutation refusal carrying the TS status + exact
/// `{error}` string.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{error}")]
pub struct CustomProviderFailure {
    pub status: u16,
    pub error: String,
}

impl CustomProviderFailure {
    fn new(status: u16, error: impl Into<String>) -> Self {
        Self {
            status,
            error: error.into(),
        }
    }
    fn bad(error: impl Into<String>) -> Self {
        Self::new(400, error)
    }
}

const H2_CP_STALE: &str =
    "Custom configuration or credentials changed. Reload configuration and retry.";
const H2_CP_SAVE_FAILED: &str =
    "Unable to save custom configuration. Reload configuration and retry.";
const H2_CP_UNAVAILABLE: &str =
    "Custom authorization storage is unavailable. No changes were saved.";

use lh_core::custom_provider_auth::CustomAuthBinding;
use lh_core::settings::{CustomModel, CustomModelOverride, CustomProviderSettings};

/// TS `CustomAuthState` (`server/custom-provider-auth.ts:9-15`) as the
/// HTTP snapshot reads it (no required-config gate).
#[derive(Debug, Clone, PartialEq)]
struct H2CpAuth {
    readable: bool,
    binding: Option<CustomAuthBinding>,
    file_key: Option<String>,
    key: Option<String>,
    source: &'static str,
}

struct H2CpSnapshot {
    cp: Option<CustomProviderSettings>,
    auth: H2CpAuth,
    etag: String,
}

/// The sanitized `customProvider` section object (TS record shape), via
/// the core setter's emission law; `null` when no section is configured.
fn h2_cp_section_value(cp: Option<&CustomProviderSettings>) -> Value {
    let Some(cp) = cp else {
        return Value::Null;
    };
    let mut settings = lh_core::settings::Settings::default();
    settings.set_custom_provider(Some(cp));
    settings
        .0
        .get("customProvider")
        .cloned()
        .unwrap_or(Value::Null)
}

fn h2_cp_model_value(model: &CustomModel) -> Value {
    let mut obj = JsonMap::new();
    obj.insert("id".into(), Value::String(model.id.clone()));
    if model.image {
        obj.insert("image".into(), Value::Bool(true));
    }
    if model.reasoning {
        obj.insert("reasoning".into(), Value::Bool(true));
    }
    if let Some(context) = model.context {
        obj.insert("context".into(), Value::from(context));
    }
    if let Some(max_tokens) = model.max_tokens {
        obj.insert("maxTokens".into(), Value::from(max_tokens));
    }
    Value::Object(obj)
}

fn h2_cp_overrides_value(
    overrides: &std::collections::BTreeMap<String, CustomModelOverride>,
) -> Value {
    let mut out = JsonMap::new();
    for (id, pin) in overrides {
        let mut obj = JsonMap::new();
        if let Some(context) = pin.context {
            obj.insert("context".into(), Value::from(context));
        }
        if let Some(max_tokens) = pin.max_tokens {
            obj.insert("maxTokens".into(), Value::from(max_tokens));
        }
        if let Some(reasoning) = pin.reasoning {
            obj.insert("reasoning".into(), Value::Bool(reasoning));
        }
        if !obj.is_empty() {
            out.insert(id.clone(), Value::Object(obj));
        }
    }
    Value::Object(out)
}

/// TS `parseModelIds` (core/settings.ts:287-291) through the core
/// accessor's law (string splits on whitespace/commas, arrays keep
/// string items; trimmed, deduped first-wins).
fn h2_parse_model_ids(raw: Option<&Value>) -> Vec<String> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    let mut probe = lh_core::settings::Settings::default();
    let mut section = JsonMap::new();
    section.insert("manualModels".into(), raw.clone());
    probe
        .0
        .insert("customProvider".into(), Value::Object(section));
    probe
        .custom_provider()
        .map(|cp| cp.manual_models)
        .unwrap_or_default()
}

/// TS `sanitizeCustomModelOverrides(parsed, liveIds)`
/// (core/settings.ts:733-747 region): keep only live ids (when given)
/// and non-empty pins; token pins were already floor-checked by the
/// strict body parser, so this re-applies the pin floor only.
fn h2_sanitize_overrides_pruned(
    parsed: &std::collections::BTreeMap<String, CustomModelOverride>,
    live_ids: Option<&[String]>,
) -> std::collections::BTreeMap<String, CustomModelOverride> {
    let mut out = std::collections::BTreeMap::new();
    for (id, pin) in parsed {
        if let Some(live) = live_ids {
            if !live.iter().any(|l| l == id) {
                continue;
            }
        }
        let cleaned = CustomModelOverride {
            reasoning: pin.reasoning,
            context: pin.context.map(|c| c.max(1)),
            max_tokens: pin.max_tokens.map(|t| t.max(1)),
        };
        if cleaned.reasoning.is_some() || cleaned.context.is_some() || cleaned.max_tokens.is_some()
        {
            out.insert(id.clone(), cleaned);
        }
    }
    out
}

/// TS `parseCustomModelOverridesBody` (settings-body.ts:496-528):
/// strict whole-map validation, replace-whole.
fn h2_parse_overrides_body(
    body: &JsonMap<String, Value>,
) -> Result<std::collections::BTreeMap<String, CustomModelOverride>, CustomProviderFailure> {
    let Some(map) = body.get("overrides").and_then(Value::as_object) else {
        return Err(CustomProviderFailure::bad(
            "overrides must be a { modelId: { context?, maxTokens?, reasoning? } } map",
        ));
    };
    let mut out = std::collections::BTreeMap::new();
    for (key, value) in map {
        let id = h2_js_trim(key);
        if id.is_empty() {
            return Err(CustomProviderFailure::bad(
                "override keys must be non-empty model ids",
            ));
        }
        let Some(entry) = value.as_object() else {
            return Err(CustomProviderFailure::bad(format!(
                "override for {id} must be an object"
            )));
        };
        let mut pin = CustomModelOverride::default();
        for field in ["context", "maxTokens"] {
            let Some(v) = entry.get(field) else {
                continue;
            };
            let valid = v
                .as_f64()
                .filter(|n| n.is_finite() && n.fract() == 0.0 && *n >= 1.0)
                .map(|n| n as u64);
            let Some(tokens) = valid else {
                return Err(CustomProviderFailure::bad(format!(
                    "{field} for {id} must be a whole number of tokens at least 1"
                )));
            };
            if field == "context" {
                pin.context = Some(tokens);
            } else {
                pin.max_tokens = Some(tokens);
            }
        }
        if let Some(reasoning) = entry.get("reasoning") {
            let Some(b) = reasoning.as_bool() else {
                return Err(CustomProviderFailure::bad(format!(
                    "reasoning for {id} must be true or false"
                )));
            };
            pin.reasoning = Some(b);
        }
        out.insert(id.to_string(), pin);
    }
    Ok(out)
}

// ─── discovery (TS discoverModels/extractModels, custom-provider.ts) ───────

struct H2Discover {
    ok: bool,
    models: Vec<CustomModel>,
    error: String,
    status: Option<u16>,
    fatal: bool,
}

enum H2ExtractError {
    NotList,
    TooMany,
}

fn h2_is_record(v: &Value) -> bool {
    v.is_object()
}

fn h2_detect_image(row: &JsonMap<String, Value>) -> bool {
    let architecture = row.get("architecture").and_then(Value::as_object);
    let candidates: [Option<&Value>; 5] = [
        architecture.and_then(|a| a.get("input_modalities")),
        row.get("input_modalities"),
        row.get("modalities"),
        row.get("supported_modalities"),
        row.get("capabilities"),
    ];
    candidates.iter().any(|c| {
        c.and_then(Value::as_array).is_some_and(|list| {
            list.iter().filter_map(Value::as_str).any(|v| {
                let lower = v.to_lowercase();
                lower.contains("image") || lower.contains("vision")
            })
        })
    })
}

fn h2_detect_reasoning(row: &JsonMap<String, Value>) -> bool {
    for key in ["reasoning", "supports_reasoning", "thinking"] {
        if row.get(key) == Some(&Value::Bool(true)) {
            return true;
        }
    }
    let architecture = row.get("architecture").and_then(Value::as_object);
    let candidates: [Option<&Value>; 4] = [
        row.get("supported_parameters"),
        row.get("capabilities"),
        row.get("tags"),
        architecture.and_then(|a| a.get("output_modalities")),
    ];
    candidates.iter().any(|c| {
        c.and_then(Value::as_array).is_some_and(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .any(|v| v.to_lowercase().contains("reasoning") || v.to_lowercase() == "thinking")
        })
    })
}

fn h2_first_positive(row: &JsonMap<String, Value>, keys: &[&str]) -> Option<u64> {
    for key in keys {
        if let Some(v) = row.get(*key).and_then(Value::as_f64) {
            if v.is_finite() && v.fract() == 0.0 && v > 0.0 {
                return Some(v as u64);
            }
        }
    }
    None
}

/// TS `extractModels` (custom-provider.ts:233-259): rows from a bare
/// array / `{data}` / `{models}`; dedupe by id (later wins); sorted.
fn h2_extract_models(body: &Value) -> Result<Vec<CustomModel>, H2ExtractError> {
    const CONTEXT_KEYS: [&str; 7] = [
        "max_input_tokens",
        "context_length",
        "context_window",
        "max_context",
        "n_ctx",
        "max_seq_len",
        "max_position_embeddings",
    ];
    let rows: &Vec<Value> = match body {
        Value::Array(list) => list,
        Value::Object(map) => {
            if let Some(data) = map.get("data").and_then(Value::as_array) {
                data
            } else if let Some(models) = map.get("models").and_then(Value::as_array) {
                models
            } else {
                return Err(H2ExtractError::NotList);
            }
        }
        _ => return Err(H2ExtractError::NotList),
    };
    if rows.len() > 10_000 {
        return Err(H2ExtractError::TooMany);
    }
    let mut by_id: std::collections::BTreeMap<String, CustomModel> =
        std::collections::BTreeMap::new();
    for row in rows {
        if let Some(text) = row.as_str() {
            if !h2_js_trim(text).is_empty() {
                by_id.insert(
                    text.to_string(),
                    CustomModel {
                        id: text.to_string(),
                        ..Default::default()
                    },
                );
            }
            continue;
        }
        if h2_is_record(row)
            && row
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| !h2_js_trim(id).is_empty())
        {
            let row_obj = row.as_object().unwrap();
            let id = row_obj
                .get("id")
                .and_then(Value::as_str)
                .unwrap()
                .to_string();
            let mut model = CustomModel {
                id: id.clone(),
                ..Default::default()
            };
            if h2_detect_image(row_obj) {
                model.image = true;
            }
            if h2_detect_reasoning(row_obj) {
                model.reasoning = true;
            }
            let empty = JsonMap::new();
            let limit = row_obj
                .get("limit")
                .and_then(Value::as_object)
                .unwrap_or(&empty);
            let context = h2_first_positive(row_obj, &CONTEXT_KEYS)
                .or_else(|| {
                    row_obj
                        .get("meta")
                        .and_then(Value::as_object)
                        .and_then(|m| h2_first_positive(m, &["n_ctx"]))
                })
                .or_else(|| h2_first_positive(limit, &["context"]));
            if let Some(context) = context {
                model.context = Some(context);
            }
            let max_tokens = h2_first_positive(row_obj, &["max_output_tokens"])
                .or_else(|| h2_first_positive(limit, &["output"]));
            if let Some(max_tokens) = max_tokens {
                model.max_tokens = Some(max_tokens);
            }
            by_id.insert(id, model);
        }
    }
    Ok(by_id.into_values().collect())
}

/// TS `mergeManualModels` (custom-provider.ts:160-164).
fn h2_merge_manual_models(discovered: Vec<CustomModel>, manual_ids: &[String]) -> Vec<CustomModel> {
    let mut by_id: std::collections::BTreeMap<String, CustomModel> =
        discovered.into_iter().map(|m| (m.id.clone(), m)).collect();
    for id in manual_ids {
        by_id.entry(id.clone()).or_insert_with(|| CustomModel {
            id: id.clone(),
            ..Default::default()
        });
    }
    by_id.into_values().collect()
}

/// TS `discoverModels` (custom-provider.ts:129-155): GET
/// `{base}/models`, redirects fatal, 15s timeout, 8 MiB body bound.
async fn h2_discover_models(base: &str, api_key: Option<&str>) -> H2Discover {
    let failure = |error: String, status: Option<u16>, fatal: bool| H2Discover {
        ok: false,
        models: Vec::new(),
        error,
        status,
        fatal,
    };
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let mut request = client.get(format!("{base}/models"));
    if let Some(key) = api_key.map(h2_js_trim).filter(|k| !k.is_empty()) {
        request = request.bearer_auth(key);
    }
    let mut resp = match request.send().await {
        Ok(resp) => resp,
        Err(e) => {
            return failure(
                if e.is_timeout() {
                    "Endpoint timed out".to_string()
                } else {
                    "Discovery request failed".to_string()
                },
                None,
                false,
            )
        }
    };
    let status = resp.status().as_u16();
    if (300..400).contains(&status) {
        return failure(
            "Discovery redirects are not allowed".to_string(),
            None,
            true,
        );
    }
    if !resp.status().is_success() {
        return failure(
            format!("Endpoint returned HTTP {status}"),
            Some(status),
            false,
        );
    }
    let mut body: Vec<u8> = Vec::new();
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                body.extend_from_slice(&chunk);
                if body.len() > 8 * 1024 * 1024 {
                    return failure(
                        "JSON body exceeds the allowed byte limit".to_string(),
                        None,
                        true,
                    );
                }
            }
            Ok(None) => break,
            Err(e) => {
                return failure(
                    if e.is_timeout() {
                        "Endpoint timed out".to_string()
                    } else {
                        "Discovery request failed".to_string()
                    },
                    None,
                    false,
                )
            }
        }
    }
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return failure("Discovery request failed".to_string(), None, false),
    };
    match h2_extract_models(&parsed) {
        Ok(models) => H2Discover {
            ok: true,
            models,
            error: String::new(),
            status: None,
            fatal: false,
        },
        Err(H2ExtractError::NotList) => failure(
            "Endpoint response was not a model list".to_string(),
            None,
            false,
        ),
        Err(H2ExtractError::TooMany) => {
            failure("Model list exceeds 10000 entries".to_string(), None, true)
        }
    }
}

fn h2_random_binding_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let material = format!("{}:{}:{n}", std::process::id(), nanos);
    lh_media::sha256_hex(material.as_bytes())[..32].to_string()
}

impl App {
    /// TS `customAuthState` (server/custom-provider-auth.ts:18-30)
    /// without the required-config gate: with `inspect_key`, resolve
    /// the effective key (real env wins over the file key, unless
    /// LH_IGNORE_ENV_KEYS=1); without it, no credential is touched.
    fn h2_cp_snapshot(&self, inspect_key: bool) -> H2CpSnapshot {
        let settings = self.inner.settings.load().unwrap_or_default();
        let cp = settings.custom_provider();
        let mut auth = H2CpAuth {
            readable: true,
            binding: None,
            file_key: None,
            key: None,
            source: "none",
        };
        match self.inner.auth.read_custom_auth() {
            Ok((binding, file_key)) => {
                auth.binding = binding;
                if inspect_key {
                    auth.file_key = file_key.clone();
                    let env_key =
                        if std::env::var_os("LH_IGNORE_ENV_KEYS").is_some_and(|v| v == "1") {
                            None
                        } else {
                            std::env::var_os(lh_store::auth_keys::CUSTOM_PROVIDER_ENV_VAR)
                                .map(|v| v.to_string_lossy().into_owned())
                        };
                    auth.source = if env_key.is_some() {
                        "env"
                    } else if file_key.is_some() {
                        "file"
                    } else {
                        "none"
                    };
                    auth.key = env_key
                        .or(file_key)
                        .map(|k| h2_js_trim(&k).to_string())
                        .filter(|k| !k.is_empty());
                }
            }
            Err(_) => {
                auth.readable = false;
            }
        }
        let cp_value = h2_cp_section_value(cp.as_ref());
        let binding_value = match &auth.binding {
            Some(binding) => serde_json::to_value(binding).unwrap_or(Value::Null),
            None => Value::Null,
        };
        let tuple = json!([cp_value, binding_value, auth.readable]);
        let etag = format!(
            "\"{}\"",
            lh_media::sha256_hex(serde_json::to_string(&tuple).unwrap_or_default().as_bytes())
        );
        H2CpSnapshot { cp, auth, etag }
    }

    /// TS `customKeyAuthorized` (server/custom-provider-auth.ts:31-33).
    fn h2_cp_key_authorized(cp: Option<&CustomProviderSettings>, auth: &H2CpAuth) -> bool {
        let Some(cp) = cp else {
            return false;
        };
        cp.auth_mode.as_deref() == Some("apiKey")
            && auth.readable
            && lh_core::custom_provider_auth::custom_binding_matches(
                Some(cp),
                auth.binding.as_ref(),
            )
            && auth.key.is_some()
            && (auth.source == "env"
                || auth
                    .binding
                    .as_ref()
                    .and_then(|b| b.file_key_base_url.as_deref())
                    == Some(cp.base_url.as_str()))
    }

    /// The current optimistic-concurrency etag (TS `snapshot().etag`).
    pub fn custom_provider_etag(&self) -> String {
        self.h2_cp_snapshot(false).etag
    }

    /// The GET view (TS `customProviderGet`,
    /// server/custom-provider-http.ts:38-48): no secret reaches it —
    /// `keyPresent`/`keySource`/`keyReuseRequired` only. The key is
    /// inspected when the caller asks (`?authMode=apiKey`) or the saved
    /// mode is apiKey.
    pub fn custom_provider_get(&self, inspect_key: bool) -> Value {
        let current = self.h2_cp_snapshot(false);
        let inspect = inspect_key
            || current.cp.as_ref().and_then(|cp| cp.auth_mode.as_deref()) == Some("apiKey");
        let s = self.h2_cp_snapshot(inspect);
        let section = h2_cp_section_value(s.cp.as_ref());
        let field = |key: &str, default: Value| section.get(key).cloned().unwrap_or(default);
        json!({
            "baseUrl": s.cp.as_ref().map(|cp| cp.base_url.clone()).unwrap_or_default(),
            "authMode": s.cp.as_ref().and_then(|cp| cp.auth_mode.clone()).unwrap_or_else(|| "keyless".to_string()),
            "models": field("models", json!([])),
            "overrides": field("overrides", json!({})),
            "manualModels": field("manualModels", json!([])),
            "keyPresent": s.auth.key.is_some(),
            "keySource": s.auth.source,
            "keyReuseRequired": s.auth.key.is_some()
                && !Self::h2_cp_key_authorized(s.cp.as_ref(), &s.auth),
        })
    }

    /// TS `commit` (custom-provider-http.ts:67-82): publish the auth
    /// pair FIRST, then the settings section; a failed settings write
    /// rolls the pair back. One 500 string for every failure.
    fn h2_cp_commit(
        &self,
        cp: Option<&CustomProviderSettings>,
        binding: Option<&CustomAuthBinding>,
        file_key: Option<&str>,
    ) -> Result<(), CustomProviderFailure> {
        let save_failed = || CustomProviderFailure::new(500, H2_CP_SAVE_FAILED);
        let old_auth = if binding.is_some() {
            self.inner.auth.read_custom_auth().ok()
        } else {
            None
        };
        let mut published = false;
        if let Some(binding) = binding {
            self.inner
                .auth
                .write_custom_auth(Some(binding), file_key)
                .map_err(|_| save_failed())?;
            published = true;
        }
        let mut latest = self.inner.settings.load().map_err(|_| save_failed())?;
        latest.set_custom_provider(cp);
        if let Err(e) = self.inner.settings.save(&latest) {
            let _ = e;
            if published {
                if let Some((old_binding, old_key)) = &old_auth {
                    let _ = self
                        .inner
                        .auth
                        .write_custom_auth(old_binding.as_ref(), old_key.as_deref());
                }
            }
            return Err(save_failed());
        }
        Ok(())
    }

    /// POST/PATCH/DELETE dispatch (TS `customProviderMutation`,
    /// custom-provider-http.ts:84-148) minus the transport laws the
    /// route owns (authorization, content-type, body bound/JSON
    /// syntax). `method` is the HTTP verb; `body` is the parsed JSON
    /// object; `if_match` is the caller's If-Match header value.
    pub async fn custom_provider_mutate(
        &self,
        method: &str,
        body: &Value,
        if_match: Option<&str>,
    ) -> Result<Value, CustomProviderFailure> {
        let Some(raw) = body.as_object() else {
            return Err(CustomProviderFailure::bad("Invalid JSON body"));
        };
        let before =
            self.h2_cp_snapshot(raw.get("authMode").and_then(Value::as_str) == Some("apiKey"));
        if !before.auth.readable {
            return Err(CustomProviderFailure::new(500, H2_CP_UNAVAILABLE));
        }
        if if_match != Some(before.etag.as_str()) {
            return Err(CustomProviderFailure::new(409, H2_CP_STALE));
        }

        if method == "DELETE" {
            let binding = CustomAuthBinding {
                version: 1,
                id: h2_random_binding_id(),
                base_url: None,
                auth_mode: "disabled".to_string(),
                file_key_base_url: None,
            };
            self.h2_cp_commit(None, Some(&binding), None)?;
            self.sync_custom_key_env().await;
            return Ok(json!({ "ok": true }));
        }

        if method == "PATCH" {
            let parsed = h2_parse_overrides_body(raw)?;
            let Some(cp) = before.cp.clone() else {
                return Err(CustomProviderFailure::new(
                    409,
                    "No custom endpoint configured",
                ));
            };
            if cp.base_url.is_empty() {
                return Err(CustomProviderFailure::new(
                    409,
                    "No custom endpoint configured",
                ));
            }
            let live: Vec<String> = cp.models.iter().map(|m| m.id.clone()).collect();
            let overrides = h2_sanitize_overrides_pruned(&parsed, Some(&live));
            let committed = CustomProviderSettings {
                overrides: overrides.clone(),
                ..cp
            };
            self.h2_cp_commit(Some(&committed), None, None)?;
            self.sync_custom_key_env().await;
            return Ok(json!({
                "ok": true,
                "overrides": h2_cp_overrides_value(&overrides),
            }));
        }

        if method != "POST" {
            return Err(CustomProviderFailure::new(405, "Unsupported method"));
        }

        let base = lh_core::custom_provider_auth::normalize_base_url(
            raw.get("baseUrl").and_then(Value::as_str).unwrap_or(""),
        );
        if base.is_empty() {
            return Err(CustomProviderFailure::bad(
                "Base URL must be http(s), with no credentials, query or fragment.",
            ));
        }
        let auth_mode = raw.get("authMode").and_then(Value::as_str).unwrap_or("");
        if auth_mode != "keyless" && auth_mode != "apiKey" {
            return Err(CustomProviderFailure::bad(
                "Choose Keyless or API key authentication.",
            ));
        }
        if let Some(key) = raw.get("key") {
            if !key.is_string() {
                return Err(CustomProviderFailure::bad("API key must be a string."));
            }
        }
        let supplied: Option<String> = raw
            .get("key")
            .and_then(Value::as_str)
            .map(|k| h2_js_trim(k).to_string());
        if auth_mode == "apiKey" && supplied.as_deref() == Some("") {
            return Err(CustomProviderFailure::bad(
                "Choose Keyless to clear authentication.",
            ));
        }
        let env_owned = before.auth.source == "env";
        if env_owned && supplied.as_deref().is_some_and(|s| !s.is_empty()) {
            return Err(CustomProviderFailure::bad(
                "Environment owns the effective key. Change the environment or explicitly reuse that key.",
            ));
        }
        let has_new_effective_key =
            supplied.as_deref().is_some_and(|s| !s.is_empty()) && !env_owned;
        let changed_target =
            before.cp.as_ref().map(|cp| cp.base_url.as_str()) != Some(base.as_str());
        if auth_mode == "apiKey"
            && (changed_target || !Self::h2_cp_key_authorized(before.cp.as_ref(), &before.auth))
            && !has_new_effective_key
            && raw.get("reuseKey") != Some(&Value::Bool(true))
        {
            return Err(CustomProviderFailure::bad(
                "Enter a new key or explicitly allow reuse of the effective existing key for this URL.",
            ));
        }
        let effective_key: Option<String> = if auth_mode == "apiKey" {
            if env_owned {
                before.auth.key.clone()
            } else {
                supplied
                    .clone()
                    .filter(|s| !s.is_empty())
                    .or_else(|| before.auth.key.clone())
            }
        } else {
            None
        };
        if auth_mode == "apiKey" && effective_key.is_none() {
            return Err(CustomProviderFailure::bad(
                "API key mode requires an effective key.",
            ));
        }
        let manual_models = h2_parse_model_ids(raw.get("manualModels"));
        if manual_models.len() > 10_000 {
            return Err(CustomProviderFailure::bad(
                "Model list exceeds 10000 entries",
            ));
        }
        let found = h2_discover_models(&base, effective_key.as_deref()).await;
        if !found.ok && (found.fatal || matches!(found.status, Some(401 | 403))) {
            return Err(CustomProviderFailure::new(502, found.error));
        }
        if !found.ok && manual_models.is_empty() {
            return Err(CustomProviderFailure::new(
                502,
                format!(
                    "{}. If this endpoint has no /models list, add model IDs manually.",
                    found.error
                ),
            ));
        }
        let now = self.h2_cp_snapshot(auth_mode == "apiKey");
        if before.etag != now.etag || before.auth != now.auth {
            return Err(CustomProviderFailure::new(409, H2_CP_STALE));
        }
        let discovered: Vec<CustomModel> = if found.ok {
            found.models
        } else if !changed_target {
            before
                .cp
                .as_ref()
                .map(|cp| cp.models.clone())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let models = h2_merge_manual_models(discovered, &manual_models);
        if models.len() > 10_000 {
            return Err(CustomProviderFailure::bad(
                "Model list exceeds 10000 entries",
            ));
        }
        let live_ids: Vec<String> = models.iter().map(|m| m.id.clone()).collect();
        let overrides = if changed_target {
            std::collections::BTreeMap::new()
        } else {
            let prior = before
                .cp
                .as_ref()
                .map(|cp| cp.overrides.clone())
                .unwrap_or_default();
            h2_sanitize_overrides_pruned(&prior, Some(&live_ids))
        };
        let id = h2_random_binding_id();
        let file_key: Option<String> = if auth_mode == "keyless" {
            None
        } else if supplied.as_deref().is_some_and(|s| !s.is_empty()) && !env_owned {
            supplied.clone()
        } else {
            now.auth.file_key.clone()
        };
        let file_key_base_url: Option<String> = if auth_mode == "apiKey" {
            if env_owned {
                now.auth.binding.and_then(|b| b.file_key_base_url.clone())
            } else {
                Some(base.clone())
            }
        } else {
            None
        };
        let binding = CustomAuthBinding {
            version: 1,
            id: id.clone(),
            base_url: Some(base.clone()),
            auth_mode: auth_mode.to_string(),
            file_key_base_url: if file_key.is_some() && file_key_base_url.is_some() {
                file_key_base_url.clone()
            } else {
                None
            },
        };
        let committed = CustomProviderSettings {
            credential_binding_id: Some(id),
            auth_mode: Some(auth_mode.to_string()),
            base_url: base,
            models: models.clone(),
            overrides,
            manual_models: if manual_models.is_empty() {
                Vec::new()
            } else {
                manual_models
            },
        };
        self.h2_cp_commit(Some(&committed), Some(&binding), file_key.as_deref())?;
        self.sync_custom_key_env().await;
        Ok(json!({
            "ok": true,
            "models": models.iter().map(h2_cp_model_value).collect::<Vec<_>>(),
        }))
    }
}

// ─── themes catalog (themes service layer) ──────────────────────────────────

/// A theme in the catalog: a preset (`builtin`) or an imported custom
/// addressed by its slug id. TS `Theme` (`src/core/themes.ts:70-75`) —
/// the `GET /api/themes` entries and the POST/DELETE single-theme bodies.
/// parity: app/api/themes/route.ts:17-19,35; app/api/themes/[id]/route.ts:23.
pub type ThemeInfo = lh_core::themes::Theme;

/// A themes-route refusal. `Invalid` carries the TS 400 `{"error": …}`
/// string, `NotFound` the DELETE 404; `Store` is a storage failure (the
/// TS routes throw → 500). `status()`/`message()` are the lh-http mapping.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ThemeError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Store(String),
}

impl ThemeError {
    /// HTTP status for the themes routes (TS `app/api/themes/**`).
    pub fn status(&self) -> u16 {
        match self {
            ThemeError::Invalid(_) => 400,
            ThemeError::NotFound(_) => 404,
            ThemeError::Store(_) => 500,
        }
    }

    /// The TS `{"error": …}` string.
    pub fn message(&self) -> &str {
        match self {
            ThemeError::Invalid(m) | ThemeError::NotFound(m) | ThemeError::Store(m) => m,
        }
    }
}

/// The `<id>.json` file body: `{name, mode, colors}` only, colors in
/// `THEME_COLOR_KEYS` order. TS store `writeTheme`
/// (`src/store/themes.ts:51`) over `parseThemeFile`'s rebuilt colors
/// (`src/core/themes.ts:98-103`); unknown input keys drop.
fn themes_file_value(
    name: &str,
    mode: lh_core::themes::ThemeMode,
    colors: &lh_core::themes::ThemeColors,
) -> Value {
    let mut color_map = serde_json::Map::new();
    for key in lh_core::themes::THEME_COLOR_KEYS {
        let v = match key {
            "background" => &colors.background,
            "surface" => &colors.surface,
            "border" => &colors.border,
            "text" => &colors.text,
            "textMuted" => &colors.text_muted,
            "accent" => &colors.accent,
            "bold" => &colors.bold,
            "italic" => &colors.italic,
            "code" => &colors.code,
            "error" => &colors.error,
            "success" => &colors.success,
            _ => &colors.warning,
        };
        color_map.insert(key.to_string(), Value::String(v.clone()));
    }
    let mut file = serde_json::Map::new();
    file.insert("name".into(), Value::String(name.to_string()));
    file.insert(
        "mode".into(),
        Value::String(
            match mode {
                lh_core::themes::ThemeMode::Dark => "dark",
                lh_core::themes::ThemeMode::Light => "light",
            }
            .into(),
        ),
    );
    file.insert("colors".into(), Value::Object(color_map));
    Value::Object(file)
}

impl App {
    fn themes_dir(&self) -> PathBuf {
        self.inner.config.data_dir.join("themes")
    }

    /// TS `GET /api/themes` (app/api/themes/route.ts:17-19): the built-in
    /// presets in grid order, then the imported customs sorted by id
    /// (`ThemeStore::list` carries the store's sort).
    pub fn list_themes(&self) -> Vec<ThemeInfo> {
        let mut out = lh_core::themes::builtin_themes();
        out.extend(lh_store::ThemeStore::new(&self.inner.config.data_dir).list());
        out
    }

    /// TS `POST /api/themes` (app/api/themes/route.ts:21-36) minus the
    /// JSON-body parse (the lh-http layer's `body must be JSON` 400):
    /// validate via `parseThemeFile` (400 naming the first bad field,
    /// nothing written), slug the name, suffix collisions `-2`, `-3`, …
    /// (builtin ids are reserved, so a preset's name lands on
    /// `<builtin>-2`), then write `<id>.json` atomically.
    pub fn create_theme(&self, theme: &Value) -> Result<ThemeInfo, ThemeError> {
        let (name, mode, colors) =
            lh_core::themes::parse_theme_file(theme).map_err(ThemeError::Invalid)?;
        let base = lh_core::themes::theme_id_from_name(&name);
        let customs = lh_store::ThemeStore::new(&self.inner.config.data_dir).list();
        let taken = |id: &str| {
            lh_core::themes::is_builtin_theme_id(id) || customs.iter().any(|t| t.id == id)
        };
        let mut id = base.clone();
        let mut n = 2u32;
        while taken(&id) {
            let suffix = format!("-{n}");
            let stem: String = base
                .chars()
                .take(64usize.saturating_sub(suffix.len()))
                .collect();
            id = format!("{}{}", stem.trim_end_matches('-'), suffix);
            n += 1;
        }
        if !lh_core::themes::is_theme_id(&id) {
            return Err(ThemeError::Invalid(
                "name must produce a valid theme id".into(),
            ));
        }
        let path = self.themes_dir().join(format!("{id}.json"));
        lh_store::write_json_atomic(&path, &themes_file_value(&name, mode, &colors), None)
            .map_err(|e| ThemeError::Store(e.to_string()))?;
        // TS `writeTheme` appends "\n" after the tab-pretty JSON
        // (src/store/themes.ts:52; write_json_atomic writes no newline).
        {
            use std::io::Write as _;
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .map_err(|e| ThemeError::Store(e.to_string()))?;
            f.write_all(b"\n")
                .map_err(|e| ThemeError::Store(e.to_string()))?;
        }
        Ok(ThemeInfo {
            id,
            name,
            mode,
            colors,
            builtin: false,
        })
    }

    /// TS `DELETE /api/themes/[id]` (app/api/themes/[id]/route.ts:13-23):
    /// presets refuse 400, an unknown (or invalid-file) id 404s; the file
    /// is removed and, when the theme was active, `appearance.theme`
    /// falls back to `"default"` with every override kept (the settings
    /// record round-trips through the sanitizing store on both sides —
    /// TS `readSettings`/`writeSettings`, `src/store/settings.ts:112,131`).
    pub fn delete_theme(&self, id: &str) -> Result<ThemeInfo, ThemeError> {
        if lh_core::themes::is_builtin_theme_id(id) {
            return Err(ThemeError::Invalid(format!("\"{id}\" is a built-in theme")));
        }
        let customs = lh_store::ThemeStore::new(&self.inner.config.data_dir).list();
        let Some(theme) = customs.into_iter().find(|t| t.id == id) else {
            return Err(ThemeError::NotFound(format!("unknown theme \"{id}\"")));
        };
        // TS store `deleteTheme` (src/store/themes.ts:55-59): rm force +
        // leftover-temp sweep. Ids reaching here are valid slugs (the
        // store list only yields those), so the join cannot escape.
        let path = self.themes_dir().join(format!("{id}.json"));
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(ThemeError::Store(e.to_string())),
        }
        if let Ok(entries) = std::fs::read_dir(self.themes_dir()) {
            let prefix = format!("{id}.json.tmp-");
            for entry in entries.flatten() {
                if entry.file_name().to_string_lossy().starts_with(&prefix) {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        let mut settings = self
            .inner
            .settings
            .load()
            .map_err(|e| ThemeError::Store(e.to_string()))?;
        let active = settings
            .0
            .get("appearance")
            .and_then(|a| a.get("theme"))
            .and_then(Value::as_str)
            .map(str::to_string);
        if active.as_deref() == Some(id) {
            if let Some(appearance) = settings
                .0
                .get_mut("appearance")
                .and_then(Value::as_object_mut)
            {
                appearance.insert(
                    "theme".into(),
                    Value::String(lh_core::themes::DEFAULT_THEME_ID.into()),
                );
            }
            self.inner
                .settings
                .save(&settings)
                .map_err(|e| ThemeError::Store(e.to_string()))?;
        }
        Ok(theme)
    }
}
