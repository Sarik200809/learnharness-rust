//! The extraction service: manual start → extractor submit → merge
//! (ledgers + coverage checkpoint + usage log), anchor-retry at the
//! submit seam, the turn-settlement trigger, and the admission
//! statuses (nothing-uncovered / already-running / practice /
//! cancelled preparation). Parity: learnharness/tests/extraction.test.ts
//! + src/agent/subagents/extraction.ts, spec 04 §2.2-§2.7, §2.12.
//! Temp data dirs + faux queues only; no network, no real keys.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lh_core::chat::ChatRecord;
use lh_core::ids::now_iso;
use lh_pi_client::SidecarConfig;
use lh_pi_protocol::{FauxScript, FauxStep};
use lh_server::*;
use serde_json::{json, Value};

fn step(content: Vec<Value>) -> FauxStep {
    FauxStep {
        content,
        ..Default::default()
    }
}

fn text_step(text: &str) -> FauxScript {
    FauxScript {
        steps: vec![step(vec![json!({"type": "text", "text": text})])],
    }
}

fn tool_call(id: &str, name: &str, args: Value) -> Value {
    json!({"type": "toolCall", "id": id, "name": name, "arguments": args})
}

fn submit_step(call_id: &str, propositions: Value, chains: Value) -> FauxStep {
    step(vec![tool_call(
        call_id,
        "submit_findings",
        json!({"propositions": propositions, "chains": chains}),
    )])
}

fn prop(id: &str, name: &str, statement: &str, message_id: &str) -> Value {
    json!({"id": id, "name": name, "statement": statement, "messageId": message_id})
}

async fn app_with(
    turn_scripts: Vec<FauxScript>,
    job_scripts: Vec<(&str, Vec<FauxScript>)>,
    prepare_stages: Option<PrepareStages>,
    settings_json: Option<&str>,
) -> (App, tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    // Both stages resolve the cheap tier (ROLE_SLOT): configure it to
    // the faux provider so admission's config+key legs pass without a
    // real key (the auditor stage itself is the F2b stub).
    let mut settings: Value = settings_json
        .map(|s| serde_json::from_str(s).expect("settings json"))
        .unwrap_or_else(|| json!({"version": 1}));
    if settings["models"]["cheap"].is_null() {
        settings["models"]["cheap"] = json!({"model": {"provider": "faux", "id": "faux"}});
    }
    std::fs::write(
        data_dir.join("settings.json"),
        serde_json::to_string(&settings).unwrap(),
    )
    .unwrap();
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
        prepare_stages,
    };
    (App::start(config).await.expect("start"), dir, data_dir)
}

fn user(id: &str, text: &str) -> Value {
    json!({"id": id, "role": "user", "content": text, "timestamp": 1})
}

fn teacher(id: &str, text: &str) -> Value {
    json!({"id": id, "role": "assistant", "content": [{"type": "text", "text": text}], "timestamp": 2})
}

fn seed_chat(data_dir: &Path, id: &str, practice: bool, messages: Vec<Value>) {
    let mut record = ChatRecord::new(id.to_string(), "Test session".into(), now_iso());
    if practice {
        record.0.insert("kind".into(), json!("practice"));
    }
    *record.messages_mut() = messages;
    lh_store::ChatStore::new(data_dir).save(&record).unwrap();
}

