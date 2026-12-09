//! The demo-builder job: write → headless run → verify gate →
//! delivery, through the public `App` API with scripted faux runs and
//! fake verifiers (no browser, no network).
//! Parity: learnharness/tests/demos.test.tsx:606-684 (builder loop),
//! :880-918 (runner delivery) — spec 03 §4, design §2.3 (Batch V3).

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lh_browser::fake::FakeVerifier;
use lh_browser::{BrowserError, DemoRunResult, DemoVerifier, RunDemoOptions};
use lh_core::chat::{ChatKind, ChatRecord};
use lh_core::ids::now_iso;
use lh_core::jobs::{CreateJobInit, JobRecord};
use lh_pi_client::SidecarConfig;
use lh_pi_protocol::{FauxScript, FauxStep};
use lh_server::*;
use serde_json::{json, Value};

const GOOD_HTML: &str =
    "<!doctype html><html><body><canvas id=\"c\"></canvas><script>requestAnimationFrame(function step(){});</script></body></html>";
const BROKEN_HTML: &str = "<!doctype html><html><body>BROKEN<script>foo();</script></body></html>";

fn tool_call(id: &str, name: &str, args: Value) -> Value {
    json!({"type": "toolCall", "id": id, "name": name, "arguments": args})
}

fn text_content(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn scripted(steps: Vec<Vec<Value>>) -> FauxScript {
    FauxScript {
        steps: steps
            .into_iter()
            .map(|content| FauxStep {
                content,
                ..Default::default()
            })
            .collect(),
    }
}

fn text_step(text: &str) -> FauxScript {
    scripted(vec![vec![text_content(text)]])
}

async fn app_with(
    turn_scripts: Vec<FauxScript>,
    job_scripts: Vec<(&str, Vec<FauxScript>)>,
) -> (App, tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let mut map: HashMap<String, VecDeque<FauxScript>> = HashMap::new();
    for (kind, scripts) in job_scripts {
        map.insert(kind.to_string(), VecDeque::from(scripts));
    }
    let config = AppConfig {
        data_dir: data_dir.clone(),
        auth_file: dir.path().join("auth.json"),
        sidecar: SidecarConfig::discover(),
        faux_scripts: Some(Arc::new(Mutex::new(VecDeque::from(turn_scripts)))),
        job_faux_scripts: Some(Arc::new(Mutex::new(map))),
        enable_compaction: true,
        enable_extraction: true,
        prepare_stages: None,
    };
    (App::start(config).await.expect("start"), dir, data_dir)
}

fn seed_chat(data_dir: &Path, id: &str) {
    let mut record = ChatRecord::new(id.to_string(), "Test session".into(), now_iso());
    let _ = ChatKind::Teach;
    *record.messages_mut() = vec![];
    lh_store::ChatStore::new(data_dir).save(&record).unwrap();
}

fn seed_job(data_dir: &Path, chat_id: &str, input: Value) -> JobRecord {
    lh_store::JobStore::new(data_dir)
        .create_job(CreateJobInit {
            kind: "demo".to_string(),
            chat_id: chat_id.to_string(),
            tool_call_id: format!("call_{chat_id}"),
            input: Some(input),
            activity: None,
            plugin: None,
        })
        .unwrap()
}

fn get_job(data_dir: &Path, job_id: &str) -> Option<JobRecord> {
    lh_store::JobStore::new(data_dir).get_job(job_id)
}

fn chat_messages(app: &App, chat_id: &str) -> Vec<Value> {
    app.load_chat(chat_id)
        .map(|r| r.messages().to_vec())
        .unwrap_or_default()
}

fn delivered(job: &JobRecord) -> bool {
    job.delivery()
        .is_some_and(|d| d.status == lh_core::jobs::DeliveryStatus::Delivered)
}

async fn wait_until<F: Fn() -> bool>(what: &str, pred: F) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while std::time::Instant::now() < deadline {
        if pred() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for {what}");
}

async fn wait_job_settled(app: &App, data_dir: &Path, chat_id: &str, job_id: &str) -> JobRecord {
    let app2 = app.clone();
    let data2 = data_dir.to_path_buf();
    let chat = chat_id.to_string();
    let job = job_id.to_string();
    wait_until("job settled and delivered", move || {
        let steer_in = chat_messages(&app2, &chat)
            .iter()
            .any(|m| m.get("id").and_then(Value::as_str) == Some(format!("steer_{job}").as_str()));
        get_job(&data2, &job).is_some_and(|j| delivered(&j)) && steer_in
    })
    .await;
    get_job(data_dir, job_id).unwrap()
}

fn demo_steer(app: &App, chat_id: &str, job_id: &str) -> Value {
    chat_messages(app, chat_id)
        .into_iter()
        .find(|m| m.get("id").and_then(Value::as_str) == Some(format!("steer_{job_id}").as_str()))
        .expect("delivery steer in record")
}

type VerifierCalls = Arc<Mutex<Vec<(String, Option<String>)>>>;

/// TS `fakeHeadless({ brokenWhenIncludes })` (demos.test.tsx:151-183):
/// BROKEN_RUN for html matching the needle, else the clean run.
struct BrokenWhenVerifier {
    needle: String,
    calls: VerifierCalls,
}

#[async_trait::async_trait]
impl DemoVerifier for BrokenWhenVerifier {
    fn unavailable_reason(&self) -> Option<String> {
        None
    }
    async fn run_demo(
        &self,
        html: &str,
        opts: RunDemoOptions,
    ) -> Result<DemoRunResult, BrowserError> {
        self.calls
            .lock()
            .unwrap()
            .push((html.to_string(), opts.probe.clone()));
        if html.contains(&self.needle) {
            Ok(DemoRunResult::new(
                vec!["Uncaught ReferenceError: foo is not defined".to_string()],
                vec![],
                vec![],
                None,
                opts.probe.is_some(),
            ))
        } else {
            Ok(DemoRunResult::new(
                vec![],
                vec![],
                vec![],
                None,
                opts.probe.is_some(),
            ))
        }
    }
}

/// TS `noChromeHeadless()` (demos.test.tsx:185-199).
struct UnavailableVerifier {
    reason: String,
    run_calls: Arc<Mutex<usize>>,
}

#[async_trait::async_trait]
impl DemoVerifier for UnavailableVerifier {
    fn unavailable_reason(&self) -> Option<String> {
        Some(self.reason.clone())
    }
    async fn run_demo(
        &self,
        _html: &str,
        _opts: RunDemoOptions,
    ) -> Result<DemoRunResult, BrowserError> {
        *self.run_calls.lock().unwrap() += 1;
        Err(BrowserError::Protocol("should not run".to_string()))
    }
}

// parity: demos.test.tsx:883-910 — write → run → notes delivers
// {title (builder-trimmed), html, tested:true, notes}; the gate needs
// no extra run because tested_html == html and the run was clean.
#[tokio::test]
async fn demo_happy_path_writes_runs_and_delivers() {
    let script = scripted(vec![
        vec![tool_call("w1", "write_demo", json!({"html": GOOD_HTML}))],
        vec![tool_call("r1", "run_demo", json!({}))],
        vec![text_content("Sweep the rate slider.")],
    ]);
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Teaching with the demo now.")],
        vec![("demo", vec![script])],
    )
    .await;
    let fake = Arc::new(FakeVerifier::ok());
    app.set_demo_verifier(fake.clone());
    seed_chat(&data_dir, "chat_happy");
    let job = seed_job(
        &data_dir,
        "chat_happy",
        json!({"title": "  Damped oscillator  ", "brief": "A mass on a spring."}),
    );
    let job_id = job.id().to_string();
    let _ = app.list_jobs("chat_happy");

    let done = wait_job_settled(&app, &data_dir, "chat_happy", &job_id).await;
    assert_eq!(done.status(), "done");
    assert_eq!(done.activity(), "finished");
    assert_eq!(
        done.result().unwrap().clone(),
        json!({
            "title": "Damped oscillator",
            "html": GOOD_HTML,
            "tested": true,
            "notes": "Sweep the rate slider.",
        })
    );
    let calls = fake.calls();
    assert_eq!(calls.len(), 1, "clean tested html skips the gate run");
    assert_eq!(calls[0].html, GOOD_HTML);
    let steer = demo_steer(&app, "chat_happy", &job_id);
    let content = steer["content"].as_str().unwrap();
    assert!(
        content.contains("is built, headlessly tested, and rendered in the lesson"),
        "{content}"
    );
    assert!(content.contains("Sweep the rate slider."), "{content}");
}

