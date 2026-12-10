//! Managed Parakeet local-model service (STT4a) + inference-worker
//! supervisor (STT4b): the status / download / remove state machine for
//! the on-device speech model, and the `lh-stt-worker` child supervisor
//! behind the `crate::stt::LocalTranscriber` seam. Inference lives in
//! the disposable child, never in this process (TS `runtime.ts:1`).
//!
//! parity: `learnharness/src/server/local-stt/model.ts` (spec, size-only
//! recognition, download mechanics), `.../local-stt/http.ts` (409 removal
//! fence, fire-and-forget download, `error`-key envelopes),
//! `learnharness/src/core/local-stt.ts:4-11` (status shapes) — design:
//! `spec/spikes/parakeet.md` §1.2–1.3, §4.2, §5 (STT4a), §6.

use std::fs;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::Stream;
use serde_json::{Map, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio_util::sync::CancellationToken;

use crate::app::App;
use crate::stt::{LocalTranscriber, SttError};

/// TS `DOWNLOAD_CANCELLED` (`model.ts:45`): the abort reason removal uses;
/// a cancelled download records no `lastError` and reads back plain missing.
pub const DOWNLOAD_CANCELLED: &str = "Download cancelled";
/// TS `DOWNLOAD_TIMEOUT_MS` = 60 min (`model.ts:46,127`), whole download.
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60 * 60);
/// TS `DOWNLOAD_STALL_MS` = 60 s (`model.ts:47,90`), reset by every chunk.
pub const DOWNLOAD_STALL: Duration = Duration::from_secs(60);
/// TS keeps the recorded download error truncated (`model.ts:151`:
/// `message.slice(0, 300)`; JS UTF-16 units approximated by chars here).
const LAST_ERROR_MAX_CHARS: usize = 300;

// ─── Model spec (TS `PARAKEET_V3`, model.ts:24-35) ─────────────────────────

/// One pinned model artifact. TS: `LocalSttModelFile` (`model.ts:9-13`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParakeetModelFile {
    pub name: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

/// The pinned Parakeet v3 model spec. TS: `LocalSttModelSpec` +
/// `PARAKEET_V3` (`model.ts:15-35`); sizes/SHA-256s verified against the
/// pinned Hugging Face revision (spike §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParakeetModelSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub repo: &'static str,
    pub revision: &'static str,
    pub files: &'static [ParakeetModelFile],
}

/// TS `PARAKEET_V3` (`model.ts:24-35`).
pub const PARAKEET_V3: ParakeetModelSpec = ParakeetModelSpec {
    id: "parakeet-tdt-0.6b-v3-int8",
    label: "Parakeet v3",
    repo: "csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8",
    revision: "ed5d745623472f97cfc2e6c2916ee248798fc5a8",
    files: &[
        ParakeetModelFile {
            name: "tokens.txt",
            size: 93_939,
            sha256: "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d",
        },
        ParakeetModelFile {
            name: "decoder.int8.onnx",
            size: 11_845_274,
            sha256: "0222a86147299d4dee90edf95b6d13827edb42ad8b7c9cf0b2582f030937c0b5",
        },
        ParakeetModelFile {
            name: "joiner.int8.onnx",
            size: 6_355_277,
            sha256: "cbd02f3696e9944970111fb439d9c3fd365a80374565f13f2b9c7007d253fc98",
        },
        ParakeetModelFile {
            name: "encoder.int8.onnx",
            size: 652_282_294,
            sha256: "1afbe69c1ffdabee94755f42e4daf1d93549131a3da11356bda84fcef0f2c479",
        },
    ],
};

impl ParakeetModelSpec {
    /// TS `modelBytes()` (`model.ts:41-43`): the spec files' size sum.
    pub fn total_bytes(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
}

/// TS `modelFileUrl` (`model.ts:37-39`): pinned-revision resolve URL.
/// (The pinned file names need no percent-encoding beyond TS's
/// `encodeURIComponent`, which leaves `[A-Za-z0-9._-]` untouched.)
pub fn model_file_url(spec: &ParakeetModelSpec, name: &str) -> String {
    format!(
        "https://huggingface.co/{}/resolve/{}/{}",
        spec.repo, spec.revision, name
    )
}

/// On-disk layout: `<data>/dictation/models/<spec.id>` — TS
/// `DICTATION_MODELS_DIR` (`config.ts:143-144`) joined with the spec id
/// (`http.ts:18`). `data_dir` is the resolved `LH_DATA_DIR`.
pub fn model_dir_for_data_dir(data_dir: &Path, spec: &ParakeetModelSpec) -> PathBuf {
    data_dir.join("dictation").join("models").join(spec.id)
}

/// TS stages into the sibling `` `${dir}.partial` `` (`model.ts:65`).
fn partial_dir_for(dir: &Path) -> PathBuf {
    let mut os = dir.as_os_str().to_os_string();
    os.push(".partial");
    PathBuf::from(os)
}

// ─── Status (TS core/local-stt.ts:4-11) ─────────────────────────────────────

/// The managed-model state. TS: `LocalSttModelState` (`local-stt.ts:4-7`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalSttModelState {
    /// Not installed; `error` is the last download failure, when recorded
    /// (never for user cancellation).
    Missing { error: Option<String> },
    /// A download is active; `received_bytes` is its progress so far.
    Downloading { received_bytes: u64 },
    /// All four files present at exactly their spec sizes.
    Ready,
}

/// The status envelope payload. TS: `LocalSttStatus`
/// (`local-stt.ts:9-11`) — `id`/`label` appended after the state fields
/// (`http.ts:26`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSttStatus {
    pub state: LocalSttModelState,
    pub total_bytes: u64,
    pub id: String,
    pub label: String,
}

impl LocalSttStatus {
    /// TS `{ state: "missing" | "downloading" | "ready", … }`.
    pub fn state_name(&self) -> &'static str {
        match &self.state {
            LocalSttModelState::Missing { .. } => "missing",
            LocalSttModelState::Downloading { .. } => "downloading",
            LocalSttModelState::Ready => "ready",
        }
    }

    /// The `GET /api/stt/local` body (`http.ts:25-28`): key order state,
    /// receivedBytes (downloading only), totalBytes, error (missing with a
    /// recorded failure only), id, label — `Map` insertion order is the
    /// wire order (workspace serde_json `preserve_order`).
    pub fn to_json_value(&self) -> Value {
        let mut model = Map::new();
        model.insert(
            "state".to_string(),
            Value::String(self.state_name().to_string()),
        );
        if let LocalSttModelState::Downloading { received_bytes } = &self.state {
            model.insert("receivedBytes".to_string(), Value::from(*received_bytes));
        }
        model.insert("totalBytes".to_string(), Value::from(self.total_bytes));
        if let LocalSttModelState::Missing { error: Some(error) } = &self.state {
            model.insert("error".to_string(), Value::String(error.clone()));
        }
        model.insert("id".to_string(), Value::String(self.id.clone()));
        model.insert("label".to_string(), Value::String(self.label.clone()));
        let mut root = Map::new();
        root.insert("model".to_string(), Value::Object(model));
        Value::Object(root)
    }
}

// ─── Downloader seam ────────────────────────────────────────────────────────

/// One fetched file as a chunk stream: `Ok(chunk)` per body chunk,
/// `Err(message)` on transport failure (the service records it verbatim,
/// truncated, as the download error — TS `fetchFile` rejections,
/// `model.ts:85-123`).
pub type ModelChunkStream = Pin<Box<dyn Stream<Item = Result<Vec<u8>, String>> + Send>>;

/// The model-file transport seam (`BatchFetch` precedent, `stt.rs:641`).
/// Production is [`ReqwestModelFetch`]; tests stub canned chunk streams —
/// no network, no 670 MB (spike §6). The service owns the TS download
/// law (stall watchdog, byte counting/hash, `.partial` publish) over
/// whatever stream this returns.
#[async_trait]
pub trait ModelFetch: Send + Sync {
    async fn fetch(&self, url: &str) -> Result<ModelChunkStream, String>;
}

/// Production transport: GET the pinned-revision URL with redirects
/// followed (TS `redirect: "follow"`, `model.ts:95`), answering the TS
/// `Download failed: HTTP {status}` string on a non-ok response
/// (`model.ts:96-99`). No client timeout: the service's stall/total
/// watchdogs govern (TS's AbortSignal, `model.ts:86-92,127`).
#[derive(Debug, Default)]
pub struct ReqwestModelFetch {
    client: Option<reqwest::Client>,
}

impl ReqwestModelFetch {
    pub fn new() -> Self {
        Self::default()
    }

    fn client(&self) -> reqwest::Client {
        self.client
            .clone()
            .unwrap_or_else(|| reqwest::Client::builder().build().unwrap_or_default())
    }
}

#[async_trait]
impl ModelFetch for ReqwestModelFetch {
    async fn fetch(&self, url: &str) -> Result<ModelChunkStream, String> {
        let resp = self
            .client()
            .get(url)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = resp.status();
        if !status.is_success() {
            return Err(format!("Download failed: HTTP {}", status.as_u16()));
        }
        let stream = futures_util::stream::unfold(resp, |mut resp| async move {
            match resp.chunk().await {
                Ok(Some(bytes)) => Some((Ok(bytes.to_vec()), resp)),
                Ok(None) => None,
                Err(e) => Some((Err(e.to_string()), resp)),
            }
        });
        Ok(Box::pin(stream))
    }
}

