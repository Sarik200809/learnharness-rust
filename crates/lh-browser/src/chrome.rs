//! [`SystemChromeVerifier`]: a lazy, persistent system-Chrome session
//! speaking CDP over a loopback WebSocket.
//!
//! Parity: `learnharness/src/agent/subagents/headless.ts` —
//! `withBrowserPage` serialization (:258-308), `loadIsolatedPage`
//! isolation/cleanup (:335-364), `runDemoOnPage` collectors (:374-422).
//! Differences from TS are the delegated Batch V2 defaults: system
//! Chrome only (no Electron helper), puppeteer replaced by a thin
//! hand-rolled CDP client (tokio-tungstenite), and `setContent`
//! replaced by an evaluated `document.open/write/close` on
//! `about:blank` (same retained origin; spiked live — see tests/origin).

use crate::discovery::find_browser_exe;
use crate::format::{
    format_console_args, format_exception, is_allowed_scheme, parse_version_response,
};
use crate::{BrowserError, DemoRunResult, DemoVerifier, RunDemoOptions, UNAVAILABLE_MESSAGE};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::Child;
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::MaybeTlsStream;

const LAUNCH_BUDGET: Duration = Duration::from_secs(15);
const RESET_TIMEOUT: Duration = Duration::from_secs(5);
const LOAD_TIMEOUT: Duration = Duration::from_secs(30);
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// Bounded waits inside `shutdown()` so it can never hang forever.
const SHUTDOWN_SEND_TIMEOUT: Duration = Duration::from_secs(2);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
const SHUTDOWN_ABORT_GRACE: Duration = Duration::from_secs(1);
const CANCEL_SEND_TIMEOUT: Duration = Duration::from_millis(500);
/// Collector DoS caps: at most this many entries per list/map, messages
/// truncated to this many bytes on a char boundary.
const MAX_COLLECTOR_ITEMS: usize = 200;
const MAX_COLLECTOR_MESSAGE_BYTES: usize = 4096;
/// Demo HTML larger than this is rejected before launch/load.
const MAX_HTML_BYTES: usize = 8 * 1024 * 1024;
/// `settle_ms` is clamped to this ceiling.
const MAX_SETTLE_MS: u64 = 60_000;

type Ws = tokio_tungstenite::WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Per-run collector state, written by the session task and snapshotted
/// by the run that activated it. Mirrors the three puppeteer page
/// listeners in `runDemoOnPage` (headless.ts:382-389).
#[derive(Default)]
struct CollectorState {
    active: bool,
    console_errors: Vec<String>,
    page_errors: Vec<String>,
    failed_requests: Vec<String>,
    /// requestId → URL, from Network.requestWillBeSent.
    requests: HashMap<String, String>,
    load_fired: bool,
}

/// Truncate to [`MAX_COLLECTOR_MESSAGE_BYTES`] on a char boundary.
fn truncate_message(mut msg: String) -> String {
    if msg.len() <= MAX_COLLECTOR_MESSAGE_BYTES {
        return msg;
    }
    let mut end = MAX_COLLECTOR_MESSAGE_BYTES;
    while end > 0 && !msg.is_char_boundary(end) {
        end -= 1;
    }
    msg.truncate(end);
    msg
}

/// Push onto a collector list, honouring the item cap and truncation.
fn push_capped(buf: &mut Vec<String>, msg: String) {
    if buf.len() >= MAX_COLLECTOR_ITEMS {
        return;
    }
    buf.push(truncate_message(msg));
}

impl CollectorState {
    fn reset(&mut self) {
        self.active = true;
        self.console_errors.clear();
        self.page_errors.clear();
        self.failed_requests.clear();
        self.requests.clear();
        self.load_fired = false;
    }
}

enum SessionCmd {
    Call {
        method: String,
        params: Value,
        with_session: bool,
        /// Caller-chosen token so a timed-out `call()` can ask the
        /// session loop to drop that call's `pending` entry (the loop
        /// owns the CDP id assignment, so the caller cannot).
        cancel_token: i64,
        reply: oneshot::Sender<Result<Value, String>>,
    },
    Cancel {
        cancel_token: i64,
    },
    Shutdown,
}

struct SessionInner {
    tx: mpsc::Sender<SessionCmd>,
    state: Arc<StdMutex<CollectorState>>,
    profile_dir: PathBuf,
    /// Chrome's PID, only ever `Some(pid)` when `pid > 1` (never let a
    /// `0`/missing PID reach `kill -9 -<pid>`, which would signal our
    /// own process group / every process).
    pid: Option<u32>,
    /// Set exactly once by [`SessionInner::kill_once`] so `shutdown()`
    /// killing Chrome also disarms `Drop` — a recycled PID must never
    /// be killed a second time.
    killed: AtomicBool,
    next_cancel_token: AtomicI64,
    task: StdMutex<Option<tokio::task::JoinHandle<()>>>,
    child: StdMutex<Option<Child>>,
}

