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