// parity: demos.test.tsx:621-644 — broken first run → fix → clean run
// (with probe) → the FIXED html delivers; exactly two verifier runs.
#[tokio::test]
async fn demo_fix_iteration_delivers_fixed_html() {
    let script = scripted(vec![
        vec![tool_call("w1", "write_demo", json!({"html": BROKEN_HTML}))],
        vec![tool_call("r1", "run_demo", json!({}))],
        vec![tool_call("w2", "write_demo", json!({"html": GOOD_HTML}))],
        vec![tool_call(
            "r2",
            "run_demo",
            json!({"probe": "typeof step === 'function'"}),
        )],
        vec![text_content(
            "Drag the damping slider to see the oscillation decay.",
        )],
    ]);
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Teaching with the fixed demo.")],
        vec![("demo", vec![script])],
    )
    .await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    app.set_demo_verifier(Arc::new(BrokenWhenVerifier {
        needle: "BROKEN".to_string(),
        calls: calls.clone(),
    }));
    seed_chat(&data_dir, "chat_fix");
    let job = seed_job(
        &data_dir,
        "chat_fix",
        json!({"title": "Damped oscillator", "brief": "A mass on a spring with a damping slider."}),
    );
    let job_id = job.id().to_string();
    let _ = app.list_jobs("chat_fix");

    let done = wait_job_settled(&app, &data_dir, "chat_fix", &job_id).await;
    assert_eq!(done.status(), "done");
    let result = done.result().unwrap().clone();
    assert_eq!(result["html"], GOOD_HTML, "delivers the FIXED html");
    assert_eq!(
        result["notes"],
        "Drag the damping slider to see the oscillation decay."
    );
    let calls = calls.lock().unwrap().clone();
    assert_eq!(
        calls.len(),
        2,
        "broken run, then the fixed one — no gate run"
    );
    assert_eq!(calls[0], (BROKEN_HTML.to_string(), None));
    assert_eq!(
        calls[1],
        (
            GOOD_HTML.to_string(),
            Some("typeof step === 'function'".to_string())
        )
    );
}

