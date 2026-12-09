//! Batch dictation transcription service (STT2): routing, stale checks,
//! caps, and the TS error taxonomy — through `crate::stt::transcribe_batch`
//! with stubbed fetch/local seams, plus the `App::transcribe_batch`
//! validation layer (no network anywhere).
//! Parity: learnharness/tests/batch-stt.test.ts, src/server/batch-stt.ts.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Once};

use async_trait::async_trait;
use lh_core::dictation::{DictationEngine, DICTATION_MAX_PCM_BYTES};
use lh_pi_client::SidecarConfig;
use lh_pi_protocol::FauxScript;
use lh_server::stt::{
    transcribe_batch, BatchDeps, BatchFetch, BatchFetchError, BatchFetchResponse, BatchUpload,
    LocalTranscriber, SttError, UnavailableLocalTranscriber,
};
use lh_server::{App, AppConfig};
use serde_json::{json, Value};

static ENV_ONCE: Once = Once::new();

fn ignore_env_keys() {
    ENV_ONCE.call_once(|| {
        std::env::set_var("LH_IGNORE_ENV_KEYS", "1");
    });
}

async fn make_app() -> (App, tempfile::TempDir, PathBuf, PathBuf) {
    ignore_env_keys();
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let auth_file = dir.path().join("auth.json");
    std::fs::write(&auth_file, "{}").unwrap();
    let config = AppConfig {
        data_dir: data_dir.clone(),
        auth_file: auth_file.clone(),
        sidecar: SidecarConfig::discover(),
        faux_scripts: Some(Arc::new(Mutex::new(VecDeque::<FauxScript>::new()))),
        job_faux_scripts: Some(Arc::new(Mutex::new(HashMap::new()))),
        enable_compaction: true,
        enable_extraction: true,
        prepare_stages: None,
    };
    let app = App::start(config).await.expect("app start");
    (app, dir, data_dir, auth_file)
}

fn set_key(auth: &std::path::Path, id: &str, value: Option<&str>) {
    lh_store::AuthStore::new(auth)
        .set(id, value.map(str::to_string))
        .unwrap();
}

const BASE: &str = "http://localhost:8000/v1";
const PCM: [u8; 6] = [0, 0, 1, 128, 255, 127];

fn snapshot(engine: DictationEngine) -> lh_server::stt::BatchConfigSnapshot {
    lh_server::stt::BatchConfigSnapshot {
        engine,
        language: "pt-BR".to_string(),
        custom_base_url: if engine == DictationEngine::Custom {
            BASE.to_string()
        } else {
            String::new()
        },
        custom_model: if engine == DictationEngine::Custom {
            "whisper".to_string()
        } else {
            String::new()
        },
        groq_model: "whisper-large-v3".to_string(),
    }
}

fn write_settings(app: &App, snap: &lh_server::stt::BatchConfigSnapshot) {
    let value = snap.to_json_value();
    app.set_dictation_settings(&value).unwrap();
}

struct StubFetch {
    result: Mutex<Result<BatchFetchResponse, BatchFetchError>>,
    calls: Mutex<Vec<BatchUpload>>,
}

