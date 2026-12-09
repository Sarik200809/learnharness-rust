//! Background jobs: abort delivery, refusal delivery, and crash
//! recovery through the public `App` API with scripted faux runs.
//! Parity: learnharness/tests/jobs.test.ts (wake/abort/recovery) +
//! job-delivery-recovery.test.ts — spec 03 §4. No network, no real keys.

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
    let _ = ChatKind::Teach;
    *record.messages_mut() = messages;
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

fn delivered(job: &JobRecord) -> bool {
    job.delivery()
        .is_some_and(|d| d.status == lh_core::jobs::DeliveryStatus::Delivered)
}

// parity: learnharness/tests/jobs.test.ts abort law — the record flips
// to error "Aborted by learner" BEFORE the kill fires, the abort steer
// is queued pending, and the wake turn delivers it; JobsChanged is
// emitted post-write by the server wrappers (spec 03 §4.7).
#[tokio::test]
async fn abort_job_flips_record_emits_jobs_changed_and_delivers_abort_steer() {
    let (app, _dir, data_dir) =
        app_with(vec![text_step("Noted — continuing without it.")], vec![]).await;
    seed_chat(&data_dir, "chat_abort", vec![]);
    let job = seed_job(
        &data_dir,
        "research",
        "chat_abort",
        "call_a1",
        json!({"question": "What is 2+2?"}),
    );
    let job_id = job.id().to_string();
    let mut rx = app.subscribe();

    assert_eq!(app.abort_job(&job_id), jobs::AbortJobOutcome::Done);
    // The store flip landed synchronously, before any delivery.
    let flipped = get_job(&data_dir, &job_id).unwrap();
    assert_eq!(flipped.status(), "error");
    assert_eq!(flipped.error(), Some("Aborted by learner"));
    assert_eq!(flipped.activity(), "aborted");
    assert_eq!(
        flipped.delivery(),
        Some(lh_core::jobs::Delivery {
            kind: lh_core::jobs::DeliveryKind::Abort,
            status: lh_core::jobs::DeliveryStatus::Pending,
        })
    );
    // A second abort refuses (completed computation cannot abort).
    assert_eq!(app.abort_job(&job_id), jobs::AbortJobOutcome::NotRunning);
    assert_eq!(
        app.abort_job("job_missing"),
        jobs::AbortJobOutcome::NotFound
    );

    // JobsChanged observed for the wrapper writes.
    let mut saw_jobs_changed = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline && !saw_jobs_changed {
        match tokio::time::timeout(Duration::from_millis(500), rx.recv()).await {
            Ok(Ok(AppEvent::JobsChanged { chat_id })) if chat_id == "chat_abort" => {
                saw_jobs_changed = true;
            }
            Ok(Ok(_)) => {}
            _ => break,
        }
    }
    assert!(saw_jobs_changed, "JobsChanged emitted after wrapper writes");

    // The idle wake delivers the abort steer into the record and the
    // job's delivery flips to delivered (worker outcome untouched).
    let steer_id = format!("steer_{job_id}");
    let app2 = app.clone();
    let data2 = data_dir.clone();
    let closure_steer_id = steer_id.clone();
    let closure_job_id = job_id.clone();
    wait_until("abort steer delivered", move || {
        let chat_steer = chat_messages(&app2, "chat_abort")
            .iter()
            .any(|m| m.get("id").and_then(Value::as_str) == Some(closure_steer_id.as_str()));
        let job_done = get_job(&data2, &closure_job_id).is_some_and(|j| delivered(&j));
        chat_steer && job_done
    })
    .await;
    let msgs = chat_messages(&app, "chat_abort");
    let steer = msgs
        .iter()
        .find(|m| m.get("id").and_then(Value::as_str) == Some(steer_id.as_str()))
        .expect("abort steer in record");
    assert_eq!(steer["customType"], "subagent-abort");
    assert_eq!(steer["details"]["aborted"], true);
    let job = get_job(&data_dir, &job_id).unwrap();
    assert_eq!(
        job.status(),
        "error",
        "delivery ack never rewrites the outcome"
    );
    assert_eq!(job.error(), Some("Aborted by learner"));
}