// ─── Service state ──────────────────────────────────────────────────────────

struct ActiveDownload {
    received: Arc<AtomicU64>,
    token: CancellationToken,
    join: tokio::task::JoinHandle<()>,
}

struct SharedState {
    active: Option<ActiveDownload>,
    last_error: Option<String>,
    removal: Option<Arc<RemovalShared>>,
}

struct RemovalShared {
    done: tokio::sync::OnceCell<Result<(), String>>,
    notify: tokio::sync::Notify,
}

/// The managed Parakeet model service: one owner on `App` (spike §4.2),
/// mirroring the TS `globalThis` singleton (`http.ts:13-21`) — download
/// progress, the recorded error and the removal fence persist across
/// calls.
pub struct LocalSttService {
    spec: ParakeetModelSpec,
    dir: PathBuf,
    partial: PathBuf,
    fetch: Arc<dyn ModelFetch>,
    stall: Duration,
    total_timeout: Duration,
    state: Arc<Mutex<SharedState>>,
    worker: Arc<WorkerSupervisor>,
}

/// TS `REQUEST_TIMEOUT_MS` = 5 min (`runtime.ts:7,140`): the whole
/// write+reply wait for one clip; on elapse the child is SIGKILLed
/// (`runtime.ts:68-70,112`).
pub const WORKER_REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
/// TS `LOCAL_STT_IDLE_MS` = 5 min (`runtime.ts:6,146-150`): an idle
/// child is reaped this long after its last reply.
pub const WORKER_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
/// TS `STOP_TIMEOUT_MS` = 10 s (`runtime.ts:8,162`): `stop()` waits
/// this long for the killed child's close.
pub const WORKER_STOP_TIMEOUT: Duration = Duration::from_secs(10);
/// Worker discovery override (spike §4.4): read at spawn time, never
/// inherited by the child (env allowlist below).
pub const WORKER_PATH_ENV: &str = "LH_STT_WORKER_PATH";

/// Injectable supervisor knobs (TS `LocalTranscriberOptions`,
/// `runtime.ts:28-34`): production defaults are the TS 300 s / 300 s /
/// 10 s values; tests inject short ones plus a stub `worker_path`.
#[derive(Debug, Clone)]
pub struct WorkerOptions {
    pub request_timeout: Duration,
    pub idle_timeout: Duration,
    pub stop_timeout: Duration,
    /// Explicit worker program (tests). `None` → `LH_STT_WORKER_PATH`
    /// env → sibling of `current_exe` → `PATH` (spike §4.4).
    pub worker_path: Option<PathBuf>,
}

impl Default for WorkerOptions {
    fn default() -> Self {
        Self {
            request_timeout: WORKER_REQUEST_TIMEOUT,
            idle_timeout: WORKER_IDLE_TIMEOUT,
            stop_timeout: WORKER_STOP_TIMEOUT,
            worker_path: None,
        }
    }
}

impl LocalSttService {
    /// Production service for the pinned Parakeet v3 spec under
    /// `data_dir` (the resolved `LH_DATA_DIR` from `AppConfig`).
    pub fn new(data_dir: &Path) -> Self {
        let dir = model_dir_for_data_dir(data_dir, &PARAKEET_V3);
        Self::with_spec(
            PARAKEET_V3,
            dir,
            Arc::new(ReqwestModelFetch::new()),
            DOWNLOAD_STALL,
            DOWNLOAD_TIMEOUT,
        )
    }

    /// Injectable constructor (the TS `createLocalSttModel({spec, dir,
    /// fetchImpl, stallMs, timeoutMs})` fixture shape, `model.ts:55-63`;
    /// tests run a one-file spec against a stub fetch).
    pub fn with_spec(
        spec: ParakeetModelSpec,
        dir: PathBuf,
        fetch: Arc<dyn ModelFetch>,
        stall: Duration,
        total_timeout: Duration,
    ) -> Self {
        Self::with_spec_and_worker(
            spec,
            dir,
            fetch,
            stall,
            total_timeout,
            WorkerOptions::default(),
        )
    }

    /// [`Self::with_spec`] plus supervisor knobs (tests inject a stub
    /// worker and short timeouts — spike §6).
    pub fn with_spec_and_worker(
        spec: ParakeetModelSpec,
        dir: PathBuf,
        fetch: Arc<dyn ModelFetch>,
        stall: Duration,
        total_timeout: Duration,
        worker_options: WorkerOptions,
    ) -> Self {
        let partial = partial_dir_for(&dir);
        Self {
            spec,
            dir,
            partial,
            fetch,
            stall,
            total_timeout,
            state: Arc::new(Mutex::new(SharedState {
                active: None,
                last_error: None,
                removal: None,
            })),
            worker: Arc::new(WorkerSupervisor::new(worker_options)),
        }
    }

    pub fn spec(&self) -> &ParakeetModelSpec {
        &self.spec
    }

    /// The final model directory (TS `directory()`'s dir, `model.ts:165-167`).
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The `.partial` staging sibling (`model.ts:65`).
    pub fn partial_dir(&self) -> &Path {
        &self.partial
    }

    pub fn total_bytes(&self) -> u64 {
        self.spec.total_bytes()
    }

    fn status_of(&self, state: &LocalSttModelState) -> LocalSttStatus {
        LocalSttStatus {
            state: state.clone(),
            total_bytes: self.total_bytes(),
            id: self.spec.id.to_string(),
            label: self.spec.label.to_string(),
        }
    }

    /// Size-only recognition (TS `installed()`, `model.ts:73-83`): the
    /// final dir is a real directory (lstat — a symlinked dir or file is
    /// *not* installed) and every spec file is a regular file of exactly
    /// its spec size. No hashing: a TS-downloaded model is recognised
    /// unchanged, including same-size corrupt content (spike §1.2).
    pub fn installed(&self) -> bool {
        let Ok(dir_meta) = fs::symlink_metadata(&self.dir) else {
            return false;
        };
        if !dir_meta.is_dir() {
            return false;
        }
        let dir = &self.dir;
        self.spec.files.iter().all(|file| {
            fs::symlink_metadata(dir.join(file.name))
                .map(|m| m.is_file() && m.len() == file.size)
                .unwrap_or(false)
        })
    }

    /// TS `directory()` (`model.ts:165-167`): the model dir only when
    /// installed and not downloading.
    pub fn directory(&self) -> Option<PathBuf> {
        let active = self.state.lock().unwrap().active.is_some();
        if !active && self.installed() {
            Some(self.dir.clone())
        } else {
            None
        }
    }

    /// TS `status()` (`model.ts:160-164`): downloading while active, else
    /// ready when installed, else missing with the recorded error (if
    /// any). Purely local — status alone never starts I/O (`http.ts:30`).
    pub fn status(&self) -> LocalSttStatus {
        let st = self.state.lock().unwrap();
        if let Some(active) = &st.active {
            let received = active.received.load(Ordering::SeqCst);
            return self.status_of(&LocalSttModelState::Downloading {
                received_bytes: received,
            });
        }
        if self.installed() {
            return self.status_of(&LocalSttModelState::Ready);
        }
        self.status_of(&LocalSttModelState::Missing {
            error: st.last_error.clone(),
        })
    }

    /// Start the model download fire-and-forget (TS `download()` +
    /// `http.ts:31-36`): single-flight (a second caller joins the same
    /// operation), a no-op when already installed, and `409` while a
    /// removal is in progress. Errors never surface here — they land in
    /// later status polls. Returns the immediate status echo.
    pub fn download(&self) -> Result<LocalSttStatus, SttError> {
        {
            let mut st = self.state.lock().unwrap();
            if st.removal.is_some() {
                return Err(SttError::http(409, "Model removal is in progress"));
            }
            if st.active.is_some() {
                drop(st);
                return Ok(self.status());
            }
            if self.installed() {
                drop(st);
                return Ok(self.status());
            }
            st.last_error = None;
            let job = DownloadJob {
                spec: self.spec,
                dir: self.dir.clone(),
                partial: self.partial.clone(),
                fetch: self.fetch.clone(),
                stall: self.stall,
                total_timeout: self.total_timeout,
                received: Arc::new(AtomicU64::new(0)),
                token: CancellationToken::new(),
                state: self.state.clone(),
            };
            let received = job.received.clone();
            let token = job.token.clone();
            let join = tokio::spawn(run_download_job(job));
            st.active = Some(ActiveDownload {
                received,
                token,
                join,
            });
        }
        Ok(self.status())
    }

    /// Remove the model (TS `http.ts:39-50` + `model.ts:169-177`):
    /// single-flight — concurrent callers share one removal; stops the
    /// inference worker first (TS `transcriber.stop()`, `http.ts:41`),
    /// then aborts any active download and awaits its cleanup; deletes
    /// the final dir and the `.partial` staging dir (absent = success).
    /// Filesystem failure maps to the TS `500` envelope string.
    pub async fn remove(&self) -> Result<LocalSttStatus, SttError> {
        let shared = {
            let mut st = self.state.lock().unwrap();
            match &st.removal {
                Some(existing) => existing.clone(),
                None => {
                    let shared = Arc::new(RemovalShared {
                        done: tokio::sync::OnceCell::new(),
                        notify: tokio::sync::Notify::new(),
                    });
                    st.removal = Some(shared.clone());
                    let job = RemovalJob {
                        state: self.state.clone(),
                        dir: self.dir.clone(),
                        partial: self.partial.clone(),
                        shared: shared.clone(),
                        worker: self.worker.clone(),
                    };
                    tokio::spawn(run_removal_job(job));
                    shared
                }
            }
        };
        loop {
            let notified = shared.notify.notified();
            tokio::pin!(notified);
            // Register interest before reading the cell so a completion
            // between the check and the await cannot be lost.
            let _ = notified.as_mut().enable();
            if let Some(result) = shared.done.get() {
                return match result {
                    Ok(()) => Ok(self.status()),
                    Err(_) => Err(SttError::http(
                        500,
                        "Could not remove the on-device speech model",
                    )),
                };
            }
            notified.await;
        }
    }
}

