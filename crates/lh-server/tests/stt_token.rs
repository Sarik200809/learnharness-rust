//! Dictation STT services: Deepgram token mint, custom-STT credential
//! binding, dictation engine selection, and the clear-on-rebind settings
//! write — through the public `App` API with a stubbed grant seam (no
//! network). Parity: learnharness/tests/stt-token-route.test.ts,
//! tests/batch-stt.test.ts (custom key + settings selection cases),
//! tests/dictation-language.test.ts (section write) — Batch STT1.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Once};

use async_trait::async_trait;
use lh_pi_client::SidecarConfig;
use lh_pi_protocol::FauxScript;
use lh_server::stt::{DeepgramGrant, SttError, format_token_grant_error};
use lh_server::{App, AppConfig};
use serde_json::{Value, json};

static ENV_ONCE: Once = Once::new();

/// Isolate every test in this binary from the developer's real env keys:
/// only the temp auth file counts (TS `LH_IGNORE_ENV_KEYS=1` parity).
fn ignore_env_keys() {
    ENV_ONCE.call_once(|| {
        std::env::set_var("LH_IGNORE_ENV_KEYS", "1");
    });
}

struct StubGrant {
    result: Mutex<Result<(u16, String), String>>,
    calls: Mutex<Vec<(String, u64)>>,
}