// parity: demos.test.tsx:646-656 — the model forgets run_demo; the
// gate still verifies (one verifier run) and delivers.
#[tokio::test]
async fn demo_forgot_run_demo_final_verification_gate() {
    let script = scripted(vec![
        vec![tool_call("w1", "write_demo", json!({"html": GOOD_HTML}))],
        vec![text_content("Done.")],
    ]);
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Teaching with the demo.")],
        vec![("demo", vec![script])],
    )
    .await;
    let fake = Arc::new(FakeVerifier::ok());
    app.set_demo_verifier(fake.clone());
    seed_chat(&data_dir, "chat_gate");
    let job = seed_job(&data_dir, "chat_gate", json!({"title": "T", "brief": "b"}));
    let job_id = job.id().to_string();
    let _ = app.list_jobs("chat_gate");

    let done = wait_job_settled(&app, &data_dir, "chat_gate", &job_id).await;
    assert_eq!(done.status(), "done");
    assert_eq!(done.result().unwrap()["html"], GOOD_HTML);
    assert_eq!(done.result().unwrap()["tested"], true);
    let calls = fake.calls();
    assert_eq!(calls.len(), 1, "the gate ran the demo once itself");
    assert_eq!(calls[0].html, GOOD_HTML);
    assert_eq!(calls[0].probe, None, "the gate run carries no probe");
}