impl StubFetch {
    fn new(result: Result<BatchFetchResponse, BatchFetchError>) -> Arc<Self> {
        Arc::new(Self {
            result: Mutex::new(result),
            calls: Mutex::new(Vec::new()),
        })
    }
    fn ok_text(text: &str) -> Arc<Self> {
        Self::new(Ok(BatchFetchResponse {
            status: 200,
            body: json!({ "text": text }).to_string().into_bytes(),
        }))
    }
    fn calls(&self) -> Vec<BatchUpload> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl BatchFetch for StubFetch {
    async fn post_transcription(
        &self,
        upload: BatchUpload,
    ) -> Result<BatchFetchResponse, BatchFetchError> {
        self.calls.lock().unwrap().push(upload);
        self.result.lock().unwrap().clone()
    }
}

struct StubLocal {
    result: Mutex<Result<String, SttError>>,
    calls: Mutex<Vec<Vec<i16>>>,
}

impl StubLocal {
    fn new(result: Result<String, SttError>) -> Arc<Self> {
        Arc::new(Self {
            result: Mutex::new(result),
            calls: Mutex::new(Vec::new()),
        })
    }
    fn calls(&self) -> Vec<Vec<i16>> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl LocalTranscriber for StubLocal {
    async fn transcribe(&self, pcm: &[i16]) -> Result<String, SttError> {
        self.calls.lock().unwrap().push(pcm.to_vec());
        self.result.lock().unwrap().clone()
    }
}

fn never_local() -> Arc<StubLocal> {
    StubLocal::new(Err(SttError::http(500, "local must not be called")))
}

fn deps(fetch: Arc<StubFetch>, local: Arc<StubLocal>) -> BatchDeps {
    BatchDeps::new(fetch, local)
}

// parity: tests/batch-stt.test.ts:98-132 — one WAV multipart per engine with
// correct model/language and each engine's own credential.
#[tokio::test]
async fn routing_per_engine_uploads_wav_with_own_credential() {
    let (app, _dir, _data, auth) = make_app().await;
    set_key(&auth, "OPENAI_API_KEY", Some("fake-openai"));
    set_key(&auth, "GROQ_API_KEY", Some("fake-groq"));
    for engine in [
        DictationEngine::Openai,
        DictationEngine::Groq,
        DictationEngine::Custom,
    ] {
        let snap = snapshot(engine);
        write_settings(&app, &snap);
        if engine == DictationEngine::Custom {
            app.set_custom_stt_key(BASE, Some("fake-custom")).unwrap();
        }
        let fetch = StubFetch::ok_text("Olá");
        let local = never_local();
        let text = transcribe_batch(
            &app,
            engine,
            &snap,
            PCM.to_vec(),
            &deps(fetch.clone(), local.clone()),
        )
        .await
        .expect("transcription");
        assert_eq!(text, "Olá");
        assert!(local.calls().is_empty());
        let calls = fetch.calls();
        assert_eq!(calls.len(), 1, "{engine:?}");
        let up = &calls[0];
        assert_eq!(
            up.url,
            match engine {
                DictationEngine::Openai => "https://api.openai.com/v1/audio/transcriptions",
                DictationEngine::Groq => "https://api.groq.com/openai/v1/audio/transcriptions",
                _ => "http://localhost:8000/v1/audio/transcriptions",
            }
        );
        assert_eq!(
            up.authorization.as_deref(),
            Some(match engine {
                DictationEngine::Openai => "Bearer fake-openai",
                DictationEngine::Groq => "Bearer fake-groq",
                _ => "Bearer fake-custom",
            })
        );
        assert_eq!(
            up.model,
            match engine {
                DictationEngine::Openai => "gpt-transcribe",
                DictationEngine::Groq => "whisper-large-v3",
                _ => "whisper",
            }
        );
        assert_eq!(up.language.as_deref(), Some("pt"));
        assert_eq!(
            &up.wav[..44],
            lh_core::dictation::wav_header(PCM.len()).as_slice()
        );
        assert_eq!(&up.wav[44..], PCM.as_slice());
    }
}

// parity: tests/batch-stt.test.ts:134-147 — keyless custom (another
// server's bound key must not ride) and multilingual omits auth + language.
#[tokio::test]
async fn keyless_custom_and_multilingual_omit_auth_and_language() {
    let (app, _dir, _data, auth) = make_app().await;
    set_key(&auth, "OPENAI_API_KEY", Some("fake-openai"));
    let mut snap = snapshot(DictationEngine::Custom);
    snap.language = "multi".to_string();
    write_settings(&app, &snap);
    lh_store::AuthStore::new(&auth)
        .write_custom_stt_auth(Some(&lh_store::auth::CustomSttAuth {
            base_url: format!("{BASE}/another"),
            key: "wrong-target".to_string(),
        }))
        .unwrap();
    let fetch = StubFetch::ok_text("");
    let text = transcribe_batch(
        &app,
        DictationEngine::Custom,
        &snap,
        PCM.to_vec(),
        &deps(fetch.clone(), never_local()),
    )
    .await
    .expect("keyless custom transcribes");
    assert_eq!(text, "");
    let calls = fetch.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].authorization, None);
    assert_eq!(calls[0].language, None);
}

