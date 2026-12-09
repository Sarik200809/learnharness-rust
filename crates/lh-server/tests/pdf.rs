//! PDF batch D4 end-to-end: the pdf-reader driver loop over scripted faux
//! runs, the unread-finish gate, the garbage-source failure shape, the
//! researcher's web_fetch_pdf threading, and dispatch admission through a
//! real teacher turn. Parity: learnharness/tests/jobs.test.ts:785-964 +
//! pdf-reader.test.ts + researcher-pdf.test.ts — spec 03 §4. No network:
//! provider/fetch seams are stubs, the model is scripted faux, and the PDF
//! is the committed oracle fixture read read-only.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lh_core::chat::{ChatKind, ChatRecord};
use lh_core::ids::now_iso;
use lh_core::jobs::{CreateJobInit, JobRecord};
use lh_pi_client::SidecarConfig;
use lh_pi_protocol::{FauxScript, FauxStep};
use lh_server::*;
use serde_json::{json, Value};

fn step(content: Vec<Value>) -> FauxScript {
    FauxScript {
        steps: vec![FauxStep {
            content,
            ..Default::default()
        }],
    }
}

fn text_step(text: &str) -> FauxScript {
    step(vec![json!({"type": "text", "text": text})])
}

fn tool_call(id: &str, name: &str, args: Value) -> Value {
    json!({"type": "toolCall", "id": id, "name": name, "arguments": args})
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

fn text_content(text: &str) -> Value {
    json!({"type": "text", "text": text})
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

fn seed_chat(data_dir: &Path, id: &str, messages: Vec<Value>) {
    let mut record = ChatRecord::new(id.to_string(), "Test session".into(), now_iso());
    *record.messages_mut() = messages;
    let _ = ChatKind::Teach;
    lh_store::ChatStore::new(data_dir).save(&record).unwrap();
}

fn seed_job(
    data_dir: &Path,
    kind: &str,
    chat_id: &str,
    tool_call_id: &str,
    input: Value,
) -> JobRecord {
    lh_store::JobStore::new(data_dir)
        .create_job(CreateJobInit {
            kind: kind.to_string(),
            chat_id: chat_id.to_string(),
            tool_call_id: tool_call_id.to_string(),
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

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../learnharness/tests/fixtures/"
    ))
    .join(name)
}

async fn wait_until<F: Fn() -> bool>(what: &str, pred: F) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while std::time::Instant::now() < deadline {
        if pred() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for {what}");
}

fn delivered(job: &JobRecord) -> bool {
    job.delivery()
        .is_some_and(|d| d.status == lh_core::jobs::DeliveryStatus::Delivered)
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

fn steer_of(app: &App, chat_id: &str, job_id: &str) -> Value {
    chat_messages(app, chat_id)
        .into_iter()
        .find(|m| m.get("id").and_then(Value::as_str) == Some(format!("steer_{job_id}").as_str()))
        .expect("delivery steer in record")
}

// parity: learnharness/tests/jobs.test.ts:825-855 (pdf job completes; the
// wake steer carries the brief) + pdf-reader.test.ts:192-207 (render path:
// images ride after the tool results, rendered pages are read pages).
// The driver slices one faux script across its iterations: pdf_info →
// pdf_render → final brief.
#[tokio::test]
async fn pdf_job_info_render_finish_delivers_steer() {
    let brief = "The physics formula is visible on page 2 (p. 2).";
    let script = scripted(vec![
        vec![tool_call("i1", "pdf_info", json!({}))],
        vec![tool_call(
            "r1",
            "pdf_render",
            json!({"pages": "2-3", "dpi": 150}),
        )],
        vec![text_content(brief)],
    ]);
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Teaching from the brief now.")],
        vec![("pdf", vec![script])],
    )
    .await;
    seed_chat(&data_dir, "chat_pdf_e2e", vec![]);
    let fixture = fixture("sample-3page.pdf");
    let job = seed_job(
        &data_dir,
        "pdf",
        "chat_pdf_e2e",
        "call-pdf1",
        json!({"path": fixture, "question": "what is the force formula?"}),
    );
    let job_id = job.id().to_string();

    let _ = app.list_jobs("chat_pdf_e2e");
    let done = wait_job_settled(&app, &data_dir, "chat_pdf_e2e", &job_id).await;
    assert_eq!(done.status(), "done");
    assert_eq!(done.activity(), "finished");
    let result = done
        .result()
        .expect("pdf result lands on the record")
        .clone();
    assert_eq!(
        result["path"].as_str().unwrap_or_default(),
        std::fs::canonicalize(&fixture).unwrap().to_string_lossy(),
        "the resolved absolute path (pdf-reader.ts resolveSourcePath)"
    );
    assert_eq!(result["question"], "what is the force formula?");
    assert_eq!(result["brief"], brief);
    assert_eq!(
        result["pagesRead"],
        json!([2, 3]),
        "rendered pages are read pages"
    );
    assert_eq!(result["pagesConsulted"], json!([2, 3]));

    let steer = steer_of(&app, "chat_pdf_e2e", &job_id);
    assert_eq!(steer["customType"], "subagent-steer");
    assert_eq!(steer["details"]["kind"], "pdf");
    assert_eq!(steer["details"]["result"], result);
    assert!(
        steer["content"].as_str().unwrap().contains(brief),
        "steer text carries the brief: {steer}"
    );
}

// parity: pdf-reader.test.ts:167-190 — the unread-finish gate: a brief
// finished with zero consultation is bounced with the gate message, the
// loop continues, and the honest brief (search-consulted) is delivered.
// pagesRead stays [] (search consults but does not read); consulted [1].
#[tokio::test]
async fn pdf_job_unread_finish_gate_bounces_invention() {
    let script = scripted(vec![
        vec![text_content("The answer is 42, trust me.")],
        vec![tool_call(
            "s1",
            "pdf_search",
            json!({"query": "integral", "literal": true}),
        )],
        vec![text_content(
            "Found it on page 1 (p. 1): the integral of x dx.",
        )],
    ]);
    let (app, _dir, data_dir) =
        app_with(vec![text_step("Noted.")], vec![("pdf", vec![script])]).await;
    seed_chat(&data_dir, "chat_pdf_gate", vec![]);
    let job = seed_job(
        &data_dir,
        "pdf",
        "chat_pdf_gate",
        "call-pdf-gate",
        json!({"path": fixture("sample-3page.pdf"), "question": "integral of x?"}),
    );
    let job_id = job.id().to_string();

    let _ = app.list_jobs("chat_pdf_gate");
    let done = wait_job_settled(&app, &data_dir, "chat_pdf_gate", &job_id).await;
    assert_eq!(done.status(), "done");
    let result = done.result().unwrap().clone();
    assert_eq!(
        result["brief"], "Found it on page 1 (p. 1): the integral of x dx.",
        "the invention brief must NOT be delivered (pdf-reader.ts:248-256)"
    );
    assert_eq!(
        result["pagesRead"],
        json!([]),
        "search hits consult, not read"
    );
    assert_eq!(result["pagesConsulted"], json!([1]));
}

// parity: jobs.test.ts:907-932 — an unreadable source: the upfront probe
// fails before any model content matters; the job lands error with the
// `PDF failed:` brief, empty page sets, and a steer that flags the gap.
// (Dispatch admission only requires a regular file, so a garbage file
// passes dispatch and fails here — checkPdfPath, jobs.ts:152-160.)
#[tokio::test]
async fn pdf_job_garbage_source_fails_with_pdf_failed_brief() {
    let (app, dir, data_dir) = app_with(
        vec![text_step("Understood — moving on without it.")],
        vec![("pdf", vec![text_step("never reached")])],
    )
    .await;
    let garbage = dir.path().join("not-a-pdf.pdf");
    std::fs::write(&garbage, b"this is not a pdf at all").unwrap();
    seed_chat(&data_dir, "chat_pdf_bad", vec![]);
    let job = seed_job(
        &data_dir,
        "pdf",
        "chat_pdf_bad",
        "call-pdf2",
        json!({"path": garbage, "question": "anything"}),
    );
    let job_id = job.id().to_string();

    let _ = app.list_jobs("chat_pdf_bad");
    let done = wait_job_settled(&app, &data_dir, "chat_pdf_bad", &job_id).await;
    assert_eq!(
        done.status(),
        "error",
        "the failure brief is a subagent failure"
    );
    let result = done.result().unwrap().clone();
    let brief = result["brief"].as_str().unwrap();
    assert!(brief.starts_with("PDF failed:"), "{brief}");
    assert!(
        !brief.contains("never reached"),
        "no model text leaked: {brief}"
    );
    assert_eq!(result["pagesRead"], json!([]));
    assert_eq!(result["pagesConsulted"], json!([]));
    let error = done.error().expect("error field written");
    assert!(
        !error.starts_with("PDF failed:"),
        "prefix stripped: {error}"
    );
    let steer = steer_of(&app, "chat_pdf_bad", &job_id);
    assert!(
        steer["content"].as_str().unwrap().contains("flag the gap"),
        "failure steer flags the gap: {steer}"
    );
}

// ─── researcher web_fetch_pdf ───────────────────────────────────────────────

struct StubFetchBytes {
    body: Vec<u8>,
    calls: Arc<Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl WebFetch for StubFetchBytes {
    async fn get(&self, _url: &str, _accept: &str) -> Result<FetchedPage, String> {
        Err("text fetch unused in this stub".to_string())
    }
    async fn get_bytes(
        &self,
        url: &str,
        _accept: &str,
        _max_bytes: u64,
        _timeout: Duration,
    ) -> Result<lh_server::search::FetchedBytes, String> {
        self.calls.lock().unwrap().push(url.to_string());
        Ok(lh_server::search::FetchedBytes {
            status: 200,
            status_text: "OK".into(),
            final_url: url.into(),
            content_type: "application/pdf".into(),
            content_length: Some(self.body.len() as u64),
            body: self.body.clone(),
        })
    }
}

// parity: researcher-pdf.test.ts:86-124 — web_fetch_pdf downloads into the
// per-job temp dir and returns the triage summary; pdf_extract then reads
// the download page-level (scoped relative path); the brief cites (p. 2).
// The stub returns the committed oracle fixture's bytes (read-only).
// First download in a fresh job dir lands at `paper-000000.pdf`
// (search.rs write_pdf_download), which is the path the script threads.
#[tokio::test]
async fn researcher_web_fetch_pdf_then_extract_then_brief() {
    let url = "https://example.com/paper.pdf";
    let brief = format!(
        "## Summary\nForce equals mass times acceleration (p. 2). [Paper]({url})\n\n## Sources\n- Paper ({url})"
    );
    let script = scripted(vec![
        vec![tool_call("w1", "web_fetch_pdf", json!({"url": url}))],
        vec![tool_call(
            "w2",
            "pdf_extract",
            json!({"path": "paper-000000.pdf", "pages": "2"}),
        )],
        vec![text_content(&brief)],
    ]);
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Teaching from the brief now.")],
        vec![("research", vec![script])],
    )
    .await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    app.set_web_fetch(Some(Arc::new(StubFetchBytes {
        body: std::fs::read(fixture("sample-3page.pdf")).unwrap(),
        calls: calls.clone(),
    })));
    seed_chat(&data_dir, "chat_res_pdf", vec![]);
    let job = seed_job(
        &data_dir,
        "research",
        "chat_res_pdf",
        "call-res-pdf",
        json!({"question": "What does the paper say about force?"}),
    );
    let job_id = job.id().to_string();

    let _ = app.list_jobs("chat_res_pdf");
    let done = wait_job_settled(&app, &data_dir, "chat_res_pdf", &job_id).await;
    assert_eq!(done.status(), "done");
    let result = done.result().unwrap().clone();
    assert_eq!(result["brief"], brief);
    assert_eq!(
        result["sources"],
        json!([{"title": "Paper", "url": url}]),
        "the brief's citation becomes the source (runner.ts parse_sources)"
    );
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        [url],
        "exactly one byte download ran (web_fetch_pdf)"
    );
}

// ─── dispatch admission through a real turn ─────────────────────────────────

// parity: jobs.ts:212-221 (pdf admission: missing file fails the CALL, no
// job created) — driven through the public turn API: the teacher's `pdf`
// tool call returns an error tool result and no job exists afterwards.
// (Visual page-range/magic admission is pinned at the dispatch seam in
// jobs.rs unit tests; `visual` is still decl-hidden so a faux turn cannot
// reach it the way the declared `pdf` tool can.)
#[tokio::test]
async fn pdf_dispatch_missing_file_fails_call_and_creates_no_job() {
    let turn = scripted(vec![
        vec![tool_call(
            "call_p1",
            "pdf",
            json!({"path": "/definitely/missing/manual.pdf", "question": "q?"}),
        )],
        vec![text_content("Let me fix that path.")],
    ]);
    let (app, dir, _data_dir) = app_with(vec![turn, text_step("Moving on.")], vec![]).await;
    let mut rx = app.subscribe();
    let chat = app
        .create_chat(false, "Read /definitely/missing/manual.pdf for me".into())
        .await
        .unwrap();

    loop {
        match tokio::time::timeout(Duration::from_secs(30), rx.recv())
            .await
            .expect("turn timed out")
            .unwrap()
        {
            AppEvent::TurnSettled { chat_id, .. } if chat_id == chat => break,
            _ => {}
        }
    }

    let saved: Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join(format!("data/chats/{chat}.json"))).unwrap(),
    )
    .unwrap();
    let messages = saved["messages"].as_array().unwrap();
    let result = messages
        .iter()
        .find(|m| {
            m.get("role").and_then(Value::as_str) == Some("toolResult")
                && m.get("toolCallId").and_then(Value::as_str) == Some("call_p1")
        })
        .expect("the pdf tool result persists");
    assert_eq!(result["isError"], true);
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.starts_with("Cannot open PDF "), "{text}");
    assert!(text.contains("no such file"), "{text}");
    assert!(
        app.list_jobs(&chat).is_empty(),
        "admission failure creates no job"
    );
}