// parity: demos.test.tsx:658-669 + demo-builder.ts:246-253 — a demo
// that NEVER passes is not delivered: html "" with FAILED notes
// (failureSummary through the gate's own run), job lands error, and
// the failure steer still delivers. The model did run run_demo here,
// so the gate condition fires on !lastResult.ok and verifies again.
#[tokio::test]
async fn demo_never_passes_gate_fails_with_failure_summary() {
    let script = scripted(vec![
        vec![tool_call("w1", "write_demo", json!({"html": BROKEN_HTML}))],
        vec![tool_call("r1", "run_demo", json!({}))],
        vec![text_content("It works, trust me.")],
    ]);
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Falling back to prose.")],
        vec![("demo", vec![script])],
    )
    .await;
    let fake = Arc::new(FakeVerifier::new(DemoRunResult::new(
        vec!["c1".into(), "c2".into(), "c3".into()],
        vec!["p1".into(), "p2".into(), "p3".into()],
        vec!["f1".into(), "f2".into(), "f3".into()],
        None,
        false,
    )));
    app.set_demo_verifier(fake.clone());
    seed_chat(&data_dir, "chat_never");
    let job = seed_job(
        &data_dir,
        "chat_never",
        json!({"title": "T", "brief": "build something broken"}),
    );
    let job_id = job.id().to_string();
    let _ = app.list_jobs("chat_never");

    let done = wait_job_settled(&app, &data_dir, "chat_never", &job_id).await;
    assert_eq!(done.status(), "error");
    let expected_notes = "FAILED: the demo never passed headless verification (3 console errors, 3 page errors, 3 failed requests — c1 | c2 | c3 | p1 | p2).";
    assert_eq!(
        done.result().unwrap().clone(),
        json!({"title": "T", "html": "", "tested": true, "notes": expected_notes})
    );
    assert_eq!(done.error(), Some(expected_notes));
    assert_eq!(
        fake.calls().len(),
        2,
        "the tool run plus the gate's final verification"
    );
    let steer = demo_steer(&app, "chat_never", &job_id);
    assert!(
        steer["content"]
            .as_str()
            .unwrap()
            .contains("could not be built"),
        "{}",
        steer["content"]
    );
}

// parity: demos.test.tsx:671-676 + demo-builder.ts:190-193 — no
// Chrome fails fast: FAILED bare reason, builder never runs, the
// verifier is never asked to run a demo. TS order is engine-resolve
// BEFORE the unavailable check (runner.ts:208-264), so the Rust
// per-kind faux queue pops its front script at resolve even though
// no model call happens (queue 2 → 1); TS's override pointer is not
// consumed — a test-seam artifact only (see run_demo_job).
#[tokio::test]
async fn demo_unavailable_fails_fast_without_running_builder() {
    let script = || {
        scripted(vec![
            vec![tool_call("w1", "write_demo", json!({"html": GOOD_HTML}))],
            vec![text_content("should never be reached")],
        ])
    };
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Falling back to prose.")],
        vec![("demo", vec![script(), script()])],
    )
    .await;
    let run_calls = Arc::new(Mutex::new(0usize));
    app.set_demo_verifier(Arc::new(UnavailableVerifier {
        reason: "No Chrome/Chromium found for headless testing.".to_string(),
        run_calls: run_calls.clone(),
    }));
    seed_chat(&data_dir, "chat_nochrome");
    let job = seed_job(
        &data_dir,
        "chat_nochrome",
        json!({"title": "T", "brief": "b"}),
    );
    let job_id = job.id().to_string();
    let _ = app.list_jobs("chat_nochrome");

    let done = wait_job_settled(&app, &data_dir, "chat_nochrome", &job_id).await;
    assert_eq!(done.status(), "error");
    assert_eq!(
        done.result().unwrap().clone(),
        json!({
            "title": "T",
            "html": "",
            "tested": true,
            "notes": "FAILED: No Chrome/Chromium found for headless testing.",
        })
    );
    assert_eq!(*run_calls.lock().unwrap(), 0, "run_demo never invoked");
    let queue = app.config().job_faux_scripts.clone().expect("queue");
    assert_eq!(
        queue.lock().unwrap()["demo"].len(),
        1,
        "resolve popped script 1 (TS engine-first order); the builder ran no step of it"
    );
}

// parity: demos.test.tsx:678-683 + demo-builder.ts:225-232 — final
// text only: FAILED never-wrote with the 300-unit slice; the blank
// title falls back to "Interactive demo" (runner.ts:423).
#[tokio::test]
async fn demo_never_wrote_fails_with_final_text_slice() {
    let final_text = "I cannot build this. ".repeat(30); // 630 chars
    let script = scripted(vec![vec![text_content(&final_text)]]);
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Falling back to prose.")],
        vec![("demo", vec![script])],
    )
    .await;
    let fake = Arc::new(FakeVerifier::ok());
    app.set_demo_verifier(fake.clone());
    seed_chat(&data_dir, "chat_nowrite");
    let job = seed_job(
        &data_dir,
        "chat_nowrite",
        json!({"title": "   ", "brief": "b"}),
    );
    let job_id = job.id().to_string();
    let _ = app.list_jobs("chat_nowrite");

    let done = wait_job_settled(&app, &data_dir, "chat_nowrite", &job_id).await;
    assert_eq!(done.status(), "error");
    let expected_notes = format!(
        "FAILED: the builder never wrote a demo. ({})",
        &final_text[..300]
    );
    assert_eq!(
        done.result().unwrap().clone(),
        json!({"title": "Interactive demo", "html": "", "tested": true, "notes": expected_notes})
    );
    assert!(fake.calls().is_empty(), "nothing written, nothing run");
}