/// Best-effort process-group kill (`kill -9 -<pid>`). The browser is
/// spawned as its own group leader (`process_group(0)`), so this reaps
/// renderer children too; `Child::kill` (leader only) is the fallback
/// where no `kill` binary exists. Grandchildren that setpgid themselves
/// could still escape — accepted and documented for V2.
fn kill_process_group(pid: Option<u32>) {
    // Guard: never run `kill -9 -0` (pid 0 = our own process group) or
    // signal a pid we did not positively obtain from the spawned child.
    let Some(pid) = pid.filter(|p| *p > 1) else {
        return;
    };
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill")
            .args(["-9", &format!("-{pid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

impl SessionInner {
    fn is_alive(&self) -> bool {
        match self.task.lock().unwrap().as_ref() {
            Some(h) => !h.is_finished(),
            None => false,
        }
    }

    /// Kill Chrome's process group exactly once per session. Later
    /// calls (notably `Drop` after an explicit `shutdown()`) are no-ops,
    /// so a PID the OS has since recycled is never signalled again.
    fn kill_once(&self) {
        if self.killed.swap(true, Ordering::SeqCst) {
            return;
        }
        kill_process_group(self.pid);
    }

    async fn call(
        &self,
        method: &str,
        params: Value,
        with_session: bool,
        timeout: Duration,
    ) -> Result<Value, String> {
        let (reply_tx, reply_rx) = oneshot::channel();
        let cancel_token = self.next_cancel_token.fetch_add(1, Ordering::SeqCst);
        // Timeout wraps the ENTIRE send + receive, not just the receive:
        // a full mpsc channel must not be able to hang the caller either.
        let outcome = tokio::time::timeout(timeout, async {
            self.tx
                .send(SessionCmd::Call {
                    method: method.to_string(),
                    params,
                    with_session,
                    cancel_token,
                    reply: reply_tx,
                })
                .await
                .map_err(|_| "protocol: browser session closed".to_string())?;
            match reply_rx.await {
                Ok(Ok(v)) => Ok(v),
                Ok(Err(e)) => Err(format!("protocol: {e}")),
                Err(_) => Err("protocol: browser session closed".to_string()),
            }
        })
        .await;
        match outcome {
            Ok(r) => r,
            Err(_) => {
                // Drop the pending entry in the session loop so a
                // timed-out call cannot leak it (bounded best effort).
                let _ = tokio::time::timeout(
                    CANCEL_SEND_TIMEOUT,
                    self.tx.send(SessionCmd::Cancel { cancel_token }),
                )
                .await;
                Err(format!("protocol: CDP {method} timed out"))
            }
        }
    }

    /// Kill the whole session: task, process group, profile dir.
    /// Every wait is bounded, so this can never hang forever even if
    /// the session task is wedged.
    async fn shutdown(&self) {
        let _ = tokio::time::timeout(
            SHUTDOWN_SEND_TIMEOUT,
            self.tx.send(SessionCmd::Shutdown),
        )
        .await;
        self.kill_once();
        let task_opt = self.task.lock().unwrap().take();
        if let Some(h) = task_opt {
            // Grace period for a clean exit, then abort. Poll
            // `is_finished` (bounded) rather than awaiting the handle.
            let deadline = tokio::time::Instant::now() + SHUTDOWN_GRACE;
            while !h.is_finished() && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            if !h.is_finished() {
                h.abort();
                let deadline = tokio::time::Instant::now() + SHUTDOWN_ABORT_GRACE;
                while !h.is_finished() && tokio::time::Instant::now() < deadline {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        }
        let child_opt = self.child.lock().unwrap().take();
        if let Some(mut child) = child_opt {
            let _ = child.kill().await;
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        }
        let _ = std::fs::remove_dir_all(&self.profile_dir);
    }
}

impl Drop for SessionInner {
    fn drop(&mut self) {
        let task_opt = self.task.lock().unwrap().take();
        if let Some(h) = task_opt {
            h.abort();
        }
        // No-op if `shutdown()` already killed Chrome (see `kill_once`).
        self.kill_once();
        // Dropping the Child (kill_on_drop) SIGKILLs the leader as a fallback.
        let _ = std::fs::remove_dir_all(&self.profile_dir);
    }
}

/// The single session task: owns the WebSocket, routes responses to
/// waiting callers by id, answers Fetch pauses inline, and feeds the
/// collector. One task ⇒ no split-stream plumbing, and event handling
/// stays ordered with command execution.
async fn session_loop(
    mut ws: Ws,
    mut rx: mpsc::Receiver<SessionCmd>,
    session_id: String,
    state: Arc<StdMutex<CollectorState>>,
) {
    // CDP id -> (caller cancel token, reply channel). The token lets a
    // timed-out `call()` remove its entry without knowing the CDP id.
    let mut pending: HashMap<i64, (i64, oneshot::Sender<Result<Value, String>>)> =
        HashMap::new();
    let mut next_id: i64 = 1;
    loop {
        tokio::select! {
            cmd = rx.recv() => {
                match cmd {
                    Some(SessionCmd::Call { method, params, with_session, cancel_token, reply }) => {
                        let id = next_id; next_id += 1;
                        let mut msg = json!({ "id": id, "method": method, "params": params });
                        if with_session {
                            msg["sessionId"] = json!(session_id);
                        }
                        pending.insert(id, (cancel_token, reply));
                        if ws.send(Message::Text(msg.to_string().into())).await.is_err() {
                            if let Some((_, r)) = pending.remove(&id) {
                                let _ = r.send(Err("websocket send failed".to_string()));
                            }
                            break;
                        }
                    }
                    Some(SessionCmd::Cancel { cancel_token }) => {
                        if let Some(id) = pending
                            .iter()
                            .find_map(|(id, (tok, _))| (*tok == cancel_token).then_some(*id))
                        {
                            pending.remove(&id);
                        }
                    }
                    Some(SessionCmd::Shutdown) | None => break,
                }
            }
            msg = ws.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
                        if let Some(id) = v.get("id").and_then(|i| i.as_i64()) {
                            if let Some((_, reply)) = pending.remove(&id) {
                                let out = if let Some(err) = v.get("error") {
                                    let m = err.get("message").and_then(|m| m.as_str()).unwrap_or("CDP error");
                                    Err(m.to_string())
                                } else {
                                    Ok(v.get("result").cloned().unwrap_or(Value::Null))
                                };
                                let _ = reply.send(out);
                            }
                            continue;
                        }
                        // Events arrive with our sessionId (flatten mode).
                        if let Some(sid) = v.get("sessionId").and_then(|s| s.as_str()) {
                            if sid != session_id {
                                continue;
                            }
                        }
                        handle_event(&mut ws, &v, &state, &session_id, &mut next_id).await;
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
        }
    }
}

async fn send_command(ws: &mut Ws, id: &mut i64, method: &str, params: Value, session_id: &str) {
    let this = *id;
    *id += 1;
    let msg = json!({ "id": this, "method": method, "params": params, "sessionId": session_id });
    let _ = ws.send(Message::Text(msg.to_string().into())).await;
}

async fn handle_event(
    ws: &mut Ws,
    v: &Value,
    state: &Arc<StdMutex<CollectorState>>,
    session_id: &str,
    next_id: &mut i64,
) {
    let method = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let params = v.get("params").cloned().unwrap_or(Value::Null);
    match method {
        // Fetch-domain guard (headless.ts:339-342): continue allowed
        // schemes, abort everything else with AccessDenied. Answered
        // even between runs shouldn't happen (Fetch disabled then), but
        // unknown requestIds are harmless to answer.
        "Fetch.requestPaused" => {
            let request_id = params
                .get("requestId")
                .and_then(|r| r.as_str())
                .unwrap_or("")
                .to_string();
            let url = params
                .get("request")
                .and_then(|r| r.get("url"))
                .and_then(|u| u.as_str())
                .unwrap_or("");
            if is_allowed_scheme(url) {
                send_command(
                    ws,
                    next_id,
                    "Fetch.continueRequest",
                    json!({ "requestId": request_id }),
                    session_id,
                )
                .await;
            } else {
                send_command(
                    ws,
                    next_id,
                    "Fetch.failRequest",
                    json!({ "requestId": request_id, "errorReason": "AccessDenied" }),
                    session_id,
                )
                .await;
            }
        }
        "Runtime.consoleAPICalled" => {
            let mut st = state.lock().unwrap();
            if !st.active {
                return;
            }
            if params.get("type").and_then(|t| t.as_str()) == Some("error") {
                let args: Vec<Value> = params
                    .get("args")
                    .and_then(|a| a.as_array())
                    .cloned()
                    .unwrap_or_default();
                // parity: headless.ts:383 — msg.type() === "error" → msg.text().
                push_capped(&mut st.console_errors, format_console_args(&args));
            }
        }
        "Runtime.exceptionThrown" => {
            let mut st = state.lock().unwrap();
            if !st.active {
                return;
            }
            // parity: headless.ts:385 — pageerror message.
            let msg = params
                .get("exceptionDetails")
                .map(format_exception)
                .unwrap_or_default();
            if !msg.is_empty() {
                push_capped(&mut st.page_errors, msg);
            }
        }
        "Network.requestWillBeSent" => {
            let mut st = state.lock().unwrap();
            if !st.active {
                return;
            }
            let rid = params
                .get("requestId")
                .and_then(|r| r.as_str())
                .unwrap_or("")
                .to_string();
            if let Some(url) = params
                .get("request")
                .and_then(|r| r.get("url"))
                .and_then(|u| u.as_str())
            {
                if st.requests.len() < MAX_COLLECTOR_ITEMS || st.requests.contains_key(&rid) {
                    st.requests.insert(rid, truncate_message(url.to_string()));
                }
            }
        }
        "Network.loadingFinished" => {
            let mut st = state.lock().unwrap();
            if st.active {
                if let Some(rid) = params.get("requestId").and_then(|r| r.as_str()) {
                    st.requests.remove(rid);
                }
            }
        }
        "Network.loadingFailed" => {
            let mut st = state.lock().unwrap();
            if !st.active {
                return;
            }
            // parity: headless.ts:386 — `${req.url()} (${errorText ?? "failed"})`.
            let rid = params
                .get("requestId")
                .and_then(|r| r.as_str())
                .unwrap_or("");
            let url = st.requests.remove(rid).unwrap_or_default();
            let error_text = params
                .get("errorText")
                .and_then(|e| e.as_str())
                .filter(|e| !e.is_empty())
                .unwrap_or("failed");
            if !url.is_empty() {
                push_capped(&mut st.failed_requests, format!("{url} ({error_text})"));
                return;
            }
            push_capped(&mut st.failed_requests, format!("({error_text})"));
        }
        "Page.loadEventFired" => {
            state.lock().unwrap().load_fired = true;
        }
        _ => {}
    }
}

/// One raw browser-level CDP call before the session task takes over
/// (Target.createTarget / attachToTarget). Events are skipped.
async fn raw_call(ws: &mut Ws, id: i64, method: &str, params: Value) -> Result<Value, String> {
    let msg = json!({ "id": id, "method": method, "params": params });
    ws.send(Message::Text(msg.to_string().into()))
        .await
        .map_err(|e| e.to_string())?;
    loop {
        match ws.next().await {
            Some(Ok(Message::Text(text))) => {
                let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
                if v.get("id").and_then(|i| i.as_i64()) == Some(id) {
                    if let Some(err) = v.get("error") {
                        let m = err
                            .get("message")
                            .and_then(|m| m.as_str())
                            .unwrap_or("CDP error");
                        return Err(m.to_string());
                    }
                    return Ok(v.get("result").cloned().unwrap_or(Value::Null));
                }
            }
            Some(Ok(_)) => continue,
            Some(Err(e)) => return Err(e.to_string()),
            None => return Err("websocket closed".to_string()),
        }
    }
}

/// Poll `GET /json/version` over a hand-rolled HTTP/1.1 request.
/// (HTTP/1.0 is dropped unanswered by Chromium 158's devtools server —
/// verified live; `Connection: close` delimits the body.)
async fn fetch_version_ws_url(port: u16) -> Option<String> {
    let mut stream = tokio::time::timeout(
        Duration::from_secs(2),
        TcpStream::connect(("127.0.0.1", port)),
    )
    .await
    .ok()?
    .ok()?;
    // Host must carry the port: Chromium builds webSocketDebuggerUrl from
    // it and drops a portless host's port (verified live).
    let req = format!(
        "GET /json/version HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    tokio::time::timeout(Duration::from_secs(2), stream.write_all(req.as_bytes()))
        .await
        .ok()?
        .ok()?;
    let mut buf = Vec::new();
    // Cap the read at 64 KiB: the version document is tiny, and an
    // unbounded close-delimited read is a memory DoS from any local
    // process that grabs the debugging port first.
    let mut limited = AsyncReadExt::take(&mut stream, 65_536);
    let _ = tokio::time::timeout(Duration::from_secs(2), limited.read_to_end(&mut buf)).await;
    let url = parse_version_response(&String::from_utf8_lossy(&buf))?;
    let url = with_explicit_port(&url, port);
    // Only ever connect back to our own loopback debugging endpoint.
    is_valid_version_ws_url(&url, port).then_some(url)
}

/// The version endpoint's WebSocket URL must point at the loopback
/// debugging port we asked Chrome to open.
fn is_valid_version_ws_url(url: &str, port: u16) -> bool {
    url.starts_with(&format!("ws://127.0.0.1:{port}/devtools/"))
        || url.starts_with(&format!("ws://localhost:{port}/devtools/"))
}

/// Insert `:{port}` into the authority of `ws://host/path` when the host
/// carries no port (Chromium echoes a portless Host header into
/// webSocketDebuggerUrl). URLs already carrying a port pass through.
fn with_explicit_port(url: &str, port: u16) -> String {
    let Some(scheme_end) = url.find("://") else {
        return url.to_string();
    };
    let authority_start = scheme_end + 3;
    let authority_end = url[authority_start..]
        .find('/')
        .map(|i| authority_start + i)
        .unwrap_or(url.len());
    let authority = &url[authority_start..authority_end];
    if authority.contains(':') || authority.is_empty() {
        url.to_string()
    } else {
        format!("{}:{port}{}", &url[..authority_end], &url[authority_end..])
    }
}

static PROFILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Random suffix from std's per-instance `RandomState` hasher (no extra
/// crate): each `RandomState::new()` carries fresh SipHash keys, so the
/// finished hash of pid/nanos/counter is unpredictable to other users.
fn profile_random() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let n = PROFILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(std::process::id() as u64);
    hasher.write_u128(nanos);
    hasher.write_u64(n);
    hasher.finish()
}

/// Create a fresh, private (0700 on Unix) profile directory.
///
/// Deliberately NOT `create_dir_all`/`recursive(true)`: a predictable
/// path under a shared temp dir could be pre-planted as a symlink by
/// another user and Chrome would follow it. `DirBuilder::create`
/// without recursive fails with `AlreadyExists` on any pre-existing
/// dir/symlink, and we simply retry with a new random name.
fn create_profile_dir() -> std::io::Result<PathBuf> {
    for _ in 0..64 {
        let rand = profile_random();
        let path = std::env::temp_dir().join(format!(
            "lh-browser-{}-{rand:016x}",
            std::process::id()
        ));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not create a unique browser profile directory",
    ))
}

/// Effective UID on Linux from `/proc/self/status` (no `libc` dep).
/// `None` off Linux or when unreadable.
#[cfg(target_os = "linux")]
fn current_uid() -> Option<u32> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            return rest.split_whitespace().next()?.parse().ok();
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
fn current_uid() -> Option<u32> {
    None
}

fn should_use_no_sandbox(env_flag: bool, uid: Option<u32>) -> bool {
    env_flag || uid == Some(0)
}

fn should_add_no_sandbox() -> bool {
    let env_flag = std::env::var("LH_BROWSER_NO_SANDBOX").ok().as_deref() == Some("1");
    should_use_no_sandbox(env_flag, current_uid())
}

async fn pick_free_port() -> Result<u16, BrowserError> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|e| BrowserError::Launch(format!("cannot reserve a debugging port: {e}")))?;
    Ok(listener.local_addr().map(|a| a.port()).unwrap_or(0))
}

async fn launch(exe: &Path) -> Result<Arc<SessionInner>, BrowserError> {
    let port = pick_free_port().await?;
    let profile_dir = create_profile_dir()
        .map_err(|e| BrowserError::Launch(format!("cannot create profile dir: {e}")))?;

    // parity: headless.ts:300 — TS fallback launch args, hardened:
    // debugging binds to loopback only, and `--no-sandbox` is opt-in
    // (`LH_BROWSER_NO_SANDBOX=1`) or for root (where Chrome refuses to
    // run sandboxed at all) instead of being unconditional.
    let mut cmd = tokio::process::Command::new(exe);
    cmd.args(["--disable-gpu", "--disable-dev-shm-usage"])
        .arg("--headless")
        .arg("--remote-debugging-address=127.0.0.1")
        .arg(format!("--remote-debugging-port={port}"))
        .arg(format!("--user-data-dir={}", profile_dir.display()))
        .arg("about:blank");
    if should_add_no_sandbox() {
        cmd.arg("--no-sandbox");
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&profile_dir);
            return Err(BrowserError::Launch(format!(
                "failed to start {}: {e}",
                exe.display()
            )));
        }
    };
    // Only a positively-reported PID greater than 1 may ever be killed.
    let pid = child.id().filter(|p| *p > 1);
    let fail = |child: &mut Child, profile_dir: &Path, msg: String| -> BrowserError {
        kill_process_group(pid);
        let _ = child.start_kill();
        let _ = std::fs::remove_dir_all(profile_dir);
        BrowserError::Launch(msg)
    };

    // Poll /json/version within the 15s launch budget (headless.ts:177).
    let deadline = tokio::time::Instant::now() + LAUNCH_BUDGET;
    let ws_url = loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(fail(
                &mut child,
                &profile_dir,
                format!("browser exited early ({status}) before exposing a debugging port"),
            ));
        }
        if let Some(url) = fetch_version_ws_url(port).await {
            break url;
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(fail(
                &mut child,
                &profile_dir,
                "timed out waiting for the browser debugging endpoint".to_string(),
            ));
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    };

    // Every post-spawn failure below must kill the child and remove the
    // profile dir (the `fail` closure above does the same for the poll).
    macro_rules! bail_cleanup {
        ($err:expr) => {{
            kill_process_group(pid);
            let _ = child.start_kill();
            let _ = std::fs::remove_dir_all(&profile_dir);
            return Err($err);
        }};
    }

    let (mut ws, _) = match tokio::time::timeout(
        LAUNCH_BUDGET,
        tokio_tungstenite::connect_async(&ws_url),
    )
    .await
    {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            bail_cleanup!(BrowserError::Launch(format!(
                "websocket connect failed: {e}"
            )))
        }
        Err(_) => bail_cleanup!(BrowserError::Launch(
            "timed out connecting to the browser over websocket".into()
        )),
    };

    let target = match tokio::time::timeout(
        CALL_TIMEOUT,
        raw_call(
            &mut ws,
            1,
            "Target.createTarget",
            json!({ "url": "about:blank" }),
        ),
    )
    .await
    {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            bail_cleanup!(BrowserError::Protocol(format!(
                "Target.createTarget failed: {e}"
            )))
        }
        Err(_) => {
            bail_cleanup!(BrowserError::Protocol(
                "Target.createTarget timed out".into()
            ))
        }
    };
    let target_id = match target.get("targetId").and_then(|t| t.as_str()) {
        Some(s) => s.to_string(),
        None => bail_cleanup!(BrowserError::Protocol(
            "Target.createTarget returned no targetId".into()
        )),
    };
    let attached = match tokio::time::timeout(
        CALL_TIMEOUT,
        raw_call(
            &mut ws,
            2,
            "Target.attachToTarget",
            json!({ "targetId": target_id, "flatten": true }),
        ),
    )
    .await
    {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            bail_cleanup!(BrowserError::Protocol(format!(
                "Target.attachToTarget failed: {e}"
            )))
        }
        Err(_) => {
            bail_cleanup!(BrowserError::Protocol(
                "Target.attachToTarget timed out".into()
            ))
        }
    };
    let session_id = match attached.get("sessionId").and_then(|s| s.as_str()) {
        Some(s) => s.to_string(),
        None => bail_cleanup!(BrowserError::Protocol(
            "Target.attachToTarget returned no sessionId".into()
        )),
    };

    let state = Arc::new(StdMutex::new(CollectorState::default()));
    let (tx, rx) = mpsc::channel::<SessionCmd>(32);
    let task_state = state.clone();
    let task_sid = session_id.clone();
    let handle = tokio::spawn(async move {
        session_loop(ws, rx, task_sid, task_state).await;
    });
    let inner = Arc::new(SessionInner {
        tx,
        state,
        profile_dir: profile_dir.clone(),
        pid,
        killed: AtomicBool::new(false),
        next_cancel_token: AtomicI64::new(1),
        task: StdMutex::new(Some(handle)),
        child: StdMutex::new(Some(child)),
    });

    for domain in ["Page.enable", "Runtime.enable", "Network.enable"] {
        if let Err(e) = inner.call(domain, json!({}), true, CALL_TIMEOUT).await {
            inner.shutdown().await;
            return Err(BrowserError::Protocol(format!("{domain} failed: {e}")));
        }
    }
    Ok(inner)
}