// parity: tests/batch-stt.test.ts:149-157 — zh-HK hints only "zh" upstream.
#[tokio::test]
async fn chinese_regional_language_hints_base_code_only() {
    let (app, _dir, _data, auth) = make_app().await;
    set_key(&auth, "OPENAI_API_KEY", Some("fake-openai"));
    let mut snap = snapshot(DictationEngine::Openai);
    snap.language = "zh-HK".to_string();
    write_settings(&app, &snap);
    let fetch = StubFetch::ok_text("文字");
    let text = transcribe_batch(
        &app,
        DictationEngine::Openai,
        &snap,
        PCM.to_vec(),
        &deps(fetch.clone(), never_local()),
    )
    .await
    .unwrap();
    assert_eq!(text, "文字");
    assert_eq!(fetch.calls()[0].language.as_deref(), Some("zh"));
}

// parity: tests/batch-stt.test.ts:159-171 — parakeet gets unchanged PCM and
// ignores unrelated language/model settings (stale check skips them).
#[tokio::test]
async fn parakeet_receives_unchanged_pcm() {
    let (app, _dir, _data, _auth) = make_app().await;
    let mut saved = snapshot(DictationEngine::Parakeet);
    saved.language = "fr".to_string();
    saved.groq_model = "whisper-large-v3".to_string();
    write_settings(&app, &saved);
    let mut snap = saved.clone();
    snap.language = "en".to_string(); // recording-time language differs: allowed
    let fetch = StubFetch::ok_text("must not be used");
    let local = StubLocal::new(Ok("offline text".to_string()));
    let text = transcribe_batch(
        &app,
        DictationEngine::Parakeet,
        &snap,
        PCM.to_vec(),
        &deps(fetch.clone(), local.clone()),
    )
    .await
    .unwrap();
    assert_eq!(text, "offline text");
    assert!(fetch.calls().is_empty());
    assert_eq!(local.calls(), vec![vec![0, -32767, 32767]]);
}

// parity: tests/batch-stt.test.ts:173-182 — mismatch/malformed/stale refusals.
#[tokio::test]
async fn mismatched_malformed_and_stale_snapshots_refused_before_transport() {
    let (app, _dir, _data, auth) = make_app().await;
    set_key(&auth, "OPENAI_API_KEY", Some("fake-openai"));
    let openai_snap = snapshot(DictationEngine::Openai);
    write_settings(&app, &openai_snap);

    // Route/snapshot engine mismatch -> 400 (through the App layer).
    let err = app
        .transcribe_batch("groq", &openai_snap.to_json_value(), PCM.to_vec())
        .await
        .unwrap_err();
    assert_eq!(err.status(), 400);
    assert_eq!(err.message(), "Invalid recording settings.");

    // Unknown and deepgram route engines -> 404.
    for engine_id in ["deepgram", "bogus"] {
        let err = app
            .transcribe_batch(engine_id, &openai_snap.to_json_value(), PCM.to_vec())
            .await
            .unwrap_err();
        assert_eq!(err.status(), 404, "{engine_id}");
        assert_eq!(err.message(), "Unknown batch dictation engine.");
    }

    // Malformed snapshot (missing/invalid fields) -> 400.
    for bad in [
        json!({"engine": "openai"}),
        json!({"engine": "openai", "language": "xx", "customBaseUrl": "", "customModel": "", "groqModel": "whisper-large-v3"}),
        json!({"engine": "openai", "language": "en", "customBaseUrl": "http://x.test/v1/", "customModel": "", "groqModel": "whisper-large-v3"}),
        json!({"engine": "openai", "language": "en", "customBaseUrl": "", "customModel": " m", "groqModel": "whisper-large-v3"}),
        json!({"engine": "openai", "language": "en", "customBaseUrl": "", "customModel": "", "groqModel": "whisper-1"}),
        Value::Null,
    ] {
        let err = app
            .transcribe_batch("openai", &bad, PCM.to_vec())
            .await
            .unwrap_err();
        assert_eq!(err.status(), 400, "{bad}");
        assert_eq!(err.message(), "Invalid recording settings.");
    }

    // Stale: snapshot language differs from live settings -> 409 exact.
    let mut stale = openai_snap.clone();
    stale.language = "fr".to_string();
    let fetch = StubFetch::ok_text("x");
    let err = transcribe_batch(
        &app,
        DictationEngine::Openai,
        &stale,
        PCM.to_vec(),
        &deps(fetch.clone(), never_local()),
    )
    .await
    .unwrap_err();
    assert_eq!(err.status(), 409);
    assert_eq!(
        err.message(),
        "Dictation settings changed during recording. Record again with the current settings."
    );
    assert!(fetch.calls().is_empty());

    // Stale custom URL / model -> 409 each.
    let custom_snap = snapshot(DictationEngine::Custom);
    write_settings(&app, &custom_snap);
    for mut mutated in [custom_snap.clone(), custom_snap.clone()] {
        if mutated.custom_base_url == BASE {
            mutated.custom_base_url = format!("{BASE}/other");
        } else {
            mutated.custom_model = "other".to_string();
        }
        let fetch = StubFetch::ok_text("x");
        let err = transcribe_batch(
            &app,
            DictationEngine::Custom,
            &mutated,
            PCM.to_vec(),
            &deps(fetch, never_local()),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status(), 409, "{mutated:?}");
    }
}

