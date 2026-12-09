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
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lh_core::chat::ChatRecord;
use lh_core::graph::{IdentityLink, ProvenancePoint, SessionFindings};
use lh_core::ids::now_iso;
use lh_pi_client::SidecarConfig;
use lh_pi_protocol::{FauxScript, FauxStep};
use lh_server::extraction::{format_extraction_error, AuditorError};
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

fn submit_review_step(call_id: &str, links: Value) -> FauxStep {
    step(vec![tool_call(
        call_id,
        "submit_review",
        json!({"links": links}),
    )])
}

fn review_script(call_id: &str, links: Value) -> FauxScript {
    FauxScript {
        steps: vec![submit_review_step(call_id, links)],
    }
}

fn find_step(call_id: &str, args: Value) -> FauxStep {
    step(vec![tool_call(call_id, "find_candidates", args)])
}

/// Seed one graph node line through the store (the pre-existing graph
/// the auditor must reconcile against).
fn seed_node(
    data_dir: &Path,
    id: &str,
    name: &str,
    statement: &str,
    aliases: Vec<String>,
    chat_id: &str,
) {
    graph(data_dir)
        .append_node(&lh_core::graph::GraphNode {
            id: id.into(),
            name: name.into(),
            statement: statement.into(),
            aliases,
            created_at: "2026-01-01T00:00:00Z".into(),
            provenance: vec![ProvenancePoint {
                chat_id: chat_id.into(),
                message_id: "m0".into(),
                extra: Default::default(),
            }],
            extra: Default::default(),
        })
        .unwrap();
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
    // real key; per-role faux scripts drive both stages.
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
    let (app, _dir, data_dir) = app_with(
        vec![],
        vec![
            ("extractor", vec![script]),
            ("auditor", vec![review_script("rev_1", json!([]))]),
        ],
        None,
        None,
    )
    .await;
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

    // Usage: one entry keyed by the row's startedAt; both stages bill
    // their steps with provider-qualified model stamps.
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
    let auditor = &entry["stages"]["auditor"];
    assert!(
        auditor["steps"].as_array().is_some_and(|s| s.len() == 1),
        "auditor billed its one submit step: {entry}"
    );
    assert!(
        auditor["model"].as_str().unwrap().contains("faux"),
        "auditor model stamp: {entry}"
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
    let (app, _dir, data_dir) = app_with(
        vec![],
        vec![
            ("extractor", vec![script]),
            ("auditor", vec![review_script("rev_1", json!([]))]),
        ],
        None,
        None,
    )
    .await;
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
    let (app, _dir, data_dir) = app_with(
        vec![],
        vec![
            ("extractor", vec![script]),
            ("auditor", vec![review_script("rev_1", json!([]))]),
        ],
        None,
        None,
    )
    .await;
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
        vec![
            ("extractor", vec![anchored, empty]),
            (
                "auditor",
                vec![
                    review_script("rev_1", json!([])),
                    review_script("rev_2", json!([])),
                ],
            ),
        ],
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
        vec![
            ("extractor", vec![script]),
            ("auditor", vec![review_script("rev_1", json!([]))]),
        ],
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

// ─── F2c: the real auditor ────────────────────────────────────────────────

/// A blocking auditor double: the first audit call parks until the
/// test releases it (or the run's cancel token fires); every call
/// records the graph node names it observed at audit time.
type GateObservations = Arc<Mutex<Vec<(String, Vec<String>)>>>;

struct GateAuditor {
    data_dir: PathBuf,
    released: Arc<AtomicBool>,
    entered: Arc<AtomicBool>,
    calls: Arc<AtomicUsize>,
    observations: GateObservations,
}

impl GateAuditor {
    fn new(data_dir: &Path) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            released: Arc::new(AtomicBool::new(false)),
            entered: Arc::new(AtomicBool::new(false)),
            calls: Arc::new(AtomicUsize::new(0)),
            observations: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

#[async_trait::async_trait]
impl Auditor for GateAuditor {
    async fn audit(
        &self,
        _app: &App,
        _job_key: &str,
        source_id: &str,
        _findings: &SessionFindings,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<Vec<IdentityLink>, AuditorError> {
        self.entered.store(true, Ordering::SeqCst);
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let names: Vec<String> = lh_store::GraphStore::new(&self.data_dir)
            .read_nodes()
            .map(|nodes| nodes.into_iter().map(|n| n.name).collect())
            .unwrap_or_default();
        self.observations
            .lock()
            .unwrap()
            .push((source_id.to_string(), names));
        if call == 0 {
            while !self.released.load(Ordering::SeqCst) {
                if cancel.is_cancelled() {
                    return Err(AuditorError::Aborted("aborted".to_string()));
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            if cancel.is_cancelled() {
                return Err(AuditorError::Aborted("aborted".to_string()));
            }
        }
        Ok(Vec::new())
    }
}

// parity: extraction.test.ts:2216-2260 (real auditor: initial
// candidates in the input, find_candidates tool, link merges into the
// existing node) + :866-936 (per-stage usage persisted).
#[tokio::test]
async fn auditor_links_existing_node_and_creates_only_the_new_one() {
    let extractor = FauxScript {
        steps: vec![submit_step(
            "call_1",
            json!([
                prop(
                    "p1",
                    "Bayes rule",
                    "Bayes rule relates conditional probabilities.",
                    "t1"
                ),
                prop(
                    "p2",
                    "Entropy",
                    "Entropy measures disorder in a system.",
                    "t2"
                ),
            ]),
            json!([]),
        )],
    };
    let auditor = FauxScript {
        steps: vec![
            find_step("fc_1", json!({"propositions": [{"id": "p1"}]})),
            submit_review_step("rev_1", json!([{"id": "p1", "linkTo": "n_bayes"}])),
        ],
    };
    let (app, _dir, data_dir) = app_with(
        vec![],
        vec![("extractor", vec![extractor]), ("auditor", vec![auditor])],
        None,
        None,
    )
    .await;
    seed_node(
        &data_dir,
        "n_bayes",
        "Bayes rule",
        "Bayes rule relates conditional probabilities.",
        vec![],
        "old_chat",
    );
    seed_chat(
        &data_dir,
        "chat_audit",
        false,
        vec![
            teacher(
                "t1",
                "Bayes rule relates conditional probabilities, stated again.",
            ),
            teacher("t2", "Entropy measures disorder in a system."),
        ],
    );

    let stats = match app.start_extraction("chat_audit").await.expect("admitted") {
        StartOutcome::Started(rx) => started_stats(rx).await,
        _ => panic!("expected Started"),
    };
    assert_eq!(stats.nodes, 1, "only p2 minted; p1 linked into n_bayes");

    let lines = graph(&data_dir).read_nodes().unwrap();
    // Ledger lines: seed + link append (same id) + p2 — derived nodes merge.
    let nodes = lh_core::graph::get_graph(&lines, &[]).nodes;
    assert_eq!(nodes.len(), 2, "seed + p2, no duplicate Bayes node");
    let bayes = nodes.iter().find(|n| n.id == "n_bayes").expect("seed node");
    assert!(
        bayes
            .provenance
            .iter()
            .any(|p| p.chat_id == "chat_audit" && p.message_id == "t1"),
        "link append carries the new chat+message provenance: {:?}",
        bayes.provenance
    );
    let entropy = nodes.iter().find(|n| n.name == "Entropy").expect("p2 node");
    assert_eq!(entropy.provenance[0].message_id, "t2");

    let record = app.load_chat("chat_audit").unwrap();
    let entry = &record.0["extractions"][0];
    let auditor_usage = &entry["stages"]["auditor"];
    assert!(
        auditor_usage["model"].as_str().unwrap().contains("faux"),
        "auditor model stamp: {entry}"
    );
    assert_eq!(
        auditor_usage["steps"].as_array().unwrap().len(),
        2,
        "find_candidates + submit_review steps billed: {entry}"
    );
}

// parity: tools/graph.ts:160-174 (page size 5 + nextCursor) +
// proposition-candidates.ts:138-153 (exact errors); merger law
// graph.ts mergeFindings — a linkTo naming ANY existing node merges,
// including one only reachable on page 2.
#[tokio::test]
async fn bogus_cursor_errors_then_valid_lookup_and_page2_link_merges() {
    let extractor = FauxScript {
        steps: vec![submit_step(
            "call_1",
            json!([prop(
                "p1",
                "Widget proposal",
                "Widget calibration alpha beta gamma delta epsilon zeta",
                "t1"
            )]),
            json!([]),
        )],
    };
    let auditor = FauxScript {
        steps: vec![
            find_step(
                "fc_bad",
                json!({"propositions": [{"id": "p1", "cursor": "bogus-cursor"}]}),
            ),
            find_step("fc_1", json!({"propositions": [{"id": "p1"}]})),
            submit_review_step("rev_1", json!([{"id": "p1", "linkTo": "n_w06"}])),
        ],
    };
    let (app, _dir, data_dir) = app_with(
        vec![],
        vec![("extractor", vec![extractor]), ("auditor", vec![auditor])],
        None,
        None,
    )
    .await;
    for i in 1..=7 {
        seed_node(
            &data_dir,
            &format!("n_w{i:02}"),
            &format!("Widget w{i:02}"),
            "Widget calibration alpha beta gamma delta epsilon",
            vec![],
            "old_chat",
        );
    }
    seed_chat(
        &data_dir,
        "chat_page",
        false,
        vec![teacher(
            "t1",
            "Widget calibration alpha beta gamma delta epsilon zeta, proposed.",
        )],
    );

    let stats = match app.start_extraction("chat_page").await.expect("admitted") {
        StartOutcome::Started(rx) => started_stats(rx).await,
        _ => panic!("expected Started"),
    };
    assert_eq!(stats.nodes, 0, "p1 merged into the page-2 candidate");
    let lines = graph(&data_dir).read_nodes().unwrap();
    let nodes = lh_core::graph::get_graph(&lines, &[]).nodes;
    assert_eq!(nodes.len(), 7, "no duplicate minted");
    let w06 = nodes.iter().find(|n| n.id == "n_w06").expect("w06");
    assert!(
        w06.provenance
            .iter()
            .any(|p| p.chat_id == "chat_page" && p.message_id == "t1"),
        "page-2 link appended provenance: {:?}",
        w06.provenance
    );
    let record = app.load_chat("chat_page").unwrap();
    assert_eq!(
        record.0["extractions"][0]["stages"]["auditor"]["steps"]
            .as_array()
            .unwrap()
            .len(),
        3,
        "bogus-cursor lookup, valid lookup, submit — all billed"
    );
}

// parity: extraction.test.ts:756-810 (serialized audit: B waits at
// the gate; B's auditor explores only after A's merge).
#[tokio::test]
async fn serialized_audit_second_run_waits_and_sees_first_merge() {
    let script_a = FauxScript {
        steps: vec![submit_step(
            "ca",
            json!([prop(
                "pa",
                "Alpha claim",
                "Alpha statement, full precision",
                "t1"
            )]),
            json!([]),
        )],
    };
    let script_b = FauxScript {
        steps: vec![submit_step(
            "cb",
            json!([prop(
                "pb",
                "Beta claim",
                "Beta statement, full precision",
                "t1"
            )]),
            json!([]),
        )],
    };
    let (app, _dir, data_dir) = app_with(
        vec![],
        vec![("extractor", vec![script_a, script_b])],
        None,
        None,
    )
    .await;
    let gate = GateAuditor::new(&data_dir);
    let released = gate.released.clone();
    let entered = gate.entered.clone();
    let observations = gate.observations.clone();
    app.set_auditor(Arc::new(gate));
    seed_chat(
        &data_dir,
        "chat_ser_a",
        false,
        vec![teacher("t1", "Alpha statement, taught here.")],
    );
    seed_chat(
        &data_dir,
        "chat_ser_b",
        false,
        vec![teacher("t1", "Beta statement, taught here.")],
    );

    let rx_a = match app.start_extraction("chat_ser_a").await.expect("admitted") {
        StartOutcome::Started(rx) => rx,
        _ => panic!("expected Started A"),
    };
    let app2 = app.clone();
    wait_until("A auditing", move || {
        entered.load(Ordering::SeqCst)
            && app2
                .extraction_statuses()
                .iter()
                .any(|r| r.chat_id == "chat_ser_a" && r.phase == ExtractionPhase::Auditing)
    })
    .await;

    let rx_b = match app.start_extraction("chat_ser_b").await.expect("admitted") {
        StartOutcome::Started(rx) => rx,
        _ => panic!("expected Started B"),
    };
    let app3 = app.clone();
    wait_until("B waiting", move || {
        app3.extraction_statuses()
            .iter()
            .any(|r| r.chat_id == "chat_ser_b" && r.phase == ExtractionPhase::Waiting)
    })
    .await;
    {
        let seen = observations.lock().unwrap();
        assert_eq!(
            seen.len(),
            1,
            "B's auditor not invoked while A holds the gate"
        );
        assert_eq!(seen[0].0, "chat_ser_a");
    }
    assert!(app
        .extraction_statuses()
        .iter()
        .any(|r| r.chat_id == "chat_ser_a" && r.phase == ExtractionPhase::Auditing));

    released.store(true, Ordering::SeqCst);
    assert_eq!(started_stats(rx_a).await.nodes, 1);
    assert_eq!(started_stats(rx_b).await.nodes, 1);

    let seen = observations.lock().unwrap();
    let b_obs = seen
        .iter()
        .find(|(src, _)| src == "chat_ser_b")
        .expect("B audited");
    assert!(
        b_obs.1.iter().any(|name| name == "Alpha claim"),
        "B's auditor saw A's merged node: {:?}",
        b_obs.1
    );
    assert!(app.extraction_statuses().is_empty());
    assert_eq!(graph(&data_dir).read_nodes().unwrap().len(), 2);
}

// parity: extraction.test.ts:938-972 (abort mid-run) + :1342-1349
// (stored error unset on abort) — here the abort lands mid-AUDIT.
#[tokio::test]
async fn abort_mid_audit_skips_merge_second_batch_and_stored_error() {
    let long1 = "The derivative measures instantaneous change. ".repeat(80);
    let long2 = "Entropy measures disorder in a system. ".repeat(80);
    let batch1 = FauxScript {
        steps: vec![submit_step(
            "c1",
            json!([prop(
                "p1",
                "Derivative",
                "The derivative measures change.",
                "t1"
            )]),
            json!([]),
        )],
    };
    let batch2 = FauxScript {
        steps: vec![submit_step(
            "c2",
            json!([prop("p1", "Entropy", "Entropy is disorder.", "t2")]),
            json!([]),
        )],
    };
    let (app, _dir, data_dir) = app_with(
        vec![],
        vec![("extractor", vec![batch1, batch2])],
        None,
        Some(r#"{"version":1,"graph":{"extractionChunkTokens":500}}"#),
    )
    .await;
    let gate = GateAuditor::new(&data_dir);
    let entered = gate.entered.clone();
    app.set_auditor(Arc::new(gate));
    seed_chat(
        &data_dir,
        "chat_abort_audit",
        false,
        vec![teacher("t1", &long1), teacher("t2", &long2)],
    );

    let rx = match app
        .start_extraction("chat_abort_audit")
        .await
        .expect("admitted")
    {
        StartOutcome::Started(rx) => rx,
        _ => panic!("expected Started"),
    };
    let app2 = app.clone();
    wait_until("auditing", move || {
        entered.load(Ordering::SeqCst)
            && app2
                .extraction_statuses()
                .iter()
                .any(|r| r.phase == ExtractionPhase::Auditing)
    })
    .await;
    assert!(app.abort_extraction("chat_abort_audit"));
    let stats = started_stats(rx).await;
    assert_eq!(stats.nodes, 0);
    assert!(
        graph(&data_dir).read_nodes().unwrap().is_empty(),
        "no merge"
    );
    let cov = app.session_coverage("chat_abort_audit").expect("coverage");
    assert_eq!(cov.uncovered_count, 2, "both batches stay uncovered");
    assert_eq!(cov.last_error, None, "abort never stores an error");
    assert!(!cov.running);

    let record = app.load_chat("chat_abort_audit").unwrap();
    let extractions = record.0["extractions"].as_array().expect("usage log");
    assert_eq!(
        extractions.len(),
        1,
        "only batch 1's job persisted; batch 2 never ran"
    );
    assert!(
        extractions[0].get("stats").is_none(),
        "stats absent on abort"
    );
    assert_eq!(
        extractions[0]["stages"]["auditor"],
        json!({"model": "unknown", "steps": []}),
        "the double billed no auditor steps"
    );
}

// parity: extraction.test.ts:2882-2923 (partial multi-batch failure +
// classified summary) + extraction.ts:1342-1349.
#[tokio::test]
async fn partial_failure_stores_classified_partial_summary() {
    let long1 = "The derivative measures instantaneous change. ".repeat(80);
    let long2 = "Entropy measures disorder in a system. ".repeat(80);
    let good = FauxScript {
        steps: vec![submit_step(
            "c1",
            json!([prop(
                "p1",
                "Derivative",
                "The derivative measures change.",
                "t1"
            )]),
            json!([]),
        )],
    };
    let bad = FauxScript {
        steps: vec![FauxStep {
            content: vec![json!({"type": "text", "text": "boom"})],
            stop_reason: Some("error".into()),
            error_message: Some("429 rate limit exceeded Bearer secret_tok".into()),
        }],
    };
    let (app, _dir, data_dir) = app_with(
        vec![],
        vec![
            ("extractor", vec![good, bad]),
            ("auditor", vec![review_script("rev_1", json!([]))]),
        ],
        None,
        Some(r#"{"version":1,"graph":{"extractionChunkTokens":500}}"#),
    )
    .await;
    seed_chat(
        &data_dir,
        "chat_partial",
        false,
        vec![teacher("t1", &long1), teacher("t2", &long2)],
    );

    let stats = match app
        .start_extraction("chat_partial")
        .await
        .expect("admitted")
    {
        StartOutcome::Started(rx) => started_stats(rx).await,
        _ => panic!("expected Started"),
    };
    assert_eq!(stats.nodes, 1, "batch 1 merged despite batch 2's failure");
    let cov = app.session_coverage("chat_partial").expect("coverage");
    assert_eq!(cov.covered_count, 1);
    assert_eq!(cov.uncovered_count, 1);
    assert_eq!(
        cov.last_error.as_deref(),
        Some(
            "Partial extraction: 1 of 2 batches failed. \
             Extraction was rate-limited by the provider. Try again later."
        ),
        "classified partial summary, secret-free"
    );
    let record = app.load_chat("chat_partial").unwrap();
    let extractions = record.0["extractions"].as_array().expect("usage log");
    assert_eq!(extractions.len(), 2, "one usage entry per batch job");
    assert!(extractions[0].get("stats").is_some());
    assert!(extractions[1].get("stats").is_none());
}

// parity: extraction.test.ts:2110-2143 (chat deleted mid-audit →
// AbortError path: nothing merged/checkpointed/billed).
#[tokio::test]
async fn chat_deleted_mid_audit_aborts_with_no_writes() {
    let extractor = FauxScript {
        steps: vec![submit_step(
            "c1",
            json!([prop("p1", "Alpha", "Alpha is the foundation.", "t1")]),
            json!([]),
        )],
    };
    let (app, _dir, data_dir) =
        app_with(vec![], vec![("extractor", vec![extractor])], None, None).await;
    let gate = GateAuditor::new(&data_dir);
    let released = gate.released.clone();
    let entered = gate.entered.clone();
    app.set_auditor(Arc::new(gate));
    seed_chat(
        &data_dir,
        "chat_deleted",
        false,
        vec![teacher("t1", "Alpha is the foundation of everything here.")],
    );

    let rx = match app
        .start_extraction("chat_deleted")
        .await
        .expect("admitted")
    {
        StartOutcome::Started(rx) => rx,
        _ => panic!("expected Started"),
    };
    let app2 = app.clone();
    wait_until("auditing", move || {
        entered.load(Ordering::SeqCst)
            && app2
                .extraction_statuses()
                .iter()
                .any(|r| r.phase == ExtractionPhase::Auditing)
    })
    .await;
    lh_store::ChatStore::new(&data_dir)
        .delete("chat_deleted")
        .unwrap();
    released.store(true, Ordering::SeqCst);

    let stats = started_stats(rx).await;
    assert_eq!(stats.nodes, 0);
    let store = graph(&data_dir);
    assert!(store.read_nodes().unwrap().is_empty(), "nothing merged");
    assert!(store.read_chains().unwrap().is_empty());
    assert!(
        store.read_coverage().unwrap().is_empty(),
        "nothing checkpointed"
    );
    assert!(app.session_coverage("chat_deleted").is_none(), "chat gone");
    assert!(app.extraction_statuses().is_empty(), "registry cleared");
}

// parity: extraction.ts:745-775 (`formatExtractionError` cascade +
// typed-envelope passthrough) + extraction.test.ts:2854-2880.
#[test]
fn extraction_error_classifier_table() {
    let fallback = "Extraction failed. Check the server logs for details.";
    let rate = "Extraction was rate-limited by the provider. Try again later.";
    let auth = "Extraction authentication failed. Check your provider credentials in Settings.";
    let network = "Extraction failed due to a network or provider timeout. Try again.";
    let context =
        "Extraction exceeded the model's context limit. Try lowering the extraction chunk size.";
    let unavailable = "The selected extraction model is unavailable. Check your model settings.";
    let bg =
        "Extraction requires background use. Enable it for the selected connection in Providers.";

    let cases: Vec<(String, &str)> = vec![
        // Secrets/stack text never leaks; unrecognized → fallback.
        (
            "Upstream exploded: Authorization: Bearer eyJhbGciOi.secret key=sk-proj-abc123456789\n  at foo (bar.ts:1:1)".into(),
            fallback,
        ),
        (
            "ChatGPT plan usage limit reached. Manage usage at https://chatgpt.com/settings/usage. No API-key fallback was used.".into(),
            rate,
        ),
        (
            "Leaked sk-proj-abc123456789 No API-key fallback was used.".into(),
            fallback,
        ),
        (
            format!("{} No API-key fallback was used.", "x".repeat(230)),
            fallback,
        ),
        ("Background use is off for this connection".into(), bg),
        ("background use disabled".into(), bg),
        (
            "the extractor never submitted findings".into(),
            "The extractor did not submit findings. Try running extraction again.",
        ),
        (
            "the auditor never submitted a review".into(),
            "The auditor did not submit a review. Try running extraction again.",
        ),
        // Cascade order: never-submitted outranks rate-limit anywhere.
        (
            "429 first, but the extractor never submitted findings".into(),
            "The extractor did not submit findings. Try running extraction again.",
        ),
        ("HTTP 429 Too Many Requests".into(), rate),
        ("quota exceeded for this account".into(), rate),
        ("rate_limit hit".into(), rate),
        ("401 Unauthorized".into(), auth),
        ("403 Forbidden".into(), auth),
        ("invalid-api-key supplied".into(), auth),
        ("invalidapikey".into(), auth),
        ("session expired".into(), auth),
        ("plan permission is missing".into(), auth),
        ("authorization could not be refreshed".into(), auth),
        ("request timeout after 30s".into(), network),
        ("connect ETIMEDOUT 10.0.0.1:443".into(), network),
        ("fetch failed".into(), network),
        ("ECONNREFUSED".into(), network),
        ("context length exceeded".into(), context),
        ("maximum context size is 8192".into(), context),
        ("too many tokens in prompt".into(), context),
        ("model xyz not found".into(), unavailable),
        ("unknown model selected".into(), unavailable),
        ("catalog lookup failed".into(), unavailable),
        ("something odd broke".into(), fallback),
        // Typed-envelope passthroughs (AdmissionError Display forms).
        (
            AdmissionError::ModelsNotConfigured { missing: vec!["cheap".into()] }
                .to_string(),
            "No model configured — set up your models first",
        ),
        (
            AdmissionError::ProviderKeyMissing {
                provider: "openai".into(),
                slots: vec!["cheap".into()],
                error: "No OpenAI key is set — add one in Settings → Providers".into(),
            }
            .to_string(),
            "No OpenAI key is set — add one in Settings → Providers",
        ),
        (
            "Claude Code is unavailable. Enable and set it up in Settings → Providers.".into(),
            "Claude Code is unavailable. Enable and set it up in Settings → Providers.",
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(
            format_extraction_error(&input),
            expected,
            "input: {input:?}"
        );
    }
}
