//! Managed Parakeet local-model service (STT4a): the status / download /
//! remove state machine for the on-device speech model. Inference itself
//! lands in STT4b (`lh-stt-worker` + supervisor); until then the batch
//! parakeet path stays honestly unavailable through
//! `crate::stt::UnavailableLocalTranscriber` (byte-identical 502).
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
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::app::App;
use crate::stt::SttError;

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
    /// single-flight — concurrent callers share one removal; aborts any
    /// active download and awaits its cleanup; deletes the final dir and
    /// the `.partial` staging dir (absent = success). The STT4b worker
    /// stop slots in ahead of the abort (TS `transcriber.stop()`,
    /// `http.ts:41`) — no worker exists yet. Filesystem failure maps to
    /// the TS `500` envelope string.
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
    // STT4b: `transcriber.stop()` precedes this (http.ts:41) — no worker
    // exists in STT4a.
    let active = job.state.lock().unwrap().active.take();
    if let Some(active) = active {
        active.token.cancel();
        let _ = active.join.await;
    }
    job.state.lock().unwrap().last_error = None;
    remove_tree_force(&job.dir)?;
    remove_tree_force(&job.partial)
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