// ─── Download task (TS model.ts:85-156) ─────────────────────────────────────

struct DownloadJob {
    spec: ParakeetModelSpec,
    dir: PathBuf,
    partial: PathBuf,
    fetch: Arc<dyn ModelFetch>,
    stall: Duration,
    total_timeout: Duration,
    received: Arc<AtomicU64>,
    token: CancellationToken,
    state: Arc<Mutex<SharedState>>,
}

/// Recursive force-remove (TS `fs.rmSync(p, {recursive, force})`):
/// a missing path is success; a symlink or plain file is unlinked.
fn remove_tree_force(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
        Ok(meta) => {
            let result = if meta.is_dir() {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            };
            match result {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e.to_string()),
            }
        }
    }
}

fn truncate_last_error(message: &str) -> String {
    message.chars().take(LAST_ERROR_MAX_CHARS).collect()
}

async fn run_download_job(job: DownloadJob) {
    let result = run_download(&job).await;
    // TS `.catch(...).finally(() => { active = null })` (model.ts:148-153).
    let mut st = job.state.lock().unwrap();
    if st
        .active
        .as_ref()
        .is_some_and(|a| Arc::ptr_eq(&a.received, &job.received))
    {
        st.active = None;
    }
    if let Err(message) = &result {
        if message != DOWNLOAD_CANCELLED {
            st.last_error = Some(truncate_last_error(message));
        }
    }
}

async fn run_download(job: &DownloadJob) -> Result<(), String> {
    let work = async {
        // TS run(): clean staging, fetch every file in spec order, never
        // publish a partial/corrupt/cancelled model (model.ts:130-136).
        remove_tree_force(&job.partial)?;
        fs::create_dir_all(&job.partial).map_err(|e| e.to_string())?;
        for file in job.spec.files {
            fetch_file(job, file, &job.partial.join(file.name)).await?;
        }
        if job.token.is_cancelled() {
            return Err(DOWNLOAD_CANCELLED.to_string());
        }
        remove_tree_force(&job.dir)?;
        fs::rename(&job.partial, &job.dir).map_err(|e| e.to_string())?;
        Ok(())
    };
    let result = match tokio::time::timeout(job.total_timeout, work).await {
        Ok(r) => r,
        Err(_) => {
            job.token.cancel();
            Err("Model download timed out".to_string())
        }
    };
    // TS finally: the partial dir is always cleaned (model.ts:139); after
    // a successful publish it no longer exists (renamed away).
    let _ = remove_tree_force(&job.partial);
    result
}

async fn fetch_file(
    job: &DownloadJob,
    file: &ParakeetModelFile,
    target: &Path,
) -> Result<(), String> {
    let url = model_file_url(&job.spec, file.name);
    // The stall watchdog covers the request itself and resets on every
    // chunk (model.ts:88-104); the token aborts for removal/timeout.
    let mut stream = tokio::select! {
        biased;
        _ = job.token.cancelled() => return Err(DOWNLOAD_CANCELLED.to_string()),
        fetched = tokio::time::timeout(job.stall, job.fetch.fetch(&url)) => {
            match fetched {
                Ok(Ok(stream)) => stream,
                Ok(Err(e)) => return Err(e),
                Err(_) => return Err("Model download stalled".to_string()),
            }
        }
    };
    // TS writes with `wx` (create-new, model.ts:115).
    let mut out = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
        .await
        .map_err(|e| e.to_string())?;
    let mut hasher = StreamingSha256::new();
    let mut file_bytes: u64 = 0;
    loop {
        let next = tokio::select! {
            biased;
            _ = job.token.cancelled() => return Err(DOWNLOAD_CANCELLED.to_string()),
            next = tokio::time::timeout(job.stall, futures_util::StreamExt::next(&mut stream)) => {
                match next {
                    Ok(next) => next,
                    Err(_) => return Err("Model download stalled".to_string()),
                }
            }
        };
        let Some(chunk) = next else { break };
        let chunk = chunk?;
        file_bytes += chunk.len() as u64;
        if file_bytes > file.size {
            return Err("Download is larger than expected".to_string());
        }
        job.received.fetch_add(chunk.len() as u64, Ordering::SeqCst);
        hasher.update(&chunk);
        out.write_all(&chunk).await.map_err(|e| e.to_string())?;
    }
    out.flush().await.map_err(|e| e.to_string())?;
    drop(out);
    if file_bytes != file.size {
        return Err("Download ended early".to_string());
    }
    if hasher.hex_digest() != file.sha256 {
        return Err("Model integrity check failed (checksum mismatch)".to_string());
    }
    Ok(())
}

// ─── Removal task (TS model.ts:169-177) ─────────────────────────────────────

struct RemovalJob {
    state: Arc<Mutex<SharedState>>,
    dir: PathBuf,
    partial: PathBuf,
    shared: Arc<RemovalShared>,
    worker: Arc<WorkerSupervisor>,
}

async fn run_removal_job(job: RemovalJob) {
    let result = run_removal(&job).await;
    {
        let mut st = job.state.lock().unwrap();
        if st
            .removal
            .as_ref()
            .is_some_and(|r| Arc::ptr_eq(r, &job.shared))
        {
            st.removal = None;
        }
    }
    let _ = job.shared.done.set(result);
    job.shared.notify.notify_waiters();
}

async fn run_removal(job: &RemovalJob) -> Result<(), String> {
    // Spike §4.2 remove order: fence (set by `remove()`) → worker stop
    // (`transcriber.stop()`, http.ts:41) → abort download → rm.
    job.worker.stop().await;
    let active = job.state.lock().unwrap().active.take();
    if let Some(active) = active {
        active.token.cancel();
        let _ = active.join.await;
    }
    job.state.lock().unwrap().last_error = None;
    remove_tree_force(&job.dir)?;
    remove_tree_force(&job.partial)
}

// ─── Inference-worker supervisor (TS runtime.ts, spike §4.3) ───────────────

/// Env allowlist for the child (TS `transcriberEnv`, `runtime.ts:12-18`):
/// no provider keys, credential paths or desktop API secret ever reach
/// the worker (`runtime.ts:11`).
const WORKER_ENV_ALLOWLIST: &[&str] = &[
    "ELECTRON_RUN_AS_NODE",
    "PATH",
    "Path",
    "SystemRoot",
    "TMPDIR",
    "TEMP",
    "TMP",
    "HOME",
    "USERPROFILE",
    "NODE_ENV",
];

/// Worker binary file name (sibling-of-exe discovery, spike §4.4).
fn worker_bin_name() -> &'static str {
    #[cfg(windows)]
    {
        "lh-stt-worker.exe"
    }
    #[cfg(not(windows))]
    {
        "lh-stt-worker"
    }
}

/// Poison-tolerant lock for the supervisor's short critical sections
/// (no `unwrap()` in library code).
fn lock_sync<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn generic_worker_failure() -> SttError {
    SttError::http(502, crate::stt::GENERIC_TRANSCRIPTION_FAILURE)
}

/// One spawned child behind interior locks so the admitted request and
/// `stop()` can operate concurrently: the in-flight request holds only
/// the stdin/stdout locks, `stop()` needs only the process lock — killing
/// the process EOFs the pending read, which is how `stop()` unblocks it.
#[derive(Clone)]
struct ChildHandle {
    gen: u64,
    stdin: Arc<tokio::sync::Mutex<Option<ChildStdin>>>,
    stdout: Arc<tokio::sync::Mutex<Option<ChildStdout>>>,
    process: Arc<tokio::sync::Mutex<Option<Child>>>,
}

struct SupervisorState {
    child: Option<ChildHandle>,
    busy: bool,
    stopping: bool,
    next_id: u64,
    next_gen: u64,
    /// Bumped on admission and on stop; an idle-reap task whose captured
    /// generation no longer matches is a no-op (TS `clearIdle`,
    /// `runtime.ts:58-61,138,148`).
    idle_gen: u64,
}

/// Outcome of one supervisor call, before the service maps it onto
/// `SttError` (fence/missing stay verbatim — spike §4.2 mapping).
enum CallOutcome {
    Text(String),
    /// Worker error reply: payload truncated to 300 chars (TS
    /// `runtime.ts:84`), logged, child KEPT (TS rejects the pending op
    /// but does not terminate the worker on an error reply).
    WorkerError(String),
    /// Busy/crash/timeout/spawn failure — the caller maps every one to
    /// the TS batch route's generic 502 (spike §4.2).
    Failed,
}

/// The `lh-stt-worker` supervisor: one owner on `LocalSttService`,
/// mirroring TS `createLocalTranscriber` (`runtime.ts:48-168`).
/// One clip in flight, no queue (TS `runtime.ts:131-135`).
#[derive(Clone)]
pub struct WorkerSupervisor {
    options: WorkerOptions,
    state: Arc<Mutex<SupervisorState>>,
}