// parity: learnharness/src/agent/subagents/runner.ts:247-253 — an
// empty BYOK chain refuses through the honest failure shape: the job
// error carries the models-not-configured envelope and the failure
// steer still delivers to the teacher.
#[tokio::test]
async fn unconfigured_job_refuses_with_failure_steer_delivered() {
    // No turn-job faux queue scripts and no settings models: the job
    // engine resolution refuses; the turn faux queue only serves the
    // wake turn that consumes the failure steer.
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Understood — moving on without research.")],
        vec![],
    )
    .await;
    seed_chat(&data_dir, "chat_refuse", vec![]);
    let job = seed_job(
        &data_dir,
        "research",
        "chat_refuse",
        "call_r1",
        json!({"question": "What is 2+2?"}),
    );
    let job_id = job.id().to_string();
    // list_jobs drives the lazy recovery sweep: the orphan respawns,
    // resolves no engine, and refuses.
    let _ = app.list_jobs("chat_refuse");
    let app2 = app.clone();
    let data2 = data_dir.clone();
    let closure_job_id = job_id.clone();
    wait_until("refusal failure steer delivered", move || {
        let j = get_job(&data2, &closure_job_id);
        let steer_in = chat_messages(&app2, "chat_refuse").iter().any(|m| {
            m.get("id").and_then(Value::as_str) == Some(format!("steer_{closure_job_id}").as_str())
        });
        j.is_some_and(|j| j.status() == "error" && delivered(&j)) && steer_in
    })
    .await;
    let job = get_job(&data_dir, &job_id).unwrap();
    assert_eq!(
        job.error(),
        Some("No model configured — set up your models first (missing: cheap)")
    );
    let steer = chat_messages(&app, "chat_refuse")
        .into_iter()
        .find(|m| m.get("id").and_then(Value::as_str) == Some(format!("steer_{job_id}").as_str()))
        .expect("failure steer in record");
    assert!(steer["content"]
        .as_str()
        .unwrap()
        .starts_with("Research failed: No model configured"));
    assert_eq!(steer["details"]["kind"], "research");
}

// parity: jobs.ts recoverStaleJobs (779-815) + restorePendingDeliveries
// (711-731): an orphaned running job (no live registration) respawns
// through the job faux queue; a terminal job with pending delivery is
// restored and delivered — both via the lazy /api/jobs sweep.
#[tokio::test]
async fn recovery_respawns_orphan_and_restores_pending_delivery() {
    let (app, _dir, data_dir) = app_with(
        vec![
            text_step("Picked up both results."),
            text_step("Picked up both results."),
        ],
        vec![(
            "research",
            vec![text_step(
                "The capital is Paris. [Paris](https://example.test/paris)",
            )],
        )],
    )
    .await;
    seed_chat(
        &data_dir,
        "chat_rec",
        vec![json!({"id": "m1", "role": "user", "content": "hi", "timestamp": 1})],
    );
    // Orphan: running, no result, no live registration.
    let orphan = seed_job(
        &data_dir,
        "research",
        "chat_rec",
        "call_o1",
        json!({"question": "Capital of France?"}),
    );
    let orphan_id = orphan.id().to_string();
    // Terminal with a pending result delivery.
    let done = seed_job(
        &data_dir,
        "research",
        "chat_rec",
        "call_d1",
        json!({"question": "Capital of Italy?"}),
    );
    let done_id = done.id().to_string();
    {
        let store = lh_store::JobStore::new(&data_dir);
        let mut patch = serde_json::Map::new();
        patch.insert("status".into(), json!("done"));
        patch.insert("activity".into(), json!("finished"));
        patch.insert(
            "result".into(),
            json!({"brief": "Rome.", "sources": [{"title": "Rome", "url": "https://example.test/rome"}]}),
        );
        patch.insert(
            "delivery".into(),
            json!({"kind": "result", "status": "pending"}),
        );
        store.update_job(&done_id, &patch).unwrap();
    }

    let _ = app.list_jobs("chat_rec");

    let app2 = app.clone();
    let data2 = data_dir.clone();
    let orphan_steer = format!("steer_{orphan_id}");
    let done_steer = format!("steer_{done_id}");
    let closure_orphan_id = orphan_id.clone();
    let closure_done_id = done_id.clone();
    let closure_orphan_steer = orphan_steer.clone();
    let closure_done_steer = done_steer.clone();
    wait_until("both deliveries delivered", move || {
        let msgs = chat_messages(&app2, "chat_rec");
        let has = |id: &str| {
            msgs.iter()
                .any(|m| m.get("id").and_then(Value::as_str) == Some(id))
        };
        get_job(&data2, &closure_orphan_id).is_some_and(|j| delivered(&j))
            && get_job(&data2, &closure_done_id).is_some_and(|j| delivered(&j))
            && has(&closure_orphan_steer)
            && has(&closure_done_steer)
    })
    .await;
    let orphan = get_job(&data_dir, &orphan_id).unwrap();
    assert_eq!(orphan.status(), "done");
    assert_eq!(
        orphan
            .result()
            .map(|r| r["brief"].as_str().unwrap_or_default().to_string()),
        Some("The capital is Paris. [Paris](https://example.test/paris)".to_string())
    );
    assert_eq!(
        orphan.result().map(|r| r["sources"].clone()),
        Some(json!([{"title": "Paris", "url": "https://example.test/paris"}]))
    );
}