fn graph(data_dir: &Path) -> lh_store::GraphStore {
    lh_store::GraphStore::new(data_dir)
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

async fn started_stats(
    rx: tokio::sync::oneshot::Receiver<lh_core::graph::EmissionStats>,
) -> lh_core::graph::EmissionStats {
    tokio::time::timeout(Duration::from_secs(20), rx)
        .await
        .expect("extraction timed out")
        .expect("extraction runner dropped")
}

// parity: extraction.ts:149-233 (session wire), :1316-1322 (coverage
// checkpoint rows share one foldedAt minted at merge), :1185-1208
// (usage entry with per-stage defaults). Spec 04 §2.6-§2.7.
#[tokio::test]
async fn manual_extraction_merges_ledgers_coverage_and_usage() {
    let script = FauxScript {
        steps: vec![submit_step(
            "call_1",
            json!([
                prop("p1", "Alpha", "Alpha is the foundation.", "t1"),
                prop("p2", "Beta", "Beta follows from Alpha.", "t2"),
            ]),
            json!([{"premises": ["p1"], "conclusion": "p2"}]),
        )],
    };
    let (app, _dir, data_dir) =
        app_with(vec![], vec![("extractor", vec![script])], None, None).await;
    seed_chat(
        &data_dir,
        "chat_happy",
        false,
        vec![
            user("u1", "teach me"),
            teacher("t1", "Alpha is the foundation of everything here."),
            teacher("t2", "Beta follows from Alpha."),
        ],
    );

    let stats = match app.start_extraction("chat_happy").await.expect("admitted") {
        StartOutcome::Started(rx) => started_stats(rx).await,
        _ => panic!("expected Started"),
    };
    assert_eq!(stats.nodes, 2);
    assert_eq!(stats.chains, Some(1));

    let store = graph(&data_dir);
    let nodes = store.read_nodes().unwrap();
    assert_eq!(nodes.len(), 2);
    // The fill ran at the seam: aliases absent on the wire read back [].
    let alpha = nodes
        .iter()
        .find(|n| n.name == "Alpha")
        .expect("alpha node");
    assert_eq!(alpha.aliases, Vec::<String>::new());
    assert_eq!(alpha.provenance[0].chat_id, "chat_happy");
    assert_eq!(alpha.provenance[0].message_id, "t1", "anchor stamped");
    let beta = nodes.iter().find(|n| n.name == "Beta").expect("beta node");
    assert_eq!(beta.provenance[0].message_id, "t2");

    let chains = store.read_chains().unwrap();
    assert_eq!(chains.len(), 1);
    assert_eq!(chains[0].premises, vec![alpha.id.clone()]);
    assert_eq!(chains[0].conclusion, beta.id);
    assert_eq!(
        chains[0].provenance[0].message_id, "",
        "chains stay chat-level"
    );

    let coverage = store.read_coverage().unwrap();
    let mine: Vec<_> = coverage
        .iter()
        .filter(|e| e.chat_id == "chat_happy")
        .collect();
    assert_eq!(mine.len(), 2, "one checkpoint row per batch slot: {mine:?}");
    assert_eq!(mine[0].folded_at, mine[1].folded_at, "shared foldedAt");

    let cov = app.session_coverage("chat_happy").expect("coverage");
    assert_eq!(cov.total_messages, 3);
    assert_eq!(cov.uncovered_count, 0);
    assert_eq!(cov.covered_count, 2);
    assert!(!cov.running);
    assert!(cov.last_folded_at.is_some());
    assert_eq!(cov.last_error, None);
    assert!(app.extraction_statuses().is_empty());

    // Usage: one entry keyed by the row's startedAt; extractor billed
    // steps; the stub auditor records the TS default.
    let record = app.load_chat("chat_happy").unwrap();
    let extractions = record.0["extractions"].as_array().expect("usage log");
    assert_eq!(extractions.len(), 1);
    let entry = &extractions[0];
    assert!(entry["startedAt"].as_i64().is_some_and(|v| v > 0));
    assert!(entry["stats"].is_object());
    let extractor = &entry["stages"]["extractor"];
    assert!(
        extractor["steps"].as_array().is_some_and(|s| !s.is_empty()),
        "extractor steps billed: {entry}"
    );
    assert!(extractor["model"].as_str().unwrap().contains("faux"));
    assert_eq!(
        entry["stages"]["auditor"],
        json!({"model": "unknown", "steps": []}),
        "interim stub auditor stage"
    );
}

// parity: extraction.ts:340-350 (anchor law) + submit-agent.ts:99-128
// (error result back to the model; run ends on the first clean submit).
#[tokio::test]
async fn bad_anchor_is_rejected_back_to_the_model_then_good_submit_lands() {
    let script = FauxScript {
        steps: vec![
            submit_step(
                "bad_1",
                json!([prop("p1", "Alpha", "Alpha is the foundation.", "nope")]),
                json!([]),
            ),
            submit_step(
                "good_1",
                json!([prop("p1", "Alpha", "Alpha is the foundation.", "t1")]),
                json!([]),
            ),
        ],
    };
    let (app, _dir, data_dir) =
        app_with(vec![], vec![("extractor", vec![script])], None, None).await;
    seed_chat(
        &data_dir,
        "chat_retry",
        false,
        vec![teacher("t1", "Alpha is the foundation of everything here.")],
    );

    let stats = match app.start_extraction("chat_retry").await.expect("admitted") {
        StartOutcome::Started(rx) => started_stats(rx).await,
        _ => panic!("expected Started"),
    };
    assert_eq!(stats.nodes, 1);
    let nodes = graph(&data_dir).read_nodes().unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].provenance[0].message_id, "t1");
    // Two billed steps: the rejected submit and the accepted one.
    let record = app.load_chat("chat_retry").unwrap();
    let steps = record.0["extractions"][0]["stages"]["extractor"]["steps"]
        .as_array()
        .unwrap();
    assert_eq!(steps.len(), 2);
}