impl WorkerSupervisor {
    pub fn new(options: WorkerOptions) -> Self {
        Self {
            options,
            state: Arc::new(Mutex::new(SupervisorState {
                child: None,
                busy: false,
                stopping: false,
                next_id: 1,
                next_gen: 1,
                idle_gen: 0,
            })),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, SupervisorState> {
        lock_sync(&self.state)
    }

    /// Admit and run one clip. Busy (or stopping) second callers are
    /// rejected immediately with the generic failure (TS
    /// `runtime.ts:135` → route generic 502, spike §4.3).
    async fn transcribe(&self, dir: &Path, pcm: &[i16]) -> Result<String, SttError> {
        let id = {
            let mut st = self.lock_state();
            if st.busy || st.stopping {
                return Err(generic_worker_failure());
            }
            st.busy = true;
            st.idle_gen = st.idle_gen.wrapping_add(1);
            let id = st.next_id;
            st.next_id = if id == u64::MAX { 1 } else { id + 1 };
            id
        };
        let outcome = self.call(dir, pcm, id).await;
        {
            let mut st = self.lock_state();
            st.busy = false;
        }
        match outcome {
            CallOutcome::Text(text) => {
                self.schedule_idle();
                Ok(text)
            }
            CallOutcome::WorkerError(message) => {
                tracing::warn!("on-device worker error reply: {message}");
                self.schedule_idle();
                Err(generic_worker_failure())
            }
            CallOutcome::Failed => Err(generic_worker_failure()),
        }
    }

    async fn call(&self, dir: &Path, pcm: &[i16], id: u64) -> CallOutcome {
        let handle = match self.ensure_child(dir).await {
            Ok(handle) => handle,
            Err(_) => return CallOutcome::Failed,
        };
        let frame = encode_worker_request(id, pcm);
        let attempt = async {
            {
                let mut guard = handle.stdin.lock().await;
                let Some(stdin) = guard.as_mut() else {
                    return CallOutcome::Failed;
                };
                if stdin.write_all(&frame).await.is_err() || stdin.flush().await.is_err() {
                    return CallOutcome::Failed;
                }
            }
            let mut guard = handle.stdout.lock().await;
            let Some(stdout) = guard.as_mut() else {
                return CallOutcome::Failed;
            };
            loop {
                let mut len_buf = [0u8; 4];
                if stdout.read_exact(&mut len_buf).await.is_err() {
                    return CallOutcome::Failed;
                }
                let len = u32::from_le_bytes(len_buf) as usize;
                // Reply header is 9 bytes; payload is transcript text.
                // Cap guards a corrupt stream against a huge allocation.
                if len < 9 || len > 16 * 1024 * 1024 {
                    return CallOutcome::Failed;
                }
                let mut payload = vec![0u8; len];
                if stdout.read_exact(&mut payload).await.is_err() {
                    return CallOutcome::Failed;
                }
                let reply_id = u64::from_le_bytes([
                    payload[0], payload[1], payload[2], payload[3], payload[4], payload[5],
                    payload[6], payload[7],
                ]);
                // Replies are id-matched; a mismatched frame is ignored
                // and the wait continues (TS runtime.ts:80-82).
                if reply_id != id {
                    continue;
                }
                let text = String::from_utf8_lossy(&payload[9..]).into_owned();
                return match payload[8] {
                    // lh-stt-worker STATUS_OK / STATUS_ERROR (spike §4.1).
                    0 => CallOutcome::Text(text),
                    1 => CallOutcome::WorkerError(truncate_worker_error(&text)),
                    _ => CallOutcome::Failed,
                };
            }
        };
        match tokio::time::timeout(self.options.request_timeout, attempt).await {
            Err(_) => {
                tracing::warn!("on-device worker request deadline elapsed; killing child");
                self.terminate(&handle).await;
                CallOutcome::Failed
            }
            Ok(CallOutcome::Failed) => {
                self.terminate(&handle).await;
                CallOutcome::Failed
            }
            Ok(outcome) => outcome,
        }
    }

    /// Return the live child, respawning when the slot is empty or the
    /// recorded child has exited (TS `worker ?? start()` after close,
    /// `runtime.ts:107-110,95-101`).
    async fn ensure_child(&self, dir: &Path) -> Result<ChildHandle, SttError> {
        let existing = self.lock_state().child.clone();
        if let Some(handle) = existing {
            let alive = {
                let mut guard = handle.process.lock().await;
                match guard.as_mut() {
                    Some(child) => matches!(child.try_wait(), Ok(None)),
                    None => false,
                }
            };
            if alive {
                return Ok(handle);
            }
            let mut st = self.lock_state();
            if st.child.as_ref().is_some_and(|h| h.gen == handle.gen) {
                st.child = None;
            }
        }
        let (program, program_dir) = self.resolve_program();
        let mut cmd = Command::new(&program);
        cmd.arg(dir);
        // Spawn law (runtime.ts:12-18,74-77): sanitised env, stderr
        // nulled (sherpa C++ diagnostics), framed pipes.
        cmd.env_clear();
        for name in WORKER_ENV_ALLOWLIST {
            if let Some(value) = std::env::var_os(name) {
                cmd.env(name, value);
            }
        }
        // Linux shared-linkage RUNPATH wart (spike §3.3): the child
        // loader must find the .so files beside the worker binary.
        #[cfg(target_os = "linux")]
        if let Some(worker_dir) = &program_dir {
            let mut value = worker_dir.as_os_str().to_os_string();
            if let Some(existing) = std::env::var_os("LD_LIBRARY_PATH") {
                if !existing.is_empty() {
                    value.push(":");
                    value.push(&existing);
                }
            }
            cmd.env("LD_LIBRARY_PATH", value);
        }
        let _ = &program_dir;
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                tracing::warn!(program = ?program, error = %e, "lh-stt-worker spawn failed");
                return Err(generic_worker_failure());
            }
        };
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            tracing::warn!(program = ?program, "lh-stt-worker spawn missing stdio pipes");
            return Err(generic_worker_failure());
        };
        let gen = {
            let mut st = self.lock_state();
            let gen = st.next_gen;
            st.next_gen = st.next_gen.wrapping_add(1);
            gen
        };
        let handle = ChildHandle {
            gen,
            stdin: Arc::new(tokio::sync::Mutex::new(Some(stdin))),
            stdout: Arc::new(tokio::sync::Mutex::new(Some(stdout))),
            process: Arc::new(tokio::sync::Mutex::new(Some(child))),
        };
        {
            let mut st = self.lock_state();
            st.child = Some(handle.clone());
        }
        Ok(handle)
    }

    /// Discovery (spike §4.4): explicit options → `LH_STT_WORKER_PATH`
    /// env → sibling of `current_exe` → `PATH`. Returns the program
    /// and (when known) its directory for the Linux `LD_LIBRARY_PATH`
    /// prepend. A missing binary surfaces as a spawn failure → generic
    /// 502 + warn; never a cloud fallback.
    fn resolve_program(&self) -> (PathBuf, Option<PathBuf>) {
        if let Some(path) = &self.options.worker_path {
            return (path.clone(), path.parent().map(Path::to_path_buf));
        }
        if let Ok(value) = std::env::var(WORKER_PATH_ENV) {
            if !value.is_empty() {
                let path = PathBuf::from(value);
                return (path.clone(), path.parent().map(Path::to_path_buf));
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let sibling = dir.join(worker_bin_name());
                if sibling.exists() {
                    return (sibling, Some(dir.to_path_buf()));
                }
            }
        }
        if let Some(path_var) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let candidate = dir.join(worker_bin_name());
                if candidate.exists() {
                    return (candidate, Some(dir));
                }
            }
        }
        (PathBuf::from(worker_bin_name()), None)
    }

    /// SIGKILL the child and clear the slot (TS `terminate`,
    /// `runtime.ts:63-71`): a synchronous native decode may not handle
    /// SIGTERM or a pipe message promptly. The wait is detached so a
    /// wedged exit cannot stall the caller; `kill_on_drop` covers the
    /// rest.
    async fn terminate(&self, handle: &ChildHandle) {
        {
            let mut st = self.lock_state();
            if st.child.as_ref().is_some_and(|h| h.gen == handle.gen) {
                st.child = None;
            }
        }
        let child = {
            let mut guard = handle.process.lock().await;
            guard.take()
        };
        if let Some(mut child) = child {
            let _ = child.start_kill();
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
        }
    }

    /// Arm the idle reap (TS `runtime.ts:146-150`): kill the child if
    /// it is still the same, still-idle child when the idle timeout
    /// elapses. The next admission bumps `idle_gen`, cancelling this.
    fn schedule_idle(&self) {
        let (idle_gen, child_gen) = {
            let st = self.lock_state();
            (st.idle_gen, st.child.as_ref().map(|h| h.gen))
        };
        let Some(child_gen) = child_gen else { return };
        let supervisor = self.clone();
        let idle = self.options.idle_timeout;
        tokio::spawn(async move {
            tokio::time::sleep(idle).await;
            let handle = {
                let mut st = supervisor.lock_state();
                if st.idle_gen != idle_gen || st.busy || st.stopping {
                    return;
                }
                match st.child.as_ref() {
                    Some(handle) if handle.gen == child_gen => st.child.take(),
                    _ => None,
                }
            };
            if let Some(handle) = handle {
                supervisor.terminate(&handle).await;
            }
        });
    }

    /// Abort the pending op, SIGKILL the child, and wait for its exit
    /// ≤ the stop timeout (TS `stop()`, `runtime.ts:153-166`). The
    /// pending request unblocks via the killed child's EOF.
    async fn stop(&self) {
        let handle = {
            let mut st = self.lock_state();
            st.stopping = true;
            st.idle_gen = st.idle_gen.wrapping_add(1);
            st.child.take()
        };
        if let Some(handle) = handle {
            let child = {
                let mut guard = handle.process.lock().await;
                guard.take()
            };
            if let Some(mut child) = child {
                let _ = child.start_kill();
                match tokio::time::timeout(self.options.stop_timeout, child.wait()).await {
                    Ok(_) => {}
                    Err(_) => {
                        tokio::spawn(async move {
                            let _ = child.wait().await;
                        });
                    }
                }
            }
        }
        self.lock_state().stopping = false;
    }
}

