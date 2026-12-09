//! Deepgram streaming driver (STT2) against a scripted fake socket:
//! pre-open queue flush + drop-oldest, finals assembly, exactly one
//! reconnect on a fresh token with buffered frames resent, finish
//! semantics (never-opened settle/timeout, CloseStream safety), and
//! cancel-discards. No network.
//! Parity: learnharness/components/dictation-engines.ts:72-152,
//! tests/dictation-flow.test.tsx (reconnect/finally cases).

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use async_trait::async_trait;
use lh_pi_client::SidecarConfig;
use lh_pi_protocol::FauxScript;
use lh_server::stt::{
    DeepgramConn, DeepgramGrant, DeepgramMint, DeepgramRecv, DeepgramSessionConfig,
    DeepgramSessionHandle, DeepgramSocket,
};
use lh_server::{App, AppConfig};
use serde_json::json;
use tokio::sync::{mpsc, Notify};

// ─── fake socket ────────────────────────────────────────────────────────────

enum FakeMsg {
    Text(String),
    Closed(u16),
}

#[derive(Default)]
struct FakeConnState {
    sent_text: Mutex<Vec<String>>,
    sent_binary: Mutex<Vec<Vec<u8>>>,
    closed: Mutex<bool>,
    inbox_tx: Mutex<Option<mpsc::UnboundedSender<FakeMsg>>>,
}

impl FakeConnState {
    fn sent_text(&self) -> Vec<String> {
        self.sent_text.lock().unwrap().clone()
    }
    fn sent_binary(&self) -> Vec<Vec<u8>> {
        self.sent_binary.lock().unwrap().clone()
    }
    fn send_final(&self, text: &str) {
        let msg = json!({"type": "Results", "is_final": true,
            "channel": {"alternatives": [{"transcript": text}]}})
        .to_string();
        self.send_text_raw(msg);
    }
    fn send_text_raw(&self, text: String) {
        if let Some(tx) = self.inbox_tx.lock().unwrap().as_ref() {
            let _ = tx.send(FakeMsg::Text(text));
        }
    }
    fn send_closed(&self, code: u16) {
        if let Some(tx) = self.inbox_tx.lock().unwrap().as_ref() {
            let _ = tx.send(FakeMsg::Closed(code));
        }
    }
}

struct FakeConn {
    state: Arc<FakeConnState>,
    inbox: mpsc::UnboundedReceiver<FakeMsg>,
}

#[async_trait]
impl DeepgramConn for FakeConn {
    async fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.state.sent_text.lock().unwrap().push(text.to_string());
        Ok(())
    }
    async fn send_binary(&mut self, data: &[u8]) -> Result<(), String> {
        self.state.sent_binary.lock().unwrap().push(data.to_vec());
        Ok(())
    }
    async fn recv(&mut self) -> Option<Result<DeepgramRecv, String>> {
        match self.inbox.recv().await {
            Some(FakeMsg::Text(t)) => Some(Ok(DeepgramRecv::Message(t))),
            Some(FakeMsg::Closed(code)) => Some(Ok(DeepgramRecv::Closed(code))),
            None => None,
        }
    }
    async fn close(&mut self) {
        *self.state.closed.lock().unwrap() = true;
    }
}

#[derive(Default)]
struct FakeSocketFactory {
    conns: Mutex<Vec<Arc<FakeConnState>>>,
    connects: Mutex<Vec<(String, String)>>,
}

impl FakeSocketFactory {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
    fn conn_count(&self) -> usize {
        self.conns.lock().unwrap().len()
    }
    fn conn(&self, i: usize) -> Arc<FakeConnState> {
        self.conns.lock().unwrap()[i].clone()
    }
    fn connects(&self) -> Vec<(String, String)> {
        self.connects.lock().unwrap().clone()
    }
}

#[async_trait]
impl DeepgramSocket for FakeSocketFactory {
    async fn connect(&self, url: &str, token: &str) -> Result<Box<dyn DeepgramConn>, String> {
        self.connects
            .lock()
            .unwrap()
            .push((url.to_string(), token.to_string()));
        let (tx, rx) = mpsc::unbounded_channel();
        let state = Arc::new(FakeConnState {
            inbox_tx: Mutex::new(Some(tx)),
            ..Default::default()
        });
        self.conns.lock().unwrap().push(state.clone());
        Ok(Box::new(FakeConn { state, inbox: rx }))
    }
}