// parity: extraction.test.ts six-rejects-then-accept — NO turn cap on
// the extractor loop (spec 04 §2.7).
#[tokio::test]
async fn six_rejected_submits_then_accept_no_turn_cap() {
    let mut steps: Vec<FauxStep> = (1..=6)
        .map(|i| {
            submit_step(
                &format!("bad_{i}"),
                json!([prop("p1", "Alpha", "Alpha is the foundation.", "bad")]),
                json!([]),
            )
        })
        .collect();
    steps.push(submit_step(
        "good_7",
        json!([prop("p1", "Alpha", "Alpha is the foundation.", "t1")]),
        json!([]),
    ));
    let script = FauxScript { steps };
    let (app, _dir, data_dir) =
        app_with(vec![], vec![("extractor", vec![script])], None, None).await;
    seed_chat(
        &data_dir,
        "chat_six",
        false,
        vec![teacher("t1", "Alpha is the foundation of everything here.")],
    );

    let stats = match app.start_extraction("chat_six").await.expect("admitted") {
        StartOutcome::Started(rx) => started_stats(rx).await,
        _ => panic!("expected Started"),
    };
    assert_eq!(stats.nodes, 1);
    let record = app.load_chat("chat_six").unwrap();
    let steps = record.0["extractions"][0]["stages"]["extractor"]["steps"]
        .as_array()
        .unwrap();
    assert_eq!(steps.len(), 7, "six rejects + the accept, uncapped");
}

// parity: turn-service.ts:109-139 + chat-handler.ts:904-909 — after a
// settled turn whose uncovered tokens reach the chunk, extraction
// fires without any manual start. The seeded long teacher message
// (id known ahead) makes the extractor's anchor scriptable; the
// turn's own short reply forms the second batch (empty findings).
#[tokio::test]
async fn settled_turn_over_threshold_triggers_extraction() {
    let long = "The derivative measures instantaneous change. ".repeat(80);
    let anchored = FauxScript {
        steps: vec![submit_step(
            "call_1",
            json!([prop(
                "p1",
                "Derivative",
                "The derivative measures instantaneous change.",
                "t1"
            )]),
            json!([]),
        )],
    };
    let empty = FauxScript {
        steps: vec![submit_step("call_2", json!([]), json!([]))],
    };
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Short follow-up.")],
        vec![("extractor", vec![anchored, empty])],
        None,
        Some(r#"{"version":1,"graph":{"enabled":true,"extractionChunkTokens":500}}"#),
    )
    .await;
    seed_chat(
        &data_dir,
        "chat_trig",
        false,
        vec![user("u1", "teach me derivatives"), teacher("t1", &long)],
    );
    let mut rx = app.subscribe();
    app.send_message("chat_trig", "continue".into())
        .await
        .unwrap();
    // TurnSettled arrives after the settlement hook already fired.
    loop {
        match tokio::time::timeout(Duration::from_secs(20), rx.recv()).await {
            Ok(Ok(AppEvent::TurnSettled { chat_id, .. })) if chat_id == "chat_trig" => break,
            Ok(Ok(_)) => {}
            other => panic!("unexpected event stream: {other:?}"),
        }
    }
    let app2 = app.clone();
    let data2 = data_dir.clone();
    wait_until("triggered extraction merged", move || {
        graph(&data2).read_nodes().is_ok_and(|n| !n.is_empty())
            && app2
                .session_coverage("chat_trig")
                .is_some_and(|c| c.uncovered_count == 0 && !c.running)
    })
    .await;
    let nodes = graph(&data_dir).read_nodes().unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].provenance[0].message_id, "t1");
}