/// TS `message.error.slice(0, 300)` (`runtime.ts:84`) — chars, as with
/// the recorded download error (`model.ts:151`).
fn truncate_worker_error(message: &str) -> String {
    message.chars().take(300).collect()
}

/// Frame one transcribe request for the worker (spike §4.1):
/// `u32le len | u64le id | u8 kind=1 | u32le pcm_len | pcm s16le`.
fn encode_worker_request(id: u64, pcm: &[i16]) -> Vec<u8> {
    let pcm_len = pcm.len() * 2;
    let mut out = Vec::with_capacity(4 + 13 + pcm_len);
    out.extend_from_slice(&((13 + pcm_len) as u32).to_le_bytes());
    out.extend_from_slice(&id.to_le_bytes());
    out.push(1);
    out.extend_from_slice(&(pcm_len as u32).to_le_bytes());
    for s in pcm {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[async_trait]
impl LocalTranscriber for LocalSttService {
    /// TS `transcribeParakeet` (`http.ts:52-58`) over the supervisor:
    /// removal fence → missing-model → (empty → `""`, no spawn) →
    /// supervised worker call. Fence/missing strings propagate
    /// verbatim; busy/crash/timeout map to the generic 502
    /// (spike §4.2 decision).
    async fn transcribe(&self, pcm: &[i16]) -> Result<String, SttError> {
        if self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .removal
            .is_some()
        {
            return Err(SttError::http(502, "Model removal is in progress"));
        }
        let Some(dir) = self.directory() else {
            return Err(SttError::http(
                502,
                crate::stt::PARAKEET_UNAVAILABLE_MESSAGE,
            ));
        };
        if pcm.is_empty() {
            return Ok(String::new());
        }
        if pcm.len() * 2 > lh_core::dictation::DICTATION_MAX_PCM_BYTES {
            return Err(SttError::http(502, "Invalid on-device audio size"));
        }
        self.worker.transcribe(&dir, pcm).await
    }
}

// ─── App surface (STT4c's lh-http maps these onto the TS envelopes) ─────────

impl App {
    /// The Parakeet model status (TS `localSttStatusResponse`,
    /// `http.ts:25-28`). Typed; lh-http (STT4c) renders
    /// [`LocalSttStatus::to_json_value`] under `no-store`.
    pub fn parakeet_model_status(&self) -> LocalSttStatus {
        self.inner.local_stt.status()
    }

    /// Fire-and-forget model download (TS `localSttDownloadResponse`,
    /// `http.ts:31-36`): `409 "Model removal is in progress"` while a
    /// removal runs; otherwise starts (or joins) the download and echoes
    /// the immediate status — failures surface only in later polls.
    pub fn parakeet_model_download(&self) -> Result<LocalSttStatus, SttError> {
        self.inner.local_stt.download()
    }

    /// Remove the Parakeet model (TS `localSttRemoveResponse`,
    /// `http.ts:39-50`): shared single-flight removal; success echoes the
    /// (missing) status, filesystem failure is the TS `500` string.
    pub async fn parakeet_model_remove(&self) -> Result<LocalSttStatus, SttError> {
        self.inner.local_stt.remove().await
    }
}

// ─── Streaming SHA-256 (FIPS 180-4) ─────────────────────────────────────────
// lh-server carries no `sha2` dependency edge this batch (Cargo.toml is
// frozen for STT4a; the hand-rolled precedent is `plugin_host.rs`'s
// "SHA-256 (FIPS 180-4, no new dependency edge for lh-server)"). TS hashes
// incrementally while streaming (model.ts:100,108,119). Follow-up: hoist
// one shared hasher when the freeze lifts.

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

struct StreamingSha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffer_len: usize,
    total: u64,
}

impl StreamingSha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buffer: [0; 64],
            buffer_len: 0,
            total: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        if self.buffer_len > 0 {
            let take = (64 - self.buffer_len).min(data.len());
            self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&data[..take]);
            self.buffer_len += take;
            data = &data[take..];
            if self.buffer_len == 64 {
                let block = self.buffer;
                self.compress(&block);
                self.buffer_len = 0;
            }
        }
        while data.len() >= 64 {
            let (block, rest) = data.split_at(64);
            let mut arr = [0u8; 64];
            arr.copy_from_slice(block);
            self.compress(&arr);
            data = rest;
        }
        // Stash the <64-byte remainder only when the buffer is empty
        // (initially, or just compressed): a partial top-up above owns
        // the bytes already copied and must keep its length.
        if !data.is_empty() {
            debug_assert_eq!(self.buffer_len, 0);
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffer_len = data.len();
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h) = (
            self.state[0],
            self.state[1],
            self.state[2],
            self.state[3],
            self.state[4],
            self.state[5],
            self.state[6],
            self.state[7],
        );
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }

    fn hex_digest(mut self) -> String {
        let bit_len = self.total.wrapping_mul(8);
        self.update(&[0x80]);
        while self.buffer_len != 56 {
            self.update(&[0]);
        }
        // update() counted padding into total; append the length by hand.
        self.buffer[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buffer;
        self.compress(&block);
        let mut out = String::with_capacity(64);
        for word in self.state {
            out.push_str(&format!("{word:08x}"));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Once;

    use crate::{App, AppConfig};

    // FIPS-known vectors pin the streaming hasher (message split across
    // update() calls must not change the digest — TS hashes per chunk).
    #[test]
    fn sha256_known_vectors() {
        let digest = |parts: &[&[u8]]| {
            let mut h = StreamingSha256::new();
            for p in parts {
                h.update(p);
            }
            h.hex_digest()
        };
        assert_eq!(
            digest(&[b""]),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            digest(&[b"abc"]),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            digest(&[b"a", b"b", b"c"]),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            digest(&[b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"]),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    // parity: learnharness/tests/local-stt-model.test.ts:80-84
    #[test]
    fn real_spec_pin() {
        assert_eq!(PARAKEET_V3.revision.len(), 40);
        assert!(PARAKEET_V3
            .revision
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        let names: Vec<&str> = PARAKEET_V3.files.iter().map(|f| f.name).collect();
        assert_eq!(
            names,
            [
                "tokens.txt",
                "decoder.int8.onnx",
                "joiner.int8.onnx",
                "encoder.int8.onnx"
            ]
        );
        let sizes: Vec<u64> = PARAKEET_V3.files.iter().map(|f| f.size).collect();
        assert_eq!(sizes, [93_939, 11_845_274, 6_355_277, 652_282_294]);
        for file in PARAKEET_V3.files {
            assert_eq!(file.sha256.len(), 64);
            assert!(file
                .sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        }
        assert_eq!(PARAKEET_V3.total_bytes(), 670_576_784);
        assert_eq!(
            model_file_url(&PARAKEET_V3, "tokens.txt"),
            "https://huggingface.co/csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8/resolve/ed5d745623472f97cfc2e6c2916ee248798fc5a8/tokens.txt"
        );
    }

    // The TS fixture spec (local-stt-model.test.ts:9-12): one 3-byte file.
    const FIXTURE_FILES: &[ParakeetModelFile] = &[ParakeetModelFile {
        name: "tokens.txt",
        size: 3,
        sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
    }];
    const FIXTURE_SPEC: ParakeetModelSpec = ParakeetModelSpec {
        id: "fixture",
        label: "Fixture",
        repo: "repo/model",
        revision: "revision",
        files: FIXTURE_FILES,
    };

    fn chunk_stream(body: &[u8], chunks: usize) -> ModelChunkStream {
        let n = chunks.max(1);
        let per = body.len().div_ceil(n).max(1);
        let items: Vec<Result<Vec<u8>, String>> =
            body.chunks(per).map(|c| Ok(c.to_vec())).collect();
        Box::pin(futures_util::stream::iter(items))
    }

    struct BodyFetch {
        body: Vec<u8>,
        chunks: usize,
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl ModelFetch for BodyFetch {
        async fn fetch(&self, _url: &str) -> Result<ModelChunkStream, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(chunk_stream(&self.body, self.chunks))
        }
    }

    struct FailFetch {
        message: String,
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl ModelFetch for FailFetch {
        async fn fetch(&self, _url: &str) -> Result<ModelChunkStream, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(self.message.clone())
        }
    }

    struct PendingFetch {
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl ModelFetch for PendingFetch {
        async fn fetch(&self, _url: &str) -> Result<ModelChunkStream, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(Box::pin(futures_util::stream::pending()))
        }
    }

    struct GatedFetch {
        gate: Arc<tokio::sync::Notify>,
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl ModelFetch for GatedFetch {
        async fn fetch(&self, _url: &str) -> Result<ModelChunkStream, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.gate.notified().await;
            Ok(chunk_stream(b"abc", 1))
        }
    }

    fn fixture_service(
        fetch: Arc<dyn ModelFetch>,
        stall: Duration,
    ) -> (Arc<LocalSttService>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("model");
        let svc = Arc::new(LocalSttService::with_spec(
            FIXTURE_SPEC,
            root,
            fetch,
            stall,
            Duration::from_secs(30),
        ));
        (svc, dir)
    }

    async fn wait_until(what: &str, mut pred: impl FnMut() -> bool) {
        for _ in 0..2000 {
            if pred() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!("timed out waiting for {what}");
    }

    fn is_ready(svc: &LocalSttService) -> bool {
        matches!(svc.status().state, LocalSttModelState::Ready)
    }

    fn missing_error(svc: &LocalSttService) -> Option<String> {
        match svc.status().state {
            LocalSttModelState::Missing { error } => error,
            _ => None,
        }
    }

    // parity: local-stt-model.test.ts:29-30 (status alone does not fetch)
    // + http.ts:25-28 key order (state,totalBytes,id,label).
    #[tokio::test]
    async fn absent_status_never_fetches_and_shapes_like_ts() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (svc, _dir) = fixture_service(
            Arc::new(BodyFetch {
                body: b"abc".to_vec(),
                chunks: 1,
                calls: calls.clone(),
            }),
            Duration::from_secs(60),
        );
        let status = svc.status();
        assert_eq!(status.state, LocalSttModelState::Missing { error: None });
        assert_eq!(svc.directory(), None);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            serde_json::to_string(&status.to_json_value()).unwrap(),
            r#"{"model":{"state":"missing","totalBytes":3,"id":"fixture","label":"Fixture"}}"#
        );
    }

    // parity: local-stt-model.test.ts:21-43 (download verifies + publishes;
    // single-flight promise shared at :32; partial gone; remove → missing).
    #[tokio::test]
    async fn download_publishes_by_rename_and_remove_clears() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (svc, _dir) = fixture_service(
            Arc::new(BodyFetch {
                body: b"abc".to_vec(),
                chunks: 3,
                calls: calls.clone(),
            }),
            Duration::from_secs(60),
        );
        let echo = svc.download().unwrap();
        assert!(matches!(
            echo.state,
            LocalSttModelState::Downloading { .. } | LocalSttModelState::Ready
        ));
        wait_until("ready", || is_ready(&svc)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(svc.directory(), Some(svc.dir().to_path_buf()));
        assert_eq!(fs::read(svc.dir().join("tokens.txt")).unwrap(), b"abc");
        assert!(!svc.partial_dir().exists());
        // Installed: a second download is a no-op (model.ts:145).
        let echo = svc.download().unwrap();
        assert_eq!(echo.state, LocalSttModelState::Ready);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let after = svc.remove().await.unwrap();
        assert_eq!(after.state, LocalSttModelState::Missing { error: None });
        assert!(!svc.dir().exists());
    }

    // parity: local-stt-model.test.ts:31-35 (second download() joins the
    // same operation; directory() null while downloading).
    #[tokio::test]
    async fn download_is_single_flight_while_gated() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let gate = Arc::new(tokio::sync::Notify::new());
        let (svc, _dir) = fixture_service(
            Arc::new(GatedFetch {
                gate: gate.clone(),
                calls: calls.clone(),
            }),
            Duration::from_secs(60),
        );
        let first = svc.download().unwrap();
        assert_eq!(
            first.state,
            LocalSttModelState::Downloading { received_bytes: 0 }
        );
        wait_until("fetch entered", || calls.load(Ordering::SeqCst) == 1).await;
        let second = svc.download().unwrap();
        assert_eq!(second.state, first.state);
        assert_eq!(svc.directory(), None);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        gate.notify_one();
        wait_until("ready", || is_ready(&svc)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    // parity: local-stt-model.test.ts:45-54 (wrong hash / short / oversized
    // rejected with the TS strings, partial cleaned, nothing published).
    #[tokio::test]
    async fn bad_bodies_rejected_and_partial_cleaned() {
        for (body, expected) in [
            (
                &b"bad"[..],
                "Model integrity check failed (checksum mismatch)",
            ),
            (&b"ab"[..], "Download ended early"),
            (&b"abcd"[..], "Download is larger than expected"),
        ] {
            let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let (svc, _dir) = fixture_service(
                Arc::new(BodyFetch {
                    body: body.to_vec(),
                    chunks: 1,
                    calls,
                }),
                Duration::from_secs(60),
            );
            // Fire-and-forget: the start itself never errors (http.ts:34).
            svc.download().unwrap();
            wait_until("missing with error", || missing_error(&svc).is_some()).await;
            assert_eq!(missing_error(&svc).as_deref(), Some(expected));
            assert_eq!(svc.directory(), None);
            assert!(!svc.dir().exists(), "no final dir for {body:?}");
            assert!(!svc.partial_dir().exists(), "no partial for {body:?}");
        }
    }

    // parity: http.ts:33-34 (errors surface only in status) over the
    // model.ts:98 `Download failed: HTTP {status}` string the production
    // fetch produces (injected verbatim by the fake).
    #[tokio::test]
    async fn fetch_failure_lands_in_status_only() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (svc, _dir) = fixture_service(
            Arc::new(FailFetch {
                message: "Download failed: HTTP 500".to_string(),
                calls,
            }),
            Duration::from_secs(60),
        );
        svc.download().unwrap();
        wait_until("missing with error", || missing_error(&svc).is_some()).await;
        assert_eq!(
            missing_error(&svc).as_deref(),
            Some("Download failed: HTTP 500")
        );
        assert!(!svc.dir().exists());
        assert!(!svc.partial_dir().exists());
        assert_eq!(
            serde_json::to_string(&svc.status().to_json_value()).unwrap(),
            r#"{"model":{"state":"missing","totalBytes":3,"error":"Download failed: HTTP 500","id":"fixture","label":"Fixture"}}"#
        );
    }

    // parity: local-stt-model.test.ts:68-78 (stall watchdog; here a 10 ms
    // stall against a never-yielding stream — TS stallMs: 10).
    #[tokio::test]
    async fn stalled_download_reports_error_without_publishing() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (svc, _dir) =
            fixture_service(Arc::new(PendingFetch { calls }), Duration::from_millis(10));
        svc.download().unwrap();
        wait_until("missing with error", || missing_error(&svc).is_some()).await;
        assert_eq!(
            missing_error(&svc).as_deref(),
            Some("Model download stalled")
        );
        assert!(!svc.dir().exists());
        assert!(!svc.partial_dir().exists());
    }

    // parity: local-stt-model.test.ts:56-66 (removal aborts the fetch and
    // waits for cleanup; no lastError — plain missing).
    #[tokio::test]
    async fn removal_aborts_download_and_leaves_no_error() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (svc, _dir) =
            fixture_service(Arc::new(PendingFetch { calls }), Duration::from_secs(60));
        svc.download().unwrap();
        wait_until("downloading", || {
            matches!(svc.status().state, LocalSttModelState::Downloading { .. })
        })
        .await;
        let after = svc.remove().await.unwrap();
        assert_eq!(after.state, LocalSttModelState::Missing { error: None });
        assert_eq!(
            serde_json::to_string(&svc.status().to_json_value()).unwrap(),
            r#"{"model":{"state":"missing","totalBytes":3,"id":"fixture","label":"Fixture"}}"#
        );
        assert!(!svc.partial_dir().exists());
    }

    // parity: local-stt-http.test.ts:40-54 at the service seam (the HTTP
    // 409 envelope mapping is STT4c): POST during removal → 409 fence;
    // concurrent removes share one removal; after removal a fresh
    // download may start.
    #[tokio::test]
    async fn removal_fences_download_and_concurrent_removes_share() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let gate = Arc::new(tokio::sync::Notify::new());
        let (svc, _dir) = fixture_service(
            Arc::new(GatedFetch {
                gate: gate.clone(),
                calls: calls.clone(),
            }),
            Duration::from_secs(60),
        );
        svc.download().unwrap();
        wait_until("fetch entered", || calls.load(Ordering::SeqCst) == 1).await;

        // Poll the removal future once: it installs the fence (and spawns
        // the shared removal) synchronously, then pends on completion —
        // deterministic, unlike racing a spawned task (cf. the TS
        // fixture's held worker-stop promise, local-stt-http.test.ts:12,23).
        use futures_util::Future;
        use std::task::{Context, Poll};
        let waker = futures_util::task::noop_waker();
        let mut cx = Context::from_waker(&waker);
        let mut first = Box::pin(svc.remove());
        assert!(
            matches!(first.as_mut().poll(&mut cx), Poll::Pending),
            "removal pends on the gated download's cleanup"
        );
        let err = svc.download().unwrap_err();
        assert_eq!(err.status(), 409);
        assert_eq!(err.message(), "Model removal is in progress");
        // A concurrent remove joins the same shared removal.
        let mut second = Box::pin(svc.remove());
        assert!(matches!(second.as_mut().poll(&mut cx), Poll::Pending));
        gate.notify_one();
        let first = first.await.unwrap();
        let second = second.await.unwrap();
        assert_eq!(first.state, LocalSttModelState::Missing { error: None });
        assert_eq!(second.state, first.state);
        assert!(!svc.partial_dir().exists());

        // The fence lifts with the removal; a new download proceeds.
        svc.download().unwrap();
        wait_until("ready after removal", || is_ready(&svc)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    // ─── Supervisor tests (STT4b, spike §6): stub worker speaking the
    // §4.1 framing, injected via the worker-path seam. No model, no
    // network. parity: local-stt-http.test.ts:29-54 fence semantics +
    // runtime.ts supervisor laws (:131-166).

    const STUB_WORKER_PY: &str = r##"#!/usr/bin/python3
import os, struct, sys, time
base = os.path.dirname(os.path.abspath(__file__))
def read_mode():
    try:
        return open(os.path.join(base, "mode")).read().strip()
    except OSError:
        return "happy"
def read_frame():
    hdr = b""
    while len(hdr) < 4:
        chunk = sys.stdin.buffer.read(4 - len(hdr))
        if not chunk:
            return None
        hdr += chunk
    ln = struct.unpack("<I", hdr)[0]
    data = b""
    while len(data) < ln:
        chunk = sys.stdin.buffer.read(ln - len(data))
        if not chunk:
            return None
        data += chunk
    return data
with open(os.path.join(base, "pid"), "w") as f:
    f.write(str(os.getpid()))
mode0 = read_mode()
if mode0 == "die_once":
    counter_path = os.path.join(base, "counter")
    try:
        n = int(open(counter_path).read().strip())
    except (OSError, ValueError):
        n = 0
    n += 1
    with open(counter_path, "w") as f:
        f.write(str(n))
    if n == 1:
        read_frame()
        os._exit(3)
while True:
    data = read_frame()
    if data is None:
        break
    rid = struct.unpack("<Q", data[:8])[0]
    with open(os.path.join(base, "received"), "a") as f:
        f.write("x")
    mode = read_mode()
    if mode == "hang":
        while True:
            time.sleep(60)
    elif mode == "slow":
        time.sleep(0.8)
        status, payload = 0, b"stub transcript"
    elif mode == "error":
        status, payload = 1, b"E" * 400
    else:
        status, payload = 0, b"stub transcript"
    reply = struct.pack("<Q", rid) + bytes([status]) + payload
    sys.stdout.buffer.write(struct.pack("<I", len(reply)) + reply)
    sys.stdout.buffer.flush()
"##;

    fn write_stub_worker(dir: &Path, mode: &str) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        let script = dir.join("stub-worker");
        fs::write(&script, STUB_WORKER_PY).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        }
        set_stub_mode(dir, mode);
        script
    }

    fn set_stub_mode(dir: &Path, mode: &str) {
        fs::write(dir.join("mode"), mode).unwrap();
    }

    fn worker_options(
        worker_path: Option<PathBuf>,
        request: Duration,
        idle: Duration,
        stop: Duration,
    ) -> WorkerOptions {
        WorkerOptions {
            request_timeout: request,
            idle_timeout: idle,
            stop_timeout: stop,
            worker_path,
        }
    }

    fn worker_fixture(
        options: WorkerOptions,
        seed_installed: bool,
    ) -> (Arc<LocalSttService>, tempfile::TempDir) {
        let root = tempfile::tempdir().unwrap();
        let model_dir = root.path().join("model");
        if seed_installed {
            fs::create_dir_all(&model_dir).unwrap();
            seed_sparse(&model_dir.join("tokens.txt"), 3);
        }
        let svc = Arc::new(LocalSttService::with_spec_and_worker(
            FIXTURE_SPEC,
            model_dir,
            Arc::new(PendingFetch {
                calls: Arc::new(AtomicUsize::new(0)),
            }),
            Duration::from_secs(60),
            Duration::from_secs(30),
            options,
        ));
        (svc, root)
    }

    fn stub_dir(root: &Path) -> PathBuf {
        root.join("stub")
    }

    fn loud_pcm() -> Vec<i16> {
        vec![1000; 1600]
    }

    fn assert_generic(err: &SttError) {
        assert_eq!(err.status(), 502);
        assert_eq!(err.message(), crate::stt::GENERIC_TRANSCRIPTION_FAILURE);
    }

    // parity: runtime.ts:136 (empty → "" without spawning) + happy
    // framed reply round-trip through the real service seam.
    #[tokio::test]
    async fn supervisor_happy_reply_and_empty_pcm_never_spawns() {
        let root = tempfile::tempdir().unwrap();
        let script = write_stub_worker(&stub_dir(root.path()), "happy");
        let (svc, _model) = worker_fixture(
            worker_options(
                Some(script),
                Duration::from_secs(5),
                Duration::from_secs(60),
                Duration::from_secs(2),
            ),
            true,
        );
        assert_eq!(svc.transcribe(&[]).await.unwrap(), "");
        assert!(
            !stub_dir(root.path()).join("pid").exists(),
            "empty PCM must not spawn a worker (runtime.ts:136)"
        );
        assert_eq!(
            svc.transcribe(&loud_pcm()).await.unwrap(),
            "stub transcript"
        );
    }

    // parity: http.ts:52-58 admission gate via the real service —
    // missing model exact string, no spawn; production App path is
    // pinned by stt_batch.rs `parakeet_unavailable_is_honest`.
    #[tokio::test]
    async fn supervisor_missing_model_exact_string_and_no_spawn() {
        let root = tempfile::tempdir().unwrap();
        let script = write_stub_worker(&stub_dir(root.path()), "happy");
        let (svc, _model) = worker_fixture(
            worker_options(
                Some(script),
                Duration::from_secs(5),
                Duration::from_secs(60),
                Duration::from_secs(2),
            ),
            false,
        );
        let err = svc.transcribe(&loud_pcm()).await.unwrap_err();
        assert_eq!(err.status(), 502);
        assert_eq!(
            err.message(),
            "The on-device speech model is not downloaded"
        );
        assert!(!stub_dir(root.path()).join("pid").exists());
    }

    // parity: local-stt-http.test.ts:40-54 fence — transcribe during
    // removal → "Model removal is in progress" (http.ts:54).
    #[tokio::test]
    async fn supervisor_transcribe_during_removal_is_fenced() {
        let calls = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(tokio::sync::Notify::new());
        let (svc, _dir) = fixture_service(
            Arc::new(GatedFetch {
                gate: gate.clone(),
                calls: calls.clone(),
            }),
            Duration::from_secs(60),
        );
        svc.download().unwrap();
        wait_until("fetch entered", || calls.load(Ordering::SeqCst) == 1).await;
        use futures_util::Future;
        use std::task::{Context, Poll};
        let waker = futures_util::task::noop_waker();
        let mut cx = Context::from_waker(&waker);
        let mut removal = Box::pin(svc.remove());
        assert!(matches!(removal.as_mut().poll(&mut cx), Poll::Pending));
        let err = svc.transcribe(&loud_pcm()).await.unwrap_err();
        assert_eq!(err.status(), 502);
        assert_eq!(err.message(), "Model removal is in progress");
        gate.notify_one();
        removal.await.unwrap();
        // After removal the fence lifts; missing-model string returns.
        let err = svc.transcribe(&loud_pcm()).await.unwrap_err();
        assert_eq!(
            err.message(),
            "The on-device speech model is not downloaded"
        );
    }

    // parity: runtime.ts:131-135 — one clip in flight; the second
    // caller is rejected (→ generic 502), the first still completes.
    #[tokio::test]
    async fn supervisor_busy_second_caller_rejected() {
        let root = tempfile::tempdir().unwrap();
        let script = write_stub_worker(&stub_dir(root.path()), "slow");
        let (svc, _model) = worker_fixture(
            worker_options(
                Some(script),
                Duration::from_secs(5),
                Duration::from_secs(60),
                Duration::from_secs(2),
            ),
            true,
        );
        let received = stub_dir(root.path()).join("received");
        let first_svc = svc.clone();
        let first = tokio::spawn(async move { first_svc.transcribe(&loud_pcm()).await });
        wait_until("stub received request", || received.exists()).await;
        let started = std::time::Instant::now();
        let err = svc.transcribe(&loud_pcm()).await.unwrap_err();
        assert!(
            started.elapsed() < Duration::from_millis(400),
            "busy rejection is immediate, no queue"
        );
        assert_generic(&err);
        assert_eq!(first.await.unwrap().unwrap(), "stub transcript");
    }

    // parity: runtime.ts:88-101 — child dies mid-request → generic
    // failure, slot cleared, next call respawns a fresh child.
    #[tokio::test]
    async fn supervisor_child_death_mid_request_then_respawn() {
        let root = tempfile::tempdir().unwrap();
        let script = write_stub_worker(&stub_dir(root.path()), "die_once");
        let (svc, _model) = worker_fixture(
            worker_options(
                Some(script),
                Duration::from_secs(5),
                Duration::from_secs(60),
                Duration::from_secs(2),
            ),
            true,
        );
        let err = svc.transcribe(&loud_pcm()).await.unwrap_err();
        assert_generic(&err);
        assert_eq!(
            svc.transcribe(&loud_pcm()).await.unwrap(),
            "stub transcript",
            "next call respawns after the crash"
        );
    }

    // parity: runtime.ts:7,112 — request deadline kills a
    // never-replying child; the reply wait must not hang.
    #[tokio::test]
    async fn supervisor_request_timeout_kills_and_recovers() {
        let root = tempfile::tempdir().unwrap();
        let script = write_stub_worker(&stub_dir(root.path()), "hang");
        let (svc, _model) = worker_fixture(
            worker_options(
                Some(script),
                Duration::from_millis(150),
                Duration::from_secs(60),
                Duration::from_secs(2),
            ),
            true,
        );
        let started = std::time::Instant::now();
        let err = svc.transcribe(&loud_pcm()).await.unwrap_err();
        assert_generic(&err);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "deadline kills promptly, took {:?}",
            started.elapsed()
        );
        set_stub_mode(&stub_dir(root.path()), "happy");
        assert_eq!(
            svc.transcribe(&loud_pcm()).await.unwrap(),
            "stub transcript",
            "killed child is respawned on the next call"
        );
    }

    // parity: runtime.ts:84 — worker error reply is truncated to 300
    // chars server-side and mapped to the generic 502 (spike §4.2);
    // the child survives an error reply (TS rejects pending, keeps
    // worker), proven by the follow-up happy reply on the same child.
    #[tokio::test]
    async fn supervisor_worker_error_reply_generic_and_child_kept() {
        let root = tempfile::tempdir().unwrap();
        let script = write_stub_worker(&stub_dir(root.path()), "error");
        let (svc, _model) = worker_fixture(
            worker_options(
                Some(script),
                Duration::from_secs(5),
                Duration::from_secs(60),
                Duration::from_secs(2),
            ),
            true,
        );
        let err = svc.transcribe(&loud_pcm()).await.unwrap_err();
        assert_generic(&err);
        set_stub_mode(&stub_dir(root.path()), "happy");
        assert_eq!(
            svc.transcribe(&loud_pcm()).await.unwrap(),
            "stub transcript"
        );
    }

    // parity: runtime.ts:6,146-150 — idle child reaped after the idle
    // timeout (short injected value here).
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn supervisor_idle_child_reaped() {
        let root = tempfile::tempdir().unwrap();
        let script = write_stub_worker(&stub_dir(root.path()), "happy");
        let (svc, _model) = worker_fixture(
            worker_options(
                Some(script),
                Duration::from_secs(5),
                Duration::from_millis(120),
                Duration::from_secs(2),
            ),
            true,
        );
        assert_eq!(
            svc.transcribe(&loud_pcm()).await.unwrap(),
            "stub transcript"
        );
        let pid_file = stub_dir(root.path()).join("pid");
        wait_until("stub pid file", || pid_file.exists()).await;
        let pid: u32 = fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let proc = PathBuf::from(format!("/proc/{pid}"));
        wait_until("idle child reaped", || !proc.exists()).await;
    }

    // parity: runtime.ts:153-166 — stop() during a pending request
    // unblocks it promptly (killed child EOFs the read).
    #[tokio::test]
    async fn supervisor_stop_unblocks_pending_request() {
        let root = tempfile::tempdir().unwrap();
        let script = write_stub_worker(&stub_dir(root.path()), "hang");
        let (svc, _model) = worker_fixture(
            worker_options(
                Some(script),
                Duration::from_secs(30),
                Duration::from_secs(60),
                Duration::from_secs(2),
            ),
            true,
        );
        let received = stub_dir(root.path()).join("received");
        let pending_svc = svc.clone();
        let pending = tokio::spawn(async move { pending_svc.transcribe(&loud_pcm()).await });
        wait_until("stub received request", || received.exists()).await;
        let started = std::time::Instant::now();
        svc.worker.stop().await;
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "stop waits ≤ stop timeout, took {:?}",
            started.elapsed()
        );
        let err = pending.await.unwrap().unwrap_err();
        assert_generic(&err);
        set_stub_mode(&stub_dir(root.path()), "happy");
        assert_eq!(
            svc.transcribe(&loud_pcm()).await.unwrap(),
            "stub transcript"
        );
    }

    // Discovery seam (spike §4.4): LH_STT_WORKER_PATH env, read at
    // spawn time when no explicit worker_path is configured. Other
    // supervisor tests inject explicitly, so this env mutation cannot
    // cross-talk with them.
    #[tokio::test]
    async fn supervisor_discovers_worker_via_env_seam() {
        let root = tempfile::tempdir().unwrap();
        let script = write_stub_worker(&stub_dir(root.path()), "happy");
        let (svc, _model) = worker_fixture(
            worker_options(
                None,
                Duration::from_secs(5),
                Duration::from_secs(60),
                Duration::from_secs(2),
            ),
            true,
        );
        std::env::set_var(WORKER_PATH_ENV, &script);
        let result = svc.transcribe(&loud_pcm()).await;
        std::env::remove_var(WORKER_PATH_ENV);
        assert_eq!(result.unwrap(), "stub transcript");
    }

    fn seed_sparse(dir: &Path, size: u64) {
        let f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(dir)
            .unwrap();
        f.set_len(size).unwrap();
    }

    // parity: model.ts:73-83 (size-only recognition — a TS-downloaded
    // model under the same data dir is ready with no fetch at all).
    #[tokio::test]
    async fn preseeded_correct_size_files_recognized_without_fetch() {
        let data = tempfile::tempdir().unwrap();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let svc = Arc::new(LocalSttService::with_spec(
            PARAKEET_V3,
            model_dir_for_data_dir(data.path(), &PARAKEET_V3),
            Arc::new(FailFetch {
                message: "must not be called".to_string(),
                calls: calls.clone(),
            }),
            Duration::from_secs(60),
            Duration::from_secs(30),
        ));
        assert_eq!(
            svc.status().state,
            LocalSttModelState::Missing { error: None }
        );
        fs::create_dir_all(svc.dir()).unwrap();
        for file in PARAKEET_V3.files {
            seed_sparse(&svc.dir().join(file.name), file.size);
        }
        assert_eq!(svc.status().state, LocalSttModelState::Ready);
        assert_eq!(svc.directory(), Some(svc.dir().to_path_buf()));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        // One short file → missing (model.ts:76-79).
        let short = svc.dir().join("tokens.txt");
        fs::OpenOptions::new()
            .write(true)
            .open(&short)
            .unwrap()
            .set_len(1)
            .unwrap();
        assert_eq!(
            svc.status().state,
            LocalSttModelState::Missing { error: None }
        );
        assert_eq!(svc.directory(), None);
    }

    // parity: model.ts:73-83 (lstat semantics): a lone `.partial` is not
    // installed; a symlinked file is not a regular file → missing.
    #[tokio::test]
    async fn partial_alone_and_symlinked_file_are_missing() {
        let data = tempfile::tempdir().unwrap();
        let (_, _keep) = fixture_service(
            Arc::new(PendingFetch {
                calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            }),
            Duration::from_secs(60),
        );
        let svc = Arc::new(LocalSttService::with_spec(
            FIXTURE_SPEC,
            model_dir_for_data_dir(data.path(), &FIXTURE_SPEC),
            Arc::new(PendingFetch {
                calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            }),
            Duration::from_secs(60),
            Duration::from_secs(30),
        ));
        fs::create_dir_all(svc.partial_dir()).unwrap();
        seed_sparse(&svc.partial_dir().join("tokens.txt"), 3);
        assert_eq!(
            svc.status().state,
            LocalSttModelState::Missing { error: None }
        );

        #[cfg(unix)]
        {
            fs::create_dir_all(svc.dir()).unwrap();
            let target = data.path().join("real-tokens.txt");
            seed_sparse(&target, 3);
            std::os::unix::fs::symlink(&target, svc.dir().join("tokens.txt")).unwrap();
            assert_eq!(
                svc.status().state,
                LocalSttModelState::Missing { error: None }
            );
            assert_eq!(svc.directory(), None);
        }
    }

    // App wiring smoke: the Inner slot on an empty temp data dir answers
    // the lh-http absent-model shape (STT4c delegates the routes here).
    static ENV_ONCE: Once = Once::new();

    fn ignore_env_keys() {
        ENV_ONCE.call_once(|| {
            std::env::set_var("LH_IGNORE_ENV_KEYS", "1");
        });
    }

    // parity: src/server/local-stt/http.ts:25-28 (absent-model echo).
    #[tokio::test]
    async fn app_faces_on_empty_data_dir_echo_absent_model() {
        ignore_env_keys();
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let auth_file = dir.path().join("auth.json");
        fs::write(&auth_file, "{}").unwrap();
        let config = AppConfig {
            data_dir: data_dir.clone(),
            auth_file,
            sidecar: lh_pi_client::SidecarConfig::discover(),
            faux_scripts: Some(Arc::new(Mutex::new(
                VecDeque::<lh_pi_protocol::FauxScript>::new(),
            ))),
            job_faux_scripts: Some(Arc::new(Mutex::new(std::collections::HashMap::new()))),
            enable_compaction: true,
            enable_extraction: true,
            prepare_stages: None,
        };
        let app = App::start(config).await.expect("app start");
        let status = app.parakeet_model_status();
        assert_eq!(
            status.to_json_value(),
            serde_json::json!({
                "model": {
                    "state": "missing",
                    "totalBytes": 670_576_784,
                    "id": "parakeet-tdt-0.6b-v3-int8",
                    "label": "Parakeet v3",
                }
            })
        );
        let after = app.parakeet_model_remove().await.unwrap();
        assert_eq!(after.state, LocalSttModelState::Missing { error: None });
    }
}