// ─── mint stubs ─────────────────────────────────────────────────────────────

#[derive(Default)]
struct CountingMint {
    calls: AtomicUsize,
    fail_with: Option<String>,
    block_fresh: bool,
    fresh_entered: AtomicBool,
    fresh_release: Arc<Notify>,
}

impl CountingMint {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl DeepgramMint for CountingMint {
    async fn mint(&self, fresh: bool) -> Result<String, String> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(message) = &self.fail_with {
            return Err(message.clone());
        }
        if fresh && self.block_fresh {
            self.fresh_entered.store(true, Ordering::SeqCst);
            self.fresh_release.notified().await;
        }
        Ok(format!("tok{n}"))
    }
}

async fn wait_until(mut check: impl FnMut() -> bool, what: &str) {
    for _ in 0..2000 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    panic!("timed out waiting for {what}");
}

fn make_handle(factory: Arc<FakeSocketFactory>, mint: Arc<CountingMint>) -> DeepgramSessionHandle {
    let mut config = DeepgramSessionConfig::new("pl", factory, mint);
    config.close_settle = Duration::from_millis(40);
    config.open_timeout = Duration::from_millis(30);
    DeepgramSessionHandle::spawn(config)
}

// parity: dictation-engines.ts:137-142 — frames queue pre-open (256,
// drop-oldest) and flush in order on open; live frames then go direct.
#[tokio::test]
async fn pre_open_queue_flushes_in_order_and_drops_oldest() {
    let factory = FakeSocketFactory::new();
    let mint = CountingMint::new();
    let mut handle = make_handle(factory.clone(), mint);
    for i in 0..260u16 {
        handle.push_pcm(i.to_le_bytes().to_vec());
    }
    handle.start().await;
    wait_until(|| factory.conn_count() == 1, "first connect").await;
    let conn = factory.conn(0);
    wait_until(|| conn.sent_binary().len() == 256, "queue flush").await;
    let expected: Vec<Vec<u8>> = (4..260u16).map(|i| i.to_le_bytes().to_vec()).collect();
    assert_eq!(conn.sent_binary(), expected);
    let connects = factory.connects();
    assert_eq!(connects.len(), 1);
    assert_eq!(connects[0].1, "tok1");
    assert!(connects[0].0.ends_with("language=pl"), "{}", connects[0].0);

    handle.push_pcm(vec![9, 9]);
    wait_until(|| conn.sent_binary().len() == 257, "direct frame").await;
    assert_eq!(conn.sent_binary().last().unwrap(), &vec![9u8, 9u8]);

    handle.cancel();
    assert_eq!(handle.finish().await, Ok(String::new()));
}

// parity: dictation-engines.ts:117-123,96-102,143-149 — finals join, interim
// ignored, CloseStream on finish, normal close settles with the text.
#[tokio::test]
async fn finals_join_and_close_stream_settle() {
    let factory = FakeSocketFactory::new();
    let mint = CountingMint::new();
    let mut handle = make_handle(factory.clone(), mint);
    handle.start().await;
    wait_until(|| factory.conn_count() == 1, "connect").await;
    let conn = factory.conn(0);
    conn.send_final("hello");
    conn.send_text_raw(
        json!({"type": "Results", "is_final": false,
            "channel": {"alternatives": [{"transcript": "interim"}]}})
        .to_string(),
    );
    conn.send_final("");
    conn.send_final("brave world");
    // Non-JSON noise is ignored, as TS's try/catch does.
    conn.send_text_raw("garbage".to_string());

    let join = tokio::spawn(async move { handle.finish().await });
    wait_until(
        || {
            conn.sent_text()
                .iter()
                .any(|t| t == "{\"type\":\"CloseStream\"}")
        },
        "CloseStream",
    )
    .await;
    conn.send_closed(1000);
    let result = join.await.expect("finish task");
    assert_eq!(result, Ok("hello brave world".to_string()));
}