// The public list_jobs wrapper returns every job for the chat (the
// store's newest-first order is pinned in lh-store tests; the
// wrapper's recovery sweep rewrites activity before returning, so
// cross-record order is not asserted here).
#[tokio::test]
async fn list_jobs_returns_all_jobs_for_chat() {
    let (app, _dir, data_dir) = app_with(vec![], vec![]).await;
    seed_chat(&data_dir, "chat_list", vec![]);
    let a = seed_job(
        &data_dir,
        "research",
        "chat_list",
        "call_1",
        json!({"question": "a"}),
    );
    let b = seed_job(
        &data_dir,
        "demo",
        "chat_list",
        "call_2",
        json!({"title": "T", "brief": "b"}),
    );
    let jobs = app.list_jobs("chat_list");
    assert_eq!(jobs.len(), 2);
    let ids: Vec<&str> = jobs.iter().map(|j| j.id()).collect();
    assert!(ids.contains(&a.id()) && ids.contains(&b.id()));
    // Both are orphans: the sweep respawns them (no engine -> refused
    // asynchronously), so only assert the pre-sweep order above; the
    // activity feed must not surface refusing/terminal jobs forever.
    let app2 = app.clone();
    let data2 = data_dir.clone();
    wait_until("orphans refused", move || {
        app2.list_jobs("chat_list")
            .iter()
            .all(|j| j.status() == "error")
            && get_job(&data2, "job_missing").is_none()
    })
    .await;
}

// ─── D3: the researcher with real web_search/web_fetch ──────────────────────
// parity: learnharness/tests/jobs.test.ts:529-784 (research dispatch,
// runner completion, keyless fetch-only) + :935-944 (tool set) — spec 03 §4.
// No network: search/fetch are injected stubs; the model is scripted faux.

struct StubSearch {
    result: Result<Vec<SearchHit>, String>,
    calls: Arc<Mutex<Vec<(String, u32)>>>,
}

#[async_trait::async_trait]
impl SearchProvider for StubSearch {
    fn id(&self) -> &str {
        "tavily"
    }
    async fn search(&self, query: &str, count: u32) -> Result<Vec<SearchHit>, String> {
        self.calls.lock().unwrap().push((query.to_string(), count));
        self.result.clone()
    }
}