// parity: batch-stt.ts:140 — custom engine with no URL/model configured.
#[tokio::test]
async fn unconfigured_custom_refused_503_after_stale_check() {
    let (app, _dir, _data, _auth) = make_app().await;
    app.set_dictation_settings(&json!({"engine": "custom"}))
        .unwrap();
    let snap = lh_server::stt::BatchConfigSnapshot {
        engine: DictationEngine::Custom,
        language: "en".to_string(),
        custom_base_url: String::new(),
        custom_model: String::new(),
        groq_model: "whisper-large-v3-turbo".to_string(),
    };
    let fetch = StubFetch::ok_text("x");
    let err = transcribe_batch(
        &app,
        DictationEngine::Custom,
        &snap,
        PCM.to_vec(),
        &deps(fetch.clone(), never_local()),
    )
    .await
    .unwrap_err();
    assert_eq!(err.status(), 503);
    assert_eq!(
        err.message(),
        "Configure the custom transcription server and model in Settings first."
    );
    assert!(fetch.calls().is_empty());
}

// parity: tests/batch-stt.test.ts:195-208 — caps before transport.
#[tokio::test]
async fn pcm_caps_empty_odd_oversized() {
    let (app, _dir, _data, auth) = make_app().await;
    set_key(&auth, "OPENAI_API_KEY", Some("fake-openai"));
    let snap = snapshot(DictationEngine::Openai);
    write_settings(&app, &snap);

    for (pcm, status, message) in [
        (Vec::new(), 400u16, "Invalid PCM audio."),
        (vec![0u8], 400, "Invalid PCM audio."),
    ] {
        let fetch = StubFetch::ok_text("x");
        let err = transcribe_batch(
            &app,
            DictationEngine::Openai,
            &snap,
            pcm,
            &deps(fetch.clone(), never_local()),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status(), status);
        assert_eq!(err.message(), message);
        assert!(fetch.calls().is_empty());
    }

    let fetch = StubFetch::ok_text("x");
    let err = transcribe_batch(
        &app,
        DictationEngine::Openai,
        &snap,
        vec![0u8; DICTATION_MAX_PCM_BYTES + 2],
        &deps(fetch.clone(), never_local()),
    )
    .await
    .unwrap_err();
    assert_eq!(err.status(), 413);
    assert_eq!(err.message(), "Recording exceeds the ten-minute limit.");
    assert!(fetch.calls().is_empty());
}