// parity: demo-builder.ts:239-244 — the gate's own run throws:
// FAILED final verification crashed, html "".
#[tokio::test]
async fn demo_final_verification_crash_fails() {
    let script = scripted(vec![
        vec![tool_call("w1", "write_demo", json!({"html": GOOD_HTML}))],
        vec![text_content("Done.")],
    ]);
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Falling back to prose.")],
        vec![("demo", vec![script])],
    )
    .await;
    let fake = Arc::new(FakeVerifier::failing("browser died"));
    app.set_demo_verifier(fake.clone());
    seed_chat(&data_dir, "chat_gatecrash");
    let job = seed_job(
        &data_dir,
        "chat_gatecrash",
        json!({"title": "T", "brief": "b"}),
    );
    let job_id = job.id().to_string();
    let _ = app.list_jobs("chat_gatecrash");

    let done = wait_job_settled(&app, &data_dir, "chat_gatecrash", &job_id).await;
    assert_eq!(done.status(), "error");
    assert_eq!(
        done.result().unwrap()["notes"],
        "FAILED: final verification crashed — CDP protocol error: browser died"
    );
    assert_eq!(done.result().unwrap()["html"], "");
    assert_eq!(fake.calls().len(), 1, "only the gate attempted a run");
}

// parity: demo-builder.ts:219-222 — runSubagent throws (here a
// provider error step): FAILED the builder crashed — <msg>.
#[tokio::test]
async fn demo_builder_crash_fails() {
    let script = FauxScript {
        steps: vec![FauxStep {
            content: vec![text_content("partial")],
            stop_reason: Some("error".to_string()),
            error_message: Some("provider exploded".to_string()),
        }],
    };
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Falling back to prose.")],
        vec![("demo", vec![script])],
    )
    .await;
    app.set_demo_verifier(Arc::new(FakeVerifier::ok()));
    seed_chat(&data_dir, "chat_crash");
    let job = seed_job(&data_dir, "chat_crash", json!({"title": "T", "brief": "b"}));
    let job_id = job.id().to_string();
    let _ = app.list_jobs("chat_crash");

    let done = wait_job_settled(&app, &data_dir, "chat_crash", &job_id).await;
    assert_eq!(done.status(), "error");
    assert_eq!(
        done.result().unwrap().clone(),
        json!({
            "title": "T",
            "html": "",
            "tested": true,
            "notes": "FAILED: the builder crashed — provider exploded",
        })
    );
}

// parity: demo-builder.ts:188,256 — notes(finalText) is undefined
// for blank final text, and the result omits the key entirely.
#[tokio::test]
async fn demo_blank_final_text_omits_notes() {
    let script = scripted(vec![
        vec![tool_call("w1", "write_demo", json!({"html": GOOD_HTML}))],
        vec![tool_call("r1", "run_demo", json!({}))],
        vec![text_content("   ")],
    ]);
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Teaching with the demo.")],
        vec![("demo", vec![script])],
    )
    .await;
    app.set_demo_verifier(Arc::new(FakeVerifier::ok()));
    seed_chat(&data_dir, "chat_nonotes");
    let job = seed_job(
        &data_dir,
        "chat_nonotes",
        json!({"title": "T", "brief": "b"}),
    );
    let job_id = job.id().to_string();
    let _ = app.list_jobs("chat_nonotes");

    let done = wait_job_settled(&app, &data_dir, "chat_nonotes", &job_id).await;
    assert_eq!(done.status(), "done");
    let result = done.result().unwrap().clone();
    assert_eq!(result["html"], GOOD_HTML);
    assert!(result.get("notes").is_none(), "notes omitted: {result}");
}