impl StubGrant {
    fn new(result: Result<(u16, String), String>) -> Arc<Self> {
        Arc::new(Self {
            result: Mutex::new(result),
            calls: Mutex::new(Vec::new()),
        })
    }
    fn calls(&self) -> Vec<(String, u64)> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl DeepgramGrant for StubGrant {
    async fn grant(&self, key: &str, ttl_seconds: u64) -> Result<(u16, String), String> {
        self.calls
            .lock()
            .unwrap()
            .push((key.to_string(), ttl_seconds));
        self.result.lock().unwrap().clone()
    }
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

fn set_file_key(auth_file: &std::path::Path, value: Option<&str>) {
    lh_store::AuthStore::new(auth_file)
        .set("DEEPGRAM_API_KEY", value.map(str::to_string))
        .unwrap();
}

const BASE: &str = "http://localhost:8000/v1";
const NO_KEY_MSG: &str = "No DEEPGRAM_API_KEY — add it to auth.json (desktop) or .env.local (dev).";

// parity: learnharness/tests/stt-token-route.test.ts:46-59
#[tokio::test]
async fn mint_without_key_is_503_and_never_calls_the_grant() {
    let (app, _dir, _data, _auth) = make_app().await;
    let stub = StubGrant::new(Ok((200, "{\"access_token\":\"unexpected\"}".into())));
    app.set_deepgram_grant(Some(stub.clone()));
    let err = app.mint_deepgram_token().await.unwrap_err();
    assert_eq!(err, SttError::NoDeepgramKey);
    assert_eq!(err.status(), 503);
    assert_eq!(err.message(), NO_KEY_MSG);
    assert!(stub.calls().is_empty(), "grant must not be called");
}

// parity: tests/stt-token-route.test.ts:61-133 (403/401 guidance, no raw dump)
#[tokio::test]
async fn mint_403_and_401_carry_exact_guidance() {
    let (app, _dir, _data, auth) = make_app().await;
    set_file_key(&auth, Some("dg-test-key"));
    for (upstream, detail, expected) in [
        (
            403u16,
            "{\"err_code\":\"FORBIDDEN\",\"err_msg\":\"Insufficient permissions.\"}",
            "Deepgram rejected token minting (403 Forbidden): check that your API key has the Member role (or higher) in the Deepgram console, as required to mint temporary dictation tokens.",
        ),
        (
            401,
            "{\"err_code\":\"INVALID_AUTH\"}",
            "Deepgram rejected authentication (401): check your Deepgram API key in Settings → Providers → Dictation and replace it if invalid or revoked.",
        ),
    ] {
        let stub = StubGrant::new(Ok((upstream, detail.into())));
        app.set_deepgram_grant(Some(stub));
        let err = app.mint_deepgram_token().await.unwrap_err();
        assert_eq!(err.status(), 502);
        assert_eq!(err.message(), expected);
        assert!(!err.message().contains("err_code"));
        assert!(!err.message().contains('{'));
    }
}

// parity: tests/stt-token-route.test.ts:135-148 (other statuses keep bounded detail)
#[tokio::test]
async fn mint_other_statuses_keep_200_char_detail() {
    let detail = "upstream exploded".repeat(20);
    let expected = format!("Deepgram token grant failed (500): {}", &detail[..200]);
    assert_eq!(format_token_grant_error(500, &detail), expected);
    let (app, _dir, _data, auth) = make_app().await;
    set_file_key(&auth, Some("dg-test-key"));
    app.set_deepgram_grant(Some(StubGrant::new(Ok((500, detail)))));
    let err = app.mint_deepgram_token().await.unwrap_err();
    assert_eq!(err.status(), 502);
    assert_eq!(err.message(), expected);
}

// parity: tests/stt-token-route.test.ts:150-172 (no-token 200, transport failure)
#[tokio::test]
async fn mint_no_token_bad_json_and_transport_errors() {
    let (app, _dir, _data, auth) = make_app().await;
    set_file_key(&auth, Some("dg-test-key"));

    app.set_deepgram_grant(Some(StubGrant::new(Ok((200, "{}".into())))));
    let err = app.mint_deepgram_token().await.unwrap_err();
    assert_eq!(err, SttError::GrantNoToken);
    assert_eq!(err.status(), 502);
    assert_eq!(err.message(), "Deepgram grant returned no token");

    // TS: a 200 whose body fails res.json() lands in the catch.
    app.set_deepgram_grant(Some(StubGrant::new(Ok((200, "not json".into())))));
    let err = app.mint_deepgram_token().await.unwrap_err();
    assert_eq!(err, SttError::GrantUnreachable);
    assert_eq!(err.message(), "Deepgram unreachable");

    app.set_deepgram_grant(Some(StubGrant::new(Err("network down".into()))));
    let err = app.mint_deepgram_token().await.unwrap_err();
    assert_eq!(err, SttError::GrantUnreachable);
    assert_eq!(err.status(), 502);
}

// parity: tests/stt-token-route.test.ts:174-193 (success; url/auth/ttl captured wire-side)
#[tokio::test]
async fn mint_success_returns_token_with_file_key_and_300s_ttl() {
    let (app, _dir, _data, auth) = make_app().await;
    set_file_key(&auth, Some("dg-test-key-0123456789"));
    // Env-first is OFF under LH_IGNORE_ENV_KEYS=1: the env value must lose.
    let prev = std::env::var_os("DEEPGRAM_API_KEY");
    std::env::set_var("DEEPGRAM_API_KEY", "env-key-that-must-not-win");
    let stub = StubGrant::new(Ok((200, "{\"access_token\":\"short-lived-token\"}".into())));
    app.set_deepgram_grant(Some(stub.clone()));
    let token = app.mint_deepgram_token().await.expect("mint");
    match prev {
        Some(v) => std::env::set_var("DEEPGRAM_API_KEY", v),
        None => std::env::remove_var("DEEPGRAM_API_KEY"),
    }
    assert_eq!(token, "short-lived-token");
    assert_eq!(
        stub.calls(),
        vec![("dg-test-key-0123456789".to_string(), 300)]
    );
}

// parity: tests/batch-stt.test.ts:52-80 (selection incl. malformed-record gate)
#[tokio::test]
async fn dictation_engine_selection_summary_and_malformed_gate() {
    let (app, _dir, data, auth) = make_app().await;
    let settings_file = data.join("settings.json");

    // No saved engine, no key: nothing selected (other keys never count).
    set_file_key(&auth, None);
    assert_eq!(app.dictation_engine(), None);
    assert_eq!(app.settings_summary().dictation_engine, None);

    // Legacy Deepgram key alone selects Deepgram.
    set_file_key(&auth, Some("fake-deepgram"));
    assert_eq!(
        app.settings_summary().dictation_engine.as_deref(),
        Some("deepgram")
    );

    // A saved engine wins regardless of the key.
    app.set_dictation_settings(&json!({"engine": "parakeet"}))
        .unwrap();
    set_file_key(&auth, None);
    assert_eq!(app.dictation_engine().map(|e| e.id()), Some("parakeet"));

    // Malformed persisted engine: no legacy fallback while a key exists.
    set_file_key(&auth, Some("fake-deepgram"));
    std::fs::write(
        &settings_file,
        "{\"version\":1,\"dictation\":{\"engine\":\"not-an-engine\"}}",
    )
    .unwrap();
    assert_eq!(
        app.dictation_engine(),
        None,
        "malformed routing must not fall back"
    );
    std::fs::write(&settings_file, "{").unwrap();
    assert_eq!(
        app.dictation_engine(),
        None,
        "corrupt record must not fall back"
    );
    std::fs::remove_file(&settings_file).unwrap();
    assert_eq!(
        app.dictation_engine().map(|e| e.id()),
        Some("deepgram"),
        "genuinely absent settings are legacy eligible"
    );
}

// parity: tests/batch-stt.test.ts:303-333 (bound, hidden, cleared, corrupt-safe)
#[tokio::test]
async fn custom_key_is_bound_hidden_and_cleared_on_rebind() {
    let (app, _dir, data, auth) = make_app().await;
    let store = lh_store::AuthStore::new(&auth);
    app.set_dictation_settings(&json!({
        "engine": "custom", "language": "en",
        "customBaseUrl": BASE, "customModel": "whisper"
    }))
    .unwrap();

    // Wrong URL: TS 409, checked before any key handling.
    let err = app
        .set_custom_stt_key(&format!("{BASE}/wrong"), Some("secret"))
        .unwrap_err();
    assert_eq!(err, SttError::CustomKeyConflict);
    assert_eq!(err.status(), 409);
    assert_eq!(
        err.message(),
        "Save the custom transcription URL first, then enter its key."
    );
    assert!(!app.custom_stt_key_present());

    // Trailing slash normalizes; the key is trimmed before storing.
    app.set_custom_stt_key(&format!("{BASE}/"), Some(" secret "))
        .unwrap();
    assert!(app.custom_stt_key_present());
    let cred = store.read_custom_stt_auth().expect("stored");
    assert_eq!(cred.base_url, BASE);
    assert_eq!(cred.key, "secret");
    // Hidden from the generic inventory and the ordinary auth projection.
    assert!(!store.load().contains_key(lh_store::auth::CUSTOM_STT_AUTH));
    assert!(
        !app.settings_summary()
            .keys_present
            .iter()
            .any(|k| k == lh_store::auth::CUSTOM_STT_AUTH)
    );

    // Invalid key shape: TS 400, previous credential untouched.
    let err = app.set_custom_stt_key(BASE, Some("has space")).unwrap_err();
    assert_eq!(err.status(), 400);
    assert_eq!(err.message(), "Enter a valid non-empty API key.");
    assert!(app.custom_stt_key_present());

    // Rebind to another URL permanently clears the credential…
    app.set_dictation_settings(&json!({
        "engine": "custom", "customBaseUrl": format!("{BASE}/other"),
        "customModel": "whisper"
    }))
    .unwrap();
    assert!(!app.custom_stt_key_present());
    assert_eq!(store.read_custom_stt_auth(), None);
    // …even after restoring the old URL.
    app.set_dictation_settings(&json!({
        "engine": "custom", "customBaseUrl": BASE, "customModel": "whisper"
    }))
    .unwrap();
    assert!(
        !app.custom_stt_key_present(),
        "restored URL must not resurrect the key"
    );

    // DELETE needs the binding too, then clears.
    app.set_custom_stt_key(BASE, Some("new-secret")).unwrap();
    assert_eq!(
        app.set_custom_stt_key(&format!("{BASE}/nope"), None),
        Err(SttError::CustomKeyConflict)
    );
    app.set_custom_stt_key(BASE, None).unwrap();
    assert!(!app.custom_stt_key_present());

    // Corrupt auth file: mutation fails 500 and preserves the file.
    std::fs::write(&auth, "{malformed").unwrap();
    let err = app.set_custom_stt_key(BASE, Some("secret")).unwrap_err();
    assert_eq!(err.status(), 500);
    assert_eq!(
        err.message(),
        "Unable to save the custom transcription credential."
    );
    assert_eq!(std::fs::read_to_string(&auth).unwrap(), "{malformed");
    let _ = data; // settings live in data/; presence asserted via App above
}

// parity: app/api/settings/[section]/route.ts:148-156 (clear failure aborts)
#[tokio::test]
async fn rebind_clear_failure_aborts_the_settings_write() {
    let (app, _dir, data, auth) = make_app().await;
    app.set_dictation_settings(&json!({"customBaseUrl": BASE}))
        .unwrap();
    app.set_custom_stt_key(BASE, Some("secret")).unwrap();

    std::fs::write(&auth, "{malformed").unwrap();
    let err = app
        .set_dictation_settings(&json!({"customBaseUrl": format!("{BASE}/other")}))
        .unwrap_err();
    assert_eq!(err, SttError::ClearCustomKeyFailed);
    assert_eq!(err.status(), 500);
    assert_eq!(
        err.message(),
        "Unable to clear the previous custom transcription credential."
    );
    // The settings write never happened.
    let saved = lh_store::SettingsStore::new(&data).load().unwrap();
    assert_eq!(saved.dictation().custom_base_url, BASE);
}

// parity: src/server/settings-body.ts:480-489 exact errors + replace-whole,
// tests/dictation-language.test.ts:47-58,91-107 (bad writes persist nothing)
#[tokio::test]
async fn dictation_settings_body_validation_matches_ts() {
    let (app, _dir, data, _auth) = make_app().await;
    let saved_language = || {
        lh_store::SettingsStore::new(&data)
            .load()
            .unwrap()
            .dictation()
            .language
    };
    app.set_dictation_settings(&json!({"language": "pl"}))
        .unwrap();
    assert_eq!(saved_language(), "pl");

    let cases: Vec<(Value, &str)> = vec![
        (json!("pl"), "Invalid JSON body"),
        (json!([{"language": "pl"}]), "Invalid JSON body"),
        (json!({"language": "xx"}), "Unsupported dictation language"),
        (json!({"language": null}), "Unsupported dictation language"),
        (json!({"language": 3}), "Unsupported dictation language"),
        // TS checks language before engine.
        (
            json!({"language": "xx", "engine": "bogus"}),
            "Unsupported dictation language",
        ),
        (json!({"engine": "bogus"}), "Unsupported dictation engine"),
        (json!({"engine": null}), "Unsupported dictation engine"),
        (
            json!({"groqModel": "whisper-1"}),
            "Unsupported Groq dictation model",
        ),
        (
            json!({"customBaseUrl": "ftp://x.test"}),
            "Invalid transcription server base URL",
        ),
        (
            json!({"customBaseUrl": 7}),
            "Invalid transcription server base URL",
        ),
        (
            json!({"customModel": 7}),
            "Invalid transcription model name",
        ),
        (
            json!({"customModel": "m".repeat(257)}),
            "Invalid transcription model name",
        ),
    ];
    for (body, expected) in cases {
        let err = app.set_dictation_settings(&body).unwrap_err();
        assert_eq!(err.status(), 400, "{body}");
        assert_eq!(err.message(), expected, "{body}");
        assert_eq!(
            saved_language(),
            "pl",
            "failed write must persist nothing: {body}"
        );
    }

    // Empty body clears the section (replace-whole); whitespace URL is
    // a valid "not configured".
    let resolved = app.set_dictation_settings(&json!({})).unwrap();
    assert_eq!(resolved.language, "en");
    assert_eq!(resolved.engine, None);
    let resolved = app
        .set_dictation_settings(&json!({"customBaseUrl": "  ", "customModel": " m "}))
        .unwrap();
    assert_eq!(resolved.custom_base_url, "");
    assert_eq!(resolved.custom_model, "m");
}