struct StubFetch {
    pages: HashMap<String, FetchedPage>,
    calls: Arc<Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl WebFetch for StubFetch {
    async fn get(&self, url: &str, _accept: &str) -> Result<FetchedPage, String> {
        self.calls.lock().unwrap().push(url.to_string());
        self.pages
            .get(url)
            .cloned()
            .ok_or_else(|| format!("no stub page for {url}"))
    }
}

fn fetched_page(status: u16, content_type: &str, body: &str, final_url: &str) -> FetchedPage {
    FetchedPage {
        status,
        status_text: "OK".into(),
        final_url: final_url.to_string(),
        content_type: content_type.into(),
        content_length: None,
        body: body.into(),
    }
}

fn html_fixture(title: &str, sentence: &str) -> String {
    format!(
        "<!DOCTYPE html><html><head><title>{title}</title></head><body><nav>chrome</nav><article><h1>{title}</h1><p>{sentence} {sentence} {sentence}</p></article><footer>chrome</footer></body></html>"
    )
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

async fn wait_job_settled(
    app: &App,
    data_dir: &Path,
    chat_id: &str,
    job_id: &str,
) -> JobRecord {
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

// parity: jobs.test.ts:625-659 — scripted web_search + 2× web_fetch →
// brief; sources parsed from the brief (deduped); steer carries it.
#[tokio::test]
async fn research_runs_web_tools_and_delivers_sourced_brief() {
    let brief = "## Summary\nsigma.js v3 is current.\n\n## Findings\n1. **v3 is the latest major.** [sigma.js docs](https://www.sigmajs.org/docs) [guide](https://example.com/guide) [again](https://www.sigmajs.org/docs)\n\n## Sources\n- sigma.js docs (https://www.sigmajs.org/docs)";
    let script = scripted(vec![
        vec![tool_call("ws1", "web_search", json!({"query": "sigma.js latest version"}))],
        vec![
            tool_call("wf1", "web_fetch", json!({"url": "https://www.sigmajs.org/docs"})),
            tool_call("wf2", "web_fetch", json!({"url": "https://example.com/guide"})),
        ],
        vec![text_content(brief)],
    ]);
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Teaching from the brief now.")],
        vec![("research", vec![script])],
    )
    .await;
    seed_chat(&data_dir, "chat_d3", vec![]);
    let job = seed_job(
        &data_dir,
        "research",
        "chat_d3",
        "call_d3",
        json!({"question": "which sigma version?"}),
    );
    let job_id = job.id().to_string();

    let search_calls = Arc::new(Mutex::new(Vec::new()));
    app.set_search_provider(Some(Arc::new(StubSearch {
        result: Ok(vec![SearchHit {
            title: "sigma.js".into(),
            url: "https://www.sigmajs.org/".into(),
            snippet: "v3 released".into(),
        }]),
        calls: search_calls.clone(),
    })));
    let fetch_calls = Arc::new(Mutex::new(Vec::new()));
    let sentence = "Offline synthetic page content written long enough to pass the two hundred character usefulness floor of the extractor so the markdown conversion succeeds deterministically in tests without any network access at all.";
    app.set_web_fetch(Some(Arc::new(StubFetch {
        pages: HashMap::from([
            (
                "https://www.sigmajs.org/docs".to_string(),
                fetched_page(200, "text/html", &html_fixture("Sigma docs", sentence), ""),
            ),
            (
                "https://example.com/guide".to_string(),
                fetched_page(200, "text/html", &html_fixture("Guide", sentence), ""),
            ),
        ]),
        calls: fetch_calls.clone(),
    })));

    let _ = app.list_jobs("chat_d3");
    let done = wait_job_settled(&app, &data_dir, "chat_d3", &job_id).await;
    assert_eq!(done.status(), "done");
    assert_eq!(done.activity(), "finished");
    let result = done.result().unwrap().clone();
    assert_eq!(result["brief"], brief);
    assert_eq!(
        result["sources"],
        json!([
            {"title": "sigma.js docs", "url": "https://www.sigmajs.org/docs"},
            {"title": "guide", "url": "https://example.com/guide"},
        ]),
        "brief links win, deduped (runner.ts:588-606)"
    );
    assert_eq!(
        search_calls.lock().unwrap().as_slice(),
        [("sigma.js latest version".to_string(), 5)],
        "the injected stub saw the scripted query at the default count (jobs.test.ts:583)"
    );
    let fetched = fetch_calls.lock().unwrap().clone();
    assert!(
        fetched.iter().any(|u| u == "https://www.sigmajs.org/docs")
            && fetched.iter().any(|u| u == "https://example.com/guide"),
        "both fetches ran: {fetched:?}"
    );
    let steer = chat_messages(&app, "chat_d3")
        .into_iter()
        .find(|m| m.get("customType").and_then(Value::as_str) == Some("subagent-steer"))
        .expect("delivery steer inserted on the wake turn");
    assert!(steer["content"].as_str().unwrap().contains("sigma.js v3 is current"));
}

// parity: jobs.test.ts:687-721 — keyless: search honestly unavailable
// (tool string), web_fetch still carries the run to a sourced brief.
#[tokio::test]
async fn research_keyless_search_unavailable_fetch_still_works() {
    let url = "https://example.com/supplied-source";
    let brief = format!("## Summary\nVerified supplied source. [Source]({url})\n\n## Sources\n- Source ({url})");
    let script = scripted(vec![
        vec![tool_call("ws1", "web_search", json!({"query": "anything"}))],
        vec![tool_call("wf1", "web_fetch", json!({"url": url}))],
        vec![text_content(&brief)],
    ]);
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Noted.")],
        vec![("research", vec![script])],
    )
    .await;
    seed_chat(&data_dir, "chat_keyless", vec![]);
    let job = seed_job(
        &data_dir,
        "research",
        "chat_keyless",
        "call_k1",
        json!({"question": format!("Verify {url}")}),
    );
    let job_id = job.id().to_string();
    app.set_search_provider(None); // explicit keyless pin
    app.set_web_fetch(Some(Arc::new(StubFetch {
        pages: HashMap::from([(
            url.to_string(),
            fetched_page(200, "text/plain", "Synthetic verified source content", ""),
        )]),
        calls: Arc::new(Mutex::new(Vec::new())),
    })));

    let _ = app.list_jobs("chat_keyless");
    let done = wait_job_settled(&app, &data_dir, "chat_keyless", &job_id).await;
    assert_eq!(done.status(), "done");
    let result = done.result().unwrap().clone();
    assert_eq!(result["brief"], brief);
    assert_eq!(
        result["sources"],
        json!([{"title": "Source", "url": url}]),
        "jobs.test.ts:718 sources carry the fetched URL"
    );
}

// parity: web.ts:154-158 — a provider failure is a tool string; the
// researcher loop continues to its brief (no crash, job done).
#[tokio::test]
async fn research_search_failure_is_surfaced_and_loop_continues() {
    let brief = "## Summary\nCame from fetch alone. [Page](https://example.com/p)";
    let script = scripted(vec![
        vec![tool_call("ws1", "web_search", json!({"query": "q"}))],
        vec![text_content(brief)],
    ]);
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Noted.")],
        vec![("research", vec![script])],
    )
    .await;
    seed_chat(&data_dir, "chat_fail", vec![]);
    let job = seed_job(
        &data_dir,
        "research",
        "chat_fail",
        "call_f1",
        json!({"question": "q?"}),
    );
    let job_id = job.id().to_string();
    let calls = Arc::new(Mutex::new(Vec::new()));
    app.set_search_provider(Some(Arc::new(StubSearch {
        result: Err("Tavily search API 401: bad key".into()),
        calls: calls.clone(),
    })));