// parity: dictation-engines.ts:101 — the 3 s safety settles even when the
// server never answers CloseStream (shortened here via config).
#[tokio::test]
async fn close_stream_safety_settles_without_server_close() {
    let factory = FakeSocketFactory::new();
    let mint = CountingMint::new();
    let mut handle = make_handle(factory.clone(), mint);
    handle.start().await;
    wait_until(|| factory.conn_count() == 1, "connect").await;
    let conn = factory.conn(0);
    conn.send_final("tail words");
    let join = tokio::spawn(async move { handle.finish().await });
    wait_until(
        || {
            conn.sent_text()
                .iter()
                .any(|t| t == "{\"type\":\"CloseStream\"}")
        },
        "CloseStream",
    )
    .await;
    // No close from the server: the safety deadline settles with the text.
    let result = join.await.expect("finish task");
    assert_eq!(result, Ok("tail words".to_string()));
}

// parity: dictation-engines.ts:125-132 — abnormal close reconnects exactly
// once on a FRESH token; buffered unsent frames resend; finals retained.
#[tokio::test]
async fn reconnect_once_fresh_token_resends_buffer_and_retains_finals() {
    let factory = FakeSocketFactory::new();
    let mint = Arc::new(CountingMint {
        block_fresh: true,
        ..Default::default()
    });
    let mut handle = make_handle(factory.clone(), mint.clone());
    handle.start().await;
    wait_until(|| factory.conn_count() == 1, "connect").await;
    let first = factory.conn(0);
    first.send_final("first");
    first.send_closed(1006);
    wait_until(|| mint.fresh_entered.load(Ordering::SeqCst), "fresh mint").await;
    // Buffered during the outage: must resend on the new socket.
    handle.push_pcm(vec![7, 7, 7]);
    mint.fresh_release.notify_one();
    wait_until(|| factory.conn_count() == 2, "reconnect").await;
    assert_eq!(mint.calls(), 2, "warm mint + fresh reconnect mint");
    let connects = factory.connects();
    assert_eq!(connects.len(), 2);
    assert_eq!(connects[1].1, "tok2", "reconnect uses the fresh token");
    assert!(
        connects[1].0.ends_with("language=pl"),
        "language is immutable across reconnect"
    );

    let second = factory.conn(1);
    wait_until(|| !second.sent_binary().is_empty(), "buffered frame resend").await;
    assert_eq!(second.sent_binary(), vec![vec![7u8, 7, 7]]);
    second.send_final("second");

    let join = tokio::spawn(async move { handle.finish().await });
    wait_until(
        || {
            second
                .sent_text()
                .iter()
                .any(|t| t == "{\"type\":\"CloseStream\"}")
        },
        "CloseStream on second socket",
    )
    .await;
    second.send_closed(1000);
    let result = join.await.expect("finish task");
    assert_eq!(result, Ok("first second".to_string()));
}

// parity: tests/dictation-flow.test.tsx:215-228 — a failure after one
// reconnect is terminal, but finalized words are still delivered.
#[tokio::test]
async fn second_abnormal_close_is_terminal_with_transcript() {
    let factory = FakeSocketFactory::new();
    let mint = CountingMint::new();
    let mut handle = make_handle(factory.clone(), mint);
    handle.start().await;
    wait_until(|| factory.conn_count() == 1, "connect").await;
    let first = factory.conn(0);
    first.send_final("already finalized");
    first.send_closed(1006);
    wait_until(|| factory.conn_count() == 2, "reconnect").await;
    let second = factory.conn(1);
    second.send_final("more words");
    second.send_closed(1006);

    let err = handle.finish().await.unwrap_err();
    assert_eq!(err.transcript, "already finalized more words");
    assert_eq!(err.message, "Deepgram connection lost (1006)");
}

// parity: dictation-engines.ts:143-150 — finish before open: empty queue
// settles Ok("") at once; buffered frames wait for the open timeout.
#[tokio::test]
async fn finish_never_opened_empty_settles_and_buffered_times_out() {
    let factory = FakeSocketFactory::new();
    let mint = CountingMint::new();
    let mut handle = make_handle(factory.clone(), mint);
    assert_eq!(handle.finish().await, Ok(String::new()));
    assert_eq!(
        factory.conn_count(),
        0,
        "socket never opened without start()"
    );
    assert_eq!(factory.connects().len(), 0);

    let factory2 = FakeSocketFactory::new();
    let mint2 = CountingMint::new();
    let mut handle2 = make_handle(factory2.clone(), mint2);
    handle2.push_pcm(vec![1, 2, 3]);
    let err = handle2.finish().await.unwrap_err();
    assert_eq!(err.transcript, "");
    assert_eq!(err.message, "Deepgram connection timed out");
    assert_eq!(factory2.conn_count(), 0);
}