enum EvalOutcome {
    Value(Value),
    Undefined,
}

/// `Runtime.evaluate` with returnByValue (+ awaitPromise for probes,
/// mirroring puppeteer's promise-awaiting `page.evaluate`).
async fn evaluate(
    session: &SessionInner,
    expression: &str,
    await_promise: bool,
    timeout: Duration,
) -> Result<EvalOutcome, String> {
    let resp = session
        .call(
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": await_promise,
            }),
            true,
            timeout,
        )
        .await?;
    if let Some(exc) = resp.get("exceptionDetails") {
        return Err(format_exception(exc));
    }
    let result = resp.get("result").cloned().unwrap_or(Value::Null);
    Ok(remote_to_outcome(&result))
}

fn remote_to_outcome(result: &Value) -> EvalOutcome {
    let ty = result.get("type").and_then(|t| t.as_str()).unwrap_or("");
    if ty == "undefined" {
        return EvalOutcome::Undefined;
    }
    if let Some(v) = result.get("value") {
        return EvalOutcome::Value(v.clone());
    }
    if let Some(u) = result.get("unserializableValue").and_then(|u| u.as_str()) {
        return match u {
            // JSON has no NaN/Infinity; downstream JSON.stringify does the
            // same collapse to null. BigInt parses when it fits.
            "NaN" | "Infinity" | "-Infinity" => EvalOutcome::Value(Value::Null),
            "-0" => EvalOutcome::Value(json!(0)),
            _ => match u.parse::<i64>() {
                Ok(n) => EvalOutcome::Value(json!(n)),
                Err(_) => EvalOutcome::Value(json!(u)),
            },
        };
    }
    // Functions and other unserializable results stringify to undefined.
    EvalOutcome::Undefined
}