async fn expect_upstream_error(
    app: &App,
    engine: DictationEngine,
    snap: &lh_server::stt::BatchConfigSnapshot,
    fetch: Arc<StubFetch>,
) -> SttError {
    transcribe_batch(app, engine, snap, PCM.to_vec(), &deps(fetch, never_local()))
        .await
        .unwrap_err()
}

fn resp(status: u16, body: Value) -> Result<BatchFetchResponse, BatchFetchError> {
    Ok(BatchFetchResponse {
        status,
        body: body.to_string().into_bytes(),
    })
}

// parity: tests/batch-stt.test.ts:221-248 — OpenAI billing/spend/rate/model
// guidance, exact strings, no upstream text leakage, no retry.
#[tokio::test]
async fn openai_error_taxonomy_matches_ts() {
    let (app, _dir, _data, auth) = make_app().await;
    set_key(&auth, "OPENAI_API_KEY", Some("fake-openai"));
    let snap = snapshot(DictationEngine::Openai);
    write_settings(&app, &snap);

    let cases: [(u16, Value, &str); 4] = [
        (404, json!({"error": {"code": "model_not_found", "message": "private account and credential details"}}),
         "OpenAI transcription model is unavailable (404). Check that your API project has access to gpt-transcribe; the free API tier is not supported."),
        (429, json!({"error": {"code": "credit_balance_exhausted", "type": "insufficient_quota", "message": "private"}}),
         "OpenAI API credits exhausted (429). Add credits to your API billing account before recording again."),
        (429, json!({"error": {"code": "organization_spend_limit_exceeded", "type": "insufficient_quota"}}),
         "OpenAI organization API spend limit reached (429). Check your organization\u{2019}s API spend limits."),
        (429, json!({"error": {"code": "private unknown code", "type": "unknown", "message": "private message"}}),
         "OpenAI rejected transcription (429). Check API credits, billing, rate limits and project access to gpt-transcribe; the free API tier is not supported."),
    ];
    for (status, body, expected) in cases {
        let fetch = StubFetch::new(resp(status, body));
        let err = expect_upstream_error(&app, DictationEngine::Openai, &snap, fetch.clone()).await;
        assert_eq!(err.status(), 502);
        assert_eq!(err.message(), expected);
        assert!(!err.message().contains("private"));
        assert_eq!(fetch.calls().len(), 1, "diagnostic only; no retry");
    }

    // Non-classified status: generic label text, raw body never surfaced.
    let fetch = StubFetch::new(Ok(BatchFetchResponse {
        status: 401,
        body: b"sensitive upstream credential".to_vec(),
    }));
    let err = expect_upstream_error(&app, DictationEngine::Openai, &snap, fetch).await;
    assert_eq!(err.status(), 502);
    assert_eq!(err.message(), "OpenAI transcription failed (401).");
    assert!(!err.message().contains("sensitive"));
}

// parity: tests/batch-stt.test.ts:282-289 — the OpenAI classifier never
// applies to groq/custom; their failures stay the generic labelled text.
#[tokio::test]
async fn groq_and_custom_errors_stay_generic() {
    let (app, _dir, _data, auth) = make_app().await;
    set_key(&auth, "GROQ_API_KEY", Some("fake-groq"));
    for (engine, expected) in [
        (DictationEngine::Groq, "Groq transcription failed (429)."),
        (
            DictationEngine::Custom,
            "Custom transcription server transcription failed (429).",
        ),
    ] {
        let snap = snapshot(engine);
        write_settings(&app, &snap);
        let fetch = StubFetch::new(resp(
            429,
            json!({"error": {"code": "credit_balance_exhausted"}}),
        ));
        let err = expect_upstream_error(&app, engine, &snap, fetch).await;
        assert_eq!(err.status(), 502);
        assert_eq!(err.message(), expected);
    }
}