// parity: dictation-engines.ts:150 — cancel resolves "" and discards finals.
#[tokio::test]
async fn cancel_discards_finals() {
    let factory = FakeSocketFactory::new();
    let mint = CountingMint::new();
    let mut handle = make_handle(factory.clone(), mint);
    handle.start().await;
    wait_until(|| factory.conn_count() == 1, "connect").await;
    let conn = factory.conn(0);
    conn.send_final("discard me");
    handle.cancel();
    assert_eq!(handle.finish().await, Ok(String::new()));
}

// parity: dictation-engines.ts:136,32-40 — a failed initial token mint
// settles with the setup message and never opens a socket.
#[tokio::test]
async fn initial_token_failure_settles_without_socket() {
    let factory = FakeSocketFactory::new();
    let mint = Arc::new(CountingMint {
        fail_with: Some("Dictation needs a Deepgram key".to_string()),
        ..Default::default()
    });
    let mut handle = make_handle(factory.clone(), mint.clone());
    handle.start().await;
    // TS race, made deterministic: finish() before the token lands with an
    // empty queue settles Ok("") first. Let the failed mint land (the
    // driver settles on its own) before finishing.
    wait_until(|| mint.calls() == 1, "initial mint attempted").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let err = handle.finish().await.unwrap_err();
    assert_eq!(err.transcript, "");
    assert_eq!(err.message, "Dictation needs a Deepgram key");
    assert_eq!(factory.conn_count(), 0);
}

// ─── App entry point ────────────────────────────────────────────────────────

static ENV_ONCE: Once = Once::new();
fn ignore_env_keys() {
    ENV_ONCE.call_once(|| {
        std::env::set_var("LH_IGNORE_ENV_KEYS", "1");
    });
}

struct StubGrant {
    calls: Arc<Mutex<Vec<(String, u64)>>>,
}

#[async_trait]
impl DeepgramGrant for StubGrant {
    async fn grant(&self, key: &str, ttl_seconds: u64) -> Result<(u16, String), String> {
        self.calls
            .lock()
            .unwrap()
            .push((key.to_string(), ttl_seconds));
        Ok((200, "{\"access_token\":\"app-token\"}".into()))
    }
}

// The App entry point wires the saved language + mint seam; finishing a
// never-started session settles Ok("") without any socket (no network).
#[tokio::test]
async fn app_start_deepgram_session_wires_mint_and_settles() {
    ignore_env_keys();
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let auth_file = dir.path().join("auth.json");
    std::fs::write(&auth_file, "{}").unwrap();
    let _: PathBuf = data_dir.clone();
    let app = App::start(AppConfig {
        data_dir,
        auth_file: auth_file.clone(),
        sidecar: SidecarConfig::discover(),
        faux_scripts: Some(Arc::new(Mutex::new(VecDeque::<FauxScript>::new()))),
        job_faux_scripts: Some(Arc::new(Mutex::new(HashMap::new()))),
        enable_compaction: true,
        enable_extraction: true,
        prepare_stages: None,
    })
    .await
    .expect("app start");
    lh_store::AuthStore::new(&auth_file)
        .set("DEEPGRAM_API_KEY", Some("dg-key".to_string()))
        .unwrap();
    let grant = Arc::new(StubGrant {
        calls: Arc::new(Mutex::new(Vec::new())),
    });
    let calls = grant.calls.clone();
    app.set_deepgram_grant(Some(grant));
    app.set_dictation_settings(&json!({"language": "pl"}))
        .unwrap();

    let mut handle = app.start_deepgram_session().expect("session handle");
    assert_eq!(handle.finish().await, Ok(String::new()));
    wait_until(|| !calls.lock().unwrap().is_empty(), "warm mint grant call").await;
    assert_eq!(calls.lock().unwrap()[0], ("dg-key".to_string(), 300));
}