    let _ = app.list_jobs("chat_fail");
    let done = wait_job_settled(&app, &data_dir, "chat_fail", &job_id).await;
    assert_eq!(done.status(), "done");
    assert_eq!(calls.lock().unwrap().len(), 1, "the failing search ran once");
    assert_eq!(done.result().unwrap()["brief"], brief);
}

// parity: runner.ts:353-357 — blank question refuses BEFORE any model
// call: the job faux queue is untouched, the failure shape lands, and
// the failure steer is delivered.
#[tokio::test]
async fn research_blank_question_refuses_without_model_call() {
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Understood — moving on.")],
        vec![("research", vec![text_step("SHOULD NOT RUN")])],
    )
    .await;
    let queue = app.config().job_faux_scripts.clone().expect("queue");
    seed_chat(&data_dir, "chat_blank", vec![]);
    let job = seed_job(
        &data_dir,
        "research",
        "chat_blank",
        "call_b1",
        json!({"question": "   "}),
    );
    let job_id = job.id().to_string();

    let _ = app.list_jobs("chat_blank");
    let done = wait_job_settled(&app, &data_dir, "chat_blank", &job_id).await;
    assert_eq!(done.status(), "error");
    assert_eq!(done.error(), Some("research question unavailable"));
    assert_eq!(
        done.result().unwrap().clone(),
        json!({"brief": "Research failed: the research question is unavailable.", "sources": []})
    );
    assert_eq!(
        queue.lock().unwrap()["research"].len(),
        1,
        "no model call happened — the scripted queue is untouched"
    );
    let steer = chat_messages(&app, "chat_blank")
        .into_iter()
        .find(|m| m.get("id").and_then(Value::as_str) == Some(format!("steer_{job_id}").as_str()))
        .expect("failure steer delivered");
    assert!(steer["content"]
        .as_str()
        .unwrap()
        .contains("Research failed: the research question is unavailable."));
    assert!(steer["content"].as_str().unwrap().contains("flag the uncertainty"));
}

// parity: runner.ts:605 — sources cap at 10 even when the brief cites
// more (and duplicates collapse).
#[tokio::test]
async fn research_brief_sources_capped_at_ten() {
    let mut brief = String::from("## Summary\nMany. ");
    for n in 0..12 {
        brief.push_str(&format!("[t{n}](https://x.test/{n}) "));
    }
    brief.push_str("[dup](https://x.test/0)");
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Noted.")],
        vec![("research", vec![text_step(&brief)])],
    )
    .await;
    seed_chat(&data_dir, "chat_cap", vec![]);
    let job = seed_job(
        &data_dir,
        "research",
        "chat_cap",
        "call_c1",
        json!({"question": "q?"}),
    );
    let job_id = job.id().to_string();
    app.set_search_provider(None);

    let _ = app.list_jobs("chat_cap");
    let done = wait_job_settled(&app, &data_dir, "chat_cap", &job_id).await;
    assert_eq!(done.status(), "done");
    let sources = done.result().unwrap()["sources"].as_array().unwrap().clone();
    assert_eq!(sources.len(), 10);
    assert_eq!(sources[0]["url"], "https://x.test/0");
    assert_eq!(sources[9]["url"], "https://x.test/9");
}