/// Wait until `document.readyState === "complete"` (poll), bounded.
async fn wait_ready_complete(session: &SessionInner, budget: Duration) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + budget;
    loop {
        let per_call = Duration::from_secs(2)
            .min(deadline.saturating_duration_since(tokio::time::Instant::now()));
        match evaluate(session, "document.readyState", false, per_call).await {
            Ok(EvalOutcome::Value(v)) if v.as_str() == Some("complete") => return Ok(()),
            Ok(_) => {}
            Err(e) => {
                // Fatal only when the session itself is gone. A single
                // slow/timed-out evaluate (loaded machine) or an
                // execution-context-destroyed during navigation just
                // means "not complete yet" — keep polling to the deadline.
                if e.starts_with("protocol:") && !e.contains("timed out") {
                    return Err(e);
                }
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!(
                "Navigation timeout of {} ms exceeded",
                budget.as_millis()
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn navigate_about_blank(session: &SessionInner, budget: Duration) -> Result<(), String> {
    let resp = session
        .call(
            "Page.navigate",
            json!({ "url": "about:blank" }),
            true,
            budget,
        )
        .await?;
    if let Some(err) = resp.get("errorText").and_then(|e| e.as_str()) {
        if !err.is_empty() {
            return Err(err.to_string());
        }
    }
    wait_ready_complete(session, budget).await
}

/// Load untrusted markup in memory with the Fetch guard on.
/// Parity: headless.ts:338-364 (`loadIsolatedPage`).
///
/// `setContent` spike outcome (live, Chromium 158): an evaluated
/// `document.open(); document.write(html); document.close()` on the
/// `about:blank` document retains `location.href == "about:blank"`,
/// `location.origin == "null"` (opaque) and `document.baseURI ==
/// "about:blank"` — the same isolation puppeteer's `setContent`
/// produces on `about:blank` (headless.ts:311-315). Scripts in the
/// written markup execute. See tests/live.rs `origin_probe`.
async fn load_isolated_page(session: &SessionInner, html: &str) -> Result<(), String> {
    // parity: headless.ts:354-355 — handler on, interception on, before any load.
    session
        .call(
            "Fetch.enable",
            json!({ "patterns": [{ "urlPattern": "*", "requestStage": "Request" }] }),
            true,
            CALL_TIMEOUT,
        )
        .await?;
    // parity: headless.ts:356-357 — setContent retains the current origin;
    // reset under the guard first. Always navigate (no cached-URL skip):
    // a run interrupted mid-write could leave a stale document/origin
    // behind that a tracked URL would not reflect, leaking it into the
    // next run.
    navigate_about_blank(session, RESET_TIMEOUT).await?;
    let literal = serde_json::to_string(html).map_err(|e| e.to_string())?;
    let expr = format!(
        "(function(html){{document.open();document.write(html);document.close();}})({literal})"
    );
    evaluate(session, &expr, false, CALL_TIMEOUT).await?;
    // parity: headless.ts:358 — setContent { waitUntil: "load", timeout: 30_000 }.
    wait_ready_complete(session, LOAD_TIMEOUT).await
}

/// Retire the document under the guard, then drop the guard.
/// Parity: headless.ts:344-352 (inside `loadIsolatedPage`'s cleanup).
async fn cleanup_isolated_page(session: &SessionInner) -> Result<(), String> {
    navigate_about_blank(session, RESET_TIMEOUT).await?;
    session
        .call("Fetch.disable", json!({}), true, RESET_TIMEOUT)
        .await?;
    Ok(())
}

/// Mirror of `runDemoOnPage` (headless.ts:374-422). A cleanup failure is
/// the one error that propagates (`Err(BrowserError::Cleanup)`); the
/// caller then kills the session, exactly like the TS helper discard
/// (headless.ts:275-280).
async fn run_on_session(
    session: &SessionInner,
    html: &str,
    opts: &RunDemoOptions,
) -> Result<DemoRunResult, BrowserError> {
    session.state.lock().unwrap().reset();
    let mut probed = false;
    let mut probe_result: Option<Value> = None;

    match load_isolated_page(session, html).await {
        Ok(()) => {
            let settle = opts.settle_ms.min(MAX_SETTLE_MS);
            if settle > 0 {
                tokio::time::sleep(Duration::from_millis(settle)).await;
            }
            if let Some(probe) = &opts.probe {
                match evaluate(session, probe, true, LOAD_TIMEOUT).await {
                    Ok(EvalOutcome::Value(v)) => probe_result = Some(v),
                    Ok(EvalOutcome::Undefined) => {}
                    Err(msg) => {
                        // parity: headless.ts:398-399.
                        let mut st = session.state.lock().unwrap();
                        push_capped(&mut st.page_errors, format!("probe failed: {msg}"));
                    }
                }
                // parity: headless.ts:401 — probed=true even when it threw.
                probed = true;
            }
        }
        Err(msg) => {
            // parity: headless.ts:403-405 — load errors are recorded, not thrown.
            let mut st = session.state.lock().unwrap();
            push_capped(&mut st.page_errors, msg);
        }
    }

    // finally: cleanup (headless.ts:406-408). Its failure propagates as
    // IsolatedPageCleanupError (headless.ts:404) → BrowserError::Cleanup.
    let cleanup_result = cleanup_isolated_page(session).await;

    let snapshot = {
        let mut st = session.state.lock().unwrap();
        st.active = false; // page.off(...) equivalents (headless.ts:410-412)
        DemoRunResult::new(
            std::mem::take(&mut st.console_errors),
            std::mem::take(&mut st.page_errors),
            std::mem::take(&mut st.failed_requests),
            probe_result,
            probed,
        )
    };
    cleanup_result.map_err(|_| BrowserError::Cleanup)?;
    Ok(snapshot)
}

/// System-Chrome implementation of [`DemoVerifier`]: one lazily launched
/// persistent browser process, one reused page target, serialized runs.
pub struct SystemChromeVerifier {
    exe_override: Option<PathBuf>,
    run_lock: Mutex<()>,
    session: Mutex<Option<Arc<SessionInner>>>,
}

impl Default for SystemChromeVerifier {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemChromeVerifier {
    /// Discovery-based verifier (CHROME_PATH, then install paths).
    pub fn new() -> Self {
        Self {
            exe_override: None,
            run_lock: Mutex::new(()),
            session: Mutex::new(None),
        }
    }

    /// Verifier pinned to a specific executable (still existence-checked).
    pub fn with_executable(exe: impl Into<PathBuf>) -> Self {
        Self {
            exe_override: Some(exe.into()),
            run_lock: Mutex::new(()),
            session: Mutex::new(None),
        }
    }

    fn resolved_exe(&self) -> Option<PathBuf> {
        match &self.exe_override {
            Some(p) => {
                if p.is_file() {
                    Some(p.clone())
                } else {
                    None
                }
            }
            None => find_browser_exe(),
        }
    }

    async fn ensure_session(&self) -> Result<Arc<SessionInner>, BrowserError> {
        let mut slot = self.session.lock().await;
        if let Some(s) = slot.as_ref() {
            if s.is_alive() {
                return Ok(s.clone());
            }
        }
        if let Some(old) = slot.take() {
            old.shutdown().await;
        }
        let exe = self
            .resolved_exe()
            .ok_or_else(|| BrowserError::Unavailable(UNAVAILABLE_MESSAGE.to_string()))?;
        let s = launch(&exe).await?;
        *slot = Some(s.clone());
        Ok(s)
    }

    async fn kill_session(&self) {
        let mut slot = self.session.lock().await;
        if let Some(old) = slot.take() {
            old.shutdown().await;
        }
    }
}

#[async_trait::async_trait]
impl DemoVerifier for SystemChromeVerifier {
    fn unavailable_reason(&self) -> Option<String> {
        // parity: headless.ts:683-685 — cheap existence check, no launch.
        self.resolved_exe()
            .is_none()
            .then(|| UNAVAILABLE_MESSAGE.to_string())
    }

    async fn run_demo(
        &self,
        html: &str,
        opts: RunDemoOptions,
    ) -> Result<DemoRunResult, BrowserError> {
        if html.len() > MAX_HTML_BYTES {
            return Err(BrowserError::Protocol(format!(
                "demo HTML exceeds maximum size ({MAX_HTML_BYTES} bytes)"
            )));
        }
        let opts = RunDemoOptions {
            settle_ms: opts.settle_ms.min(MAX_SETTLE_MS),
            ..opts
        };
        // parity: headless.ts:258-288 — one page target, serialized queue.
        let _run_guard = self.run_lock.lock().await;
        let session = self.ensure_session().await?;
        let result = run_on_session(&session, html, &opts).await;
        if matches!(result, Err(BrowserError::Cleanup)) {
            // parity: headless.ts:275-280 — a failed retirement discards
            // the helper; the next run launches a fresh one.
            self.kill_session().await;
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_reason_reflects_exe_existence() {
        let missing = SystemChromeVerifier::with_executable("/definitely/not/here/chrome");
        assert_eq!(
            missing.unavailable_reason(),
            Some(UNAVAILABLE_MESSAGE.to_string())
        );
        let present = SystemChromeVerifier::with_executable(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"),
        );
        assert_eq!(present.unavailable_reason(), None);
    }

    #[test]
    fn explicit_port_insertion() {
        // parity: live Chromium 158 — portless Host header → portless URL.
        assert_eq!(
            with_explicit_port("ws://127.0.0.1/devtools/browser/x", 42027),
            "ws://127.0.0.1:42027/devtools/browser/x"
        );
        assert_eq!(
            with_explicit_port("ws://127.0.0.1:9222/devtools/browser/x", 42027),
            "ws://127.0.0.1:9222/devtools/browser/x"
        );
    }

    #[test]
    fn remote_outcome_mapping() {
        assert!(matches!(
            remote_to_outcome(&json!({"type":"undefined"})),
            EvalOutcome::Undefined
        ));
        match remote_to_outcome(&json!({"type":"number","value":42})) {
            EvalOutcome::Value(v) => assert_eq!(v, json!(42)),
            _ => panic!("expected value"),
        }
        match remote_to_outcome(&json!({"type":"number","unserializableValue":"NaN"})) {
            EvalOutcome::Value(v) => assert_eq!(v, Value::Null),
            _ => panic!("expected null"),
        }
        match remote_to_outcome(&json!({"type":"bigint","unserializableValue":"123"})) {
            EvalOutcome::Value(v) => assert_eq!(v, json!(123)),
            _ => panic!("expected bigint value"),
        }
    }

    #[test]
    fn version_ws_url_validation() {
        assert!(is_valid_version_ws_url(
            "ws://127.0.0.1:42027/devtools/browser/x",
            42027
        ));
        assert!(is_valid_version_ws_url(
            "ws://localhost:42027/devtools/browser/x",
            42027
        ));
        assert!(!is_valid_version_ws_url(
            "ws://127.0.0.1:9222/devtools/browser/x",
            42027
        ));
        assert!(!is_valid_version_ws_url(
            "ws://evil.example:42027/devtools/browser/x",
            42027
        ));
        assert!(!is_valid_version_ws_url(
            "ws://127.0.0.1:42027/not-devtools/x",
            42027
        ));
        assert!(!is_valid_version_ws_url(
            "http://127.0.0.1:42027/devtools/browser/x",
            42027
        ));
    }

    #[test]
    fn no_sandbox_only_for_env_or_root() {
        assert!(!should_use_no_sandbox(false, Some(1000)));
        assert!(!should_use_no_sandbox(false, None));
        assert!(should_use_no_sandbox(true, Some(1000)));
        assert!(should_use_no_sandbox(false, Some(0)));
    }

    #[test]
    fn collector_truncation_and_cap() {
        // 2-byte chars: truncation must land on a char boundary.
        let big = "é".repeat(3000);
        let truncated = truncate_message(big);
        assert!(truncated.len() <= MAX_COLLECTOR_MESSAGE_BYTES);
        assert!(truncated.is_char_boundary(truncated.len()));

        let mut buf: Vec<String> = Vec::new();
        for i in 0..(MAX_COLLECTOR_ITEMS + 50) {
            push_capped(&mut buf, format!("m{i}"));
        }
        assert_eq!(buf.len(), MAX_COLLECTOR_ITEMS);
    }

    #[test]
    fn profile_dir_is_fresh_and_private() {
        let dir = create_profile_dir().expect("create profile dir");
        assert!(dir.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn oversized_html_is_protocol_error() {
        let v = SystemChromeVerifier::with_executable(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"),
        );
        let html = "x".repeat(MAX_HTML_BYTES + 1);
        let err = v.run_demo(&html, RunDemoOptions::default()).await.unwrap_err();
        assert!(matches!(err, BrowserError::Protocol(_)), "{err:?}");
    }
}