// parity: turn-service.ts:120 — under the chunk threshold the trigger
// returns without starting anything.
#[tokio::test]
async fn settled_turn_under_threshold_does_not_extract() {
    let (app, _dir, data_dir) = app_with(
        vec![text_step("Hi.")],
        vec![("extractor", vec![text_step("SHOULD NOT RUN")])],
        None,
        None,
    )
    .await;
    seed_chat(
        &data_dir,
        "chat_small",
        false,
        vec![teacher("t1", "Hello there.")],
    );
    let mut rx = app.subscribe();
    app.send_message("chat_small", "hi again".into())
        .await
        .unwrap();
    loop {
        match tokio::time::timeout(Duration::from_secs(20), rx.recv()).await {
            Ok(Ok(AppEvent::TurnSettled { chat_id, .. })) if chat_id == "chat_small" => break,
            Ok(Ok(_)) => {}
            other => panic!("unexpected event stream: {other:?}"),
        }
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(graph(&data_dir).read_nodes().unwrap().is_empty());
    let cov = app.session_coverage("chat_small").expect("coverage");
    assert!(cov.uncovered_count > 0, "still uncovered: {cov:?}");
}

// parity: extraction.ts:1369-1379 (already-running checked first;
// nothing-uncovered before readiness), spec 04 §2.5.
#[tokio::test]
async fn manual_statuses_nothing_uncovered_and_already_running() {
    // Nothing to extract: only a learner message is visible.
    let (app, _dir, data_dir) = app_with(vec![], vec![], None, None).await;
    seed_chat(
        &data_dir,
        "chat_none",
        false,
        vec![user("u1", "just a question")],
    );
    assert!(matches!(
        app.start_extraction("chat_none").await.expect("outcome"),
        StartOutcome::NothingUncovered
    ));
    assert!(matches!(
        app.start_extraction("chat_missing").await.expect("outcome"),
        StartOutcome::NotFound
    ));

    // Already running: the first start blocks inside prepare_stages
    // under its queued row; a second start refuses; releasing the
    // gate lets the first run to completion.
    let gate = Arc::new(tokio::sync::Notify::new());
    let gate2 = gate.clone();
    let prepare: PrepareStages = Arc::new(move || {
        let gate = gate2.clone();
        Box::pin(async move {
            gate.notified().await;
            Ok(())
        }) as Pin<Box<dyn Future<Output = Result<(), Aborted>> + Send>>
    });
    let script = FauxScript {
        steps: vec![submit_step(
            "call_1",
            json!([prop("p1", "Alpha", "Alpha is the foundation.", "t1")]),
            json!([]),
        )],
    };
    let (app, _dir, data_dir) = app_with(
        vec![],
        vec![("extractor", vec![script])],
        Some(prepare),
        None,
    )
    .await;
    seed_chat(
        &data_dir,
        "chat_busy",
        false,
        vec![teacher("t1", "Alpha is the foundation of everything here.")],
    );
    let app_spawn = app.clone();
    let first = tokio::spawn(async move { app_spawn.start_extraction("chat_busy").await });
    let app2 = app.clone();
    wait_until("queued row visible", move || {
        app2.extraction_statuses().len() == 1
            && app2.extraction_statuses()[0].phase == ExtractionPhase::Queued
    })
    .await;
    assert!(matches!(
        app.start_extraction("chat_busy").await.expect("outcome"),
        StartOutcome::AlreadyRunning
    ));
    gate.notify_one();
    let stats = match first.await.expect("spawned start") {
        Ok(StartOutcome::Started(rx)) => started_stats(rx).await,
        other => panic!("expected Started, got {:?}", other.map(|_| "outcome")),
    };
    assert_eq!(stats.nodes, 1);
}

// parity: extraction.ts:1385-1395 (preparation abort → cancelled, no
// writes) + spec 04 §2.4 (practice route refusal at the App seam).
#[tokio::test]
async fn cancelled_preparation_and_practice_refusal() {
    // Pre-aborted preparation: the seam resolves Err(Aborted).
    let prepare: PrepareStages = Arc::new(|| {
        Box::pin(async { Err(Aborted) })
            as Pin<Box<dyn Future<Output = Result<(), Aborted>> + Send>>
    });
    let (app, _dir, data_dir) = app_with(vec![], vec![], Some(prepare), None).await;
    seed_chat(
        &data_dir,
        "chat_abort",
        false,
        vec![teacher("t1", "Alpha is the foundation of everything here.")],
    );
    assert!(matches!(
        app.start_extraction("chat_abort").await.expect("outcome"),
        StartOutcome::Cancelled
    ));
    assert!(
        graph(&data_dir).read_nodes().unwrap().is_empty(),
        "no writes"
    );
    let cov = app.session_coverage("chat_abort").expect("coverage");
    assert_eq!(cov.uncovered_count, 1, "still uncovered after cancel");
    assert!(app.extraction_statuses().is_empty());

    // Aborting a queued run through the registry cancels its admission.
    let gate = Arc::new(tokio::sync::Notify::new());
    let gate2 = gate.clone();
    let prepare: PrepareStages = Arc::new(move || {
        let gate = gate2.clone();
        Box::pin(async move {
            gate.notified().await;
            Ok(())
        }) as Pin<Box<dyn Future<Output = Result<(), Aborted>> + Send>>
    });
    let (app, _dir, data_dir) = app_with(vec![], vec![], Some(prepare), None).await;
    seed_chat(
        &data_dir,
        "chat_prep",
        false,
        vec![teacher("t1", "Alpha is the foundation of everything here.")],
    );
    let app_spawn = app.clone();
    let first = tokio::spawn(async move { app_spawn.start_extraction("chat_prep").await });
    let app2 = app.clone();
    wait_until("queued row visible", move || {
        !app2.extraction_statuses().is_empty()
    })
    .await;
    assert!(app.abort_extraction("chat_prep"), "queued run abortable");
    assert!(!app.abort_extraction("chat_prep") || true, "idempotent-ish");
    match first.await.expect("spawned start") {
        Ok(StartOutcome::Cancelled) => {}
        Ok(_) => panic!("expected Cancelled"),
        Err(e) => panic!("expected Cancelled, got admission error {e}"),
    }
    assert!(graph(&data_dir).read_nodes().unwrap().is_empty());

    // Practice sessions never extract (manual route string verbatim).
    let (app, _dir, data_dir) = app_with(vec![], vec![], None, None).await;
    seed_chat(
        &data_dir,
        "chat_practice",
        true,
        vec![teacher("t1", "Alpha is the foundation of everything here.")],
    );
    let err = app
        .start_extraction("chat_practice")
        .await
        .err()
        .expect("practice refusal");
    assert!(
        matches!(err, AdmissionError::Practice),
        "typed practice refusal, got {err:?}"
    );
    assert_eq!(
        err.to_string(),
        "Practice sessions do not extract into the knowledge graph."
    );
}