// parity: tests/batch-stt.test.ts:210-219 + batch-stt.ts:186-193 — invalid
// success bodies, oversized bodies, timeout, and transport failures.
#[tokio::test]
async fn invalid_bodies_timeout_and_transport_taxonomy() {
    let (app, _dir, _data, auth) = make_app().await;
    set_key(&auth, "OPENAI_API_KEY", Some("fake-openai"));
    let snap = snapshot(DictationEngine::Openai);
    write_settings(&app, &snap);
    let generic = "Transcription could not be completed. Check your dictation provider settings and try again.";

    // Parsed JSON, non-string text -> labelled invalid message.
    let fetch = StubFetch::new(resp(200, json!({"text": 42})));
    let err = expect_upstream_error(&app, DictationEngine::Openai, &snap, fetch).await;
    assert_eq!(err.status(), 502);
    assert_eq!(err.message(), "OpenAI returned an invalid transcription.");

    // Malformed JSON -> TS catch-all generic.
    let fetch = StubFetch::new(Ok(BatchFetchResponse {
        status: 200,
        body: b"not json".to_vec(),
    }));
    let err = expect_upstream_error(&app, DictationEngine::Openai, &snap, fetch).await;
    assert_eq!((err.status(), err.message()), (502, generic));

    // Oversized success body -> generic (TS BodyLimit into the catch).
    let fetch = StubFetch::new(Ok(BatchFetchResponse {
        status: 200,
        body: vec![b'x'; 1024 * 1024 + 1],
    }));
    let err = expect_upstream_error(&app, DictationEngine::Openai, &snap, fetch).await;
    assert_eq!((err.status(), err.message()), (502, generic));

    // Timeout -> 504 exact.
    let fetch = StubFetch::new(Err(BatchFetchError::Timeout));
    let err = expect_upstream_error(&app, DictationEngine::Openai, &snap, fetch).await;
    assert_eq!(
        (err.status(), err.message()),
        (504, "Transcription timed out.")
    );

    // Transport failure -> generic 502.
    let fetch = StubFetch::new(Err(BatchFetchError::Transport("conn reset".into())));
    let err = expect_upstream_error(&app, DictationEngine::Openai, &snap, fetch).await;
    assert_eq!((err.status(), err.message()), (502, generic));
}

// parity: tests/batch-stt.test.ts:210-212 — missing cloud keys fail closed.
#[tokio::test]
async fn missing_cloud_keys_fail_closed_503() {
    let (app, _dir, _data, _auth) = make_app().await;
    for (engine, expected) in [
        (
            DictationEngine::Openai,
            "OpenAI dictation needs an API key in Settings.",
        ),
        (
            DictationEngine::Groq,
            "Groq dictation needs an API key in Settings.",
        ),
    ] {
        let snap = snapshot(engine);
        write_settings(&app, &snap);
        let fetch = StubFetch::ok_text("x");
        let err = transcribe_batch(
            &app,
            engine,
            &snap,
            PCM.to_vec(),
            &deps(fetch.clone(), never_local()),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status(), 503, "{engine:?}");
        assert_eq!(err.message(), expected);
        assert!(fetch.calls().is_empty());
    }
}

// STT2 (until STT4): the production local transcriber is honestly
// unavailable — TS message, no cloud substitution, no fetch call.
#[tokio::test]
async fn parakeet_unavailable_is_honest() {
    let (app, _dir, _data, _auth) = make_app().await;
    let snap = snapshot(DictationEngine::Parakeet);
    write_settings(&app, &snap);
    let fetch = StubFetch::ok_text("must not be used");
    let deps = BatchDeps::new(fetch.clone(), Arc::new(UnavailableLocalTranscriber));
    let err = transcribe_batch(&app, DictationEngine::Parakeet, &snap, PCM.to_vec(), &deps)
        .await
        .unwrap_err();
    assert_eq!(err.status(), 502);
    assert_eq!(
        err.message(),
        "The on-device speech model is not downloaded"
    );
    assert!(fetch.calls().is_empty());

    // The App layer (production deps) agrees, with no network involved.
    let err = app
        .transcribe_batch("parakeet", &snap.to_json_value(), PCM.to_vec())
        .await
        .unwrap_err();
    assert_eq!(err.status(), 502);
    assert_eq!(
        err.message(),
        "The on-device speech model is not downloaded"
    );
}
