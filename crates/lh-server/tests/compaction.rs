//! THE COMPACTION SERVICE integration laws (B2). TS oracle:
//! `learnharness/tests/compaction-service.test.ts` — registry mutex,
//! happy path (marker + money channel + events), under-threshold and
//! zero-cut no-spend, failure re-arm, empty summary, chained summaries,
//! writes-during-run (#518), kick, prospective gate projections.
//! Spec 03 §6.1 (service), §1.3 (gate), §1.6 (kick).
//!
//! The summarizer is injected (production Pi-backed summarizer is B3);
//! the service is pinned directly, exactly as TS pins it.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use lh_core::chat::{CallUsage, ChatRecord};
use lh_core::compaction::{
    active_compaction_of, compaction_cut_index, new_compaction_marker, CompactionDetails,
    COMPACTED_HISTORY_HEADER, KEEP_RECENT_TOKENS,
};
use lh_core::question::QuestionAnswer;
use lh_pi_client::{PiClient, SidecarConfig};
use lh_pi_protocol::{FauxScript, FauxStep, ModelSpec};
use lh_server::compaction::PiSummarizer;
use lh_server::{App, AppConfig, AppEvent, CompactionDeps, CompactionKind, Summarize};
use serde_json::{json, Value};

fn step(content: Vec<Value>) -> FauxScript {
    FauxScript {
        steps: vec![FauxStep {
            content,
            ..Default::default()
        }],
    }
}

async fn app_with(
    scripts: Vec<FauxScript>,
    enable_compaction: bool,
) -> (App, tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let config = AppConfig {
        data_dir: data_dir.clone(),
        auth_file: dir.path().join("auth.json"),
        sidecar: SidecarConfig::discover(),
        faux_scripts: Some(Arc::new(Mutex::new(VecDeque::from(scripts)))),
        job_faux_scripts: None,
        enable_compaction,
        enable_extraction: true,
        prepare_stages: None,
    };
    (App::start(config).await.expect("start"), dir, data_dir)
}

fn store(dir: &std::path::Path) -> lh_store::ChatStore {
    lh_store::ChatStore::new(dir)
}

fn big_user(id: &str, kb: usize) -> Value {
    json!({"id": id, "role": "user", "content": format!("{id}: {}", "x".repeat(kb * 1024)), "timestamp": 1})
}

fn seed_chat(dir: &std::path::Path, id: &str, messages: Vec<Value>) -> ChatRecord {
    let mut record = ChatRecord::new(
        id.to_string(),
        "t".into(),
        "2026-01-01T00:00:00.000Z".into(),
    );
    *record.messages_mut() = messages;
    store(dir).save(&record).unwrap();
    record
}

fn load(dir: &std::path::Path, id: &str) -> ChatRecord {
    store(dir).load(id).unwrap().expect("chat exists")
}

/// Scripted summarizer: counts calls, records prompts, returns queued
/// results (default: `SUMMARY #n` with sparse usage — cacheWrite1h and
/// reasoning omitted, pinning the `?? 0` step defaults). Optionally
/// holds inside the call on a Notify gate (overwritten summarizer
/// entered-signal via `calls` polling).
/// A release gate for held summarizers: flag + Notify, waiter enables
/// its registration before checking the flag (no missed wakeups).
#[derive(Clone)]
struct HoldGate {
    notify: Arc<tokio::sync::Notify>,
    released: Arc<Mutex<bool>>,
}

impl HoldGate {
    fn new() -> Self {
        Self {
            notify: Arc::new(tokio::sync::Notify::new()),
            released: Arc::new(Mutex::new(false)),
        }
    }
    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.notify.notify_waiters();
    }
    async fn wait(&self) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            let _ = notified.as_mut().enable();
            if *self.released.lock().unwrap() {
                return;
            }
            notified.await;
        }
    }
}

type SummaryResult = Result<(String, CallUsage), String>;

struct TestSummarizer {
    calls: Arc<Mutex<usize>>,
    prompts: Arc<Mutex<Vec<String>>>,
    results: Arc<Mutex<VecDeque<SummaryResult>>>,
    hold: Option<HoldGate>,
}

impl TestSummarizer {
    fn new() -> Self {
        Self {
            calls: Arc::new(Mutex::new(0)),
            prompts: Arc::new(Mutex::new(vec![])),
            results: Arc::new(Mutex::new(VecDeque::new())),
            hold: None,
        }
    }
    fn held(gate: HoldGate) -> Self {
        Self {
            hold: Some(gate),
            ..Self::new()
        }
    }
    fn queue(&self, r: SummaryResult) {
        self.results.lock().unwrap().push_back(r);
    }
    fn calls(&self) -> usize {
        *self.calls.lock().unwrap()
    }
    fn prompts(&self) -> Vec<String> {
        self.prompts.lock().unwrap().clone()
    }
}

fn sparse_usage() -> CallUsage {
    CallUsage {
        input_tokens: Some(1_000.0),
        output_tokens: Some(500.0),
        cache_read_tokens: Some(0.0),
        cache_write_tokens: Some(0.0),
        cache_write_1h_tokens: None,
        reasoning_tokens: None,
        extra: Default::default(),
    }
}

#[async_trait]
impl Summarize for TestSummarizer {
    async fn summarize(
        &self,
        prompt: &str,
        _engine: &ModelSpec,
    ) -> Result<(String, CallUsage), String> {
        self.prompts.lock().unwrap().push(prompt.to_string());
        let call_no = {
            let mut c = self.calls.lock().unwrap();
            *c += 1;
            *c
        };
        if let Some(gate) = &self.hold {
            gate.wait().await;
        }
        self.results.lock().unwrap().pop_front().unwrap_or_else(|| {
            Ok((
                format!("SUMMARY #{call_no}: the learner knows X."),
                sparse_usage(),
            ))
        })
    }
}

fn deps_of(summarizer: Arc<TestSummarizer>, threshold_tokens: u64) -> CompactionDeps {
    CompactionDeps {
        can_start: true,
        engine: ModelSpec {
            provider: "faux".into(),
            id: "test".into(),
            thinking_level: None,
            faux: None,
            custom_provider: None,
        },
        model_id: "faux:test".into(),
        kind: CompactionKind::Teach,
        threshold_tokens,
        include_reasoning: false,
        model_identity: None,
        system_prompt_tokens: 100,
        project_messages: None,
        summarize: Some(summarizer),
    }
}

/// One faux step with an explicit stop reason / error message (B3:
/// production-summarizer extraction laws).
fn faux_script(text: &str, stop_reason: Option<&str>, error_message: Option<&str>) -> FauxScript {
    FauxScript {
        steps: vec![FauxStep {
            content: vec![json!({"type": "text", "text": text})],
            stop_reason: stop_reason.map(str::to_string),
            error_message: error_message.map(str::to_string),
        }],
    }
}

/// Deps carrying the PRODUCTION Pi summarizer (not a test double)
/// over a fresh sidecar client, with the summary script inline on
/// the engine — the isolated-kick shape for extraction-law tests.
fn deps_with_production(pi: PiClient, script: FauxScript, threshold_tokens: u64) -> CompactionDeps {
    CompactionDeps {
        can_start: true,
        engine: ModelSpec {
            provider: "faux".into(),
            id: "faux".into(),
            thinking_level: None,
            faux: Some(script),
            custom_provider: None,
        },
        model_id: "faux:faux".into(),
        kind: CompactionKind::Teach,
        threshold_tokens,
        include_reasoning: false,
        model_identity: None,
        system_prompt_tokens: 100,
        project_messages: None,
        summarize: Some(Arc::new(PiSummarizer::new(pi))),
    }
}

async fn production_pi() -> PiClient {
    PiClient::spawn(SidecarConfig::discover())
        .await
        .expect("spawn sidecar for production summarizer")
}

/// The saved record as serialized JSON (byte-identity comparisons
/// for failure paths: a failed compaction writes nothing).
fn record_json(dir: &std::path::Path, id: &str) -> String {
    serde_json::to_string(&load(dir, id).0).unwrap()
}

/// An over-threshold chat in the TS fixture shape (compaction-service
/// .test.ts:53-58): three 100KB learner messages + a recent tail.
fn over_threshold_seed(dir: &std::path::Path, id: &str) -> Vec<Value> {
    let msgs = vec![
        big_user("m1", 100),
        big_user("m2", 100),
        big_user("m3", 100),
        json!({"id": "recent", "role": "user", "content": "recent", "timestamp": 2}),
    ];
    seed_chat(dir, id, msgs.clone());
    msgs
}

async fn wait_for_calls(summarizer: &TestSummarizer, at_least: usize) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while summarizer.calls() < at_least {
        assert!(
            tokio::time::Instant::now() < deadline,
            "summarizer never entered"
        );
        tokio::task::yield_now().await;
    }
}

/// Drain events for one chat until the compaction run ends (or timeout),
/// returning the observed service-event shape in order.
async fn compaction_events(
    rx: &mut tokio::sync::broadcast::Receiver<AppEvent>,
    chat: &str,
) -> Vec<String> {
    let mut seen = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remain.is_zero() {
            break;
        }
        match tokio::time::timeout(remain, rx.recv()).await {
            Ok(Ok(AppEvent::CompactionChanged { chat_id, running })) if chat_id == chat => {
                seen.push(if running {
                    "true".into()
                } else {
                    "false".into()
                });
                if !running {
                    break;
                }
            }
            Ok(Ok(AppEvent::Updated { chat_id })) if chat_id == chat => seen.push("record".into()),
            Ok(Ok(_)) => {}
            Ok(Err(_)) => break,
            Err(_) => break,
        }
    }
    seen
}

async fn settled(
    rx: &mut tokio::sync::broadcast::Receiver<AppEvent>,
    chat: &str,
) -> Option<String> {
    loop {
        match tokio::time::timeout(Duration::from_secs(30), rx.recv())
            .await
            .expect("turn timed out")
            .unwrap()
        {
            AppEvent::TurnSettled { chat_id, error } if chat_id == chat => return error,
            _ => {}
        }
    }
}

fn set_threshold(dir: &std::path::Path, tokens: u64) {
    let settings: lh_core::settings::Settings =
        serde_json::from_value(json!({"compaction": {"thresholdTokens": tokens}})).unwrap();
    lh_store::SettingsStore::new(dir).save(&settings).unwrap();
}

// parity: compaction-service.test.ts:308-331 — marker appended, usage
// logged on the money channel keyed by the marker, events
// [true, record, false]; TS saveMessages UPDATEDAT law (chats.ts:138).
#[tokio::test]
async fn happy_path_marker_usage_and_events() {
    let (app, _dir, data) = app_with(vec![], true).await;
    let seed = over_threshold_seed(&data, "chat_happy");
    let cut = compaction_cut_index(&seed, KEEP_RECENT_TOKENS, None);
    let summarizer = Arc::new(TestSummarizer::new());
    let mut rx = app.subscribe();
    app.ensure_compacted(deps_of(summarizer.clone(), 40_000), "chat_happy")
        .await;

    let record = load(&data, "chat_happy");
    let marker = active_compaction_of(record.messages())
        .expect("marker landed")
        .clone();
    assert_eq!(marker["customType"], "compaction");
    let content = marker["content"].as_str().unwrap();
    assert!(
        content.starts_with(COMPACTED_HISTORY_HEADER),
        "marker content header: {content:.80}"
    );
    assert!(content.contains("SUMMARY #1"));
    let details = &marker["details"];
    assert_eq!(
        details["firstKeptMessageId"], seed[cut]["id"],
        "firstKept = messages[cut].id (compaction.ts:255-261)"
    );
    assert!(details["tokensBefore"].as_f64().unwrap() > 40_000.0);
    assert_eq!(details["model"], "faux:test");
    assert!(details["at"].as_str().unwrap().ends_with('Z'));
    // Full history is never rewritten: seed prefix intact, marker last.
    assert_eq!(record.messages()[..seed.len()], seed[..]);
    assert_eq!(record.messages().last().unwrap()["id"], marker["id"]);
    // Money channel: one entry keyed by the marker, ??0 step defaults.
    let turns = record.0["turns"].as_array().expect("turns log");
    let entry = turns
        .iter()
        .find(|t| t["messageId"] == marker["id"])
        .expect("usage keyed by marker");
    assert_eq!(entry["model"], "faux:test");
    assert_eq!(entry["id"].as_str().unwrap().len(), 36, "uuid_v4 id");
    let steps = entry["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0]["inputTokens"], 1_000);
    assert_eq!(steps[0]["outputTokens"], 500);
    assert_eq!(
        steps[0]["cacheWrite1hTokens"], 0,
        "cacheWrite1h ?? 0 (compaction.ts:284)"
    );
    assert_eq!(
        steps[0]["reasoningTokens"], 0,
        "reasoning ?? 0 (compaction.ts:285)"
    );
    // saveMessages touches updatedAt (chats.ts:138).
    assert_ne!(
        record.updated_at(),
        "2026-01-01T00:00:00.000Z",
        "updatedAt touched by the marker write"
    );
    // Events: true → record-changed (Updated) → false.
    let events = compaction_events(&mut rx, "chat_happy").await;
    assert_eq!(events, ["true", "record", "false"]);
    assert_eq!(summarizer.calls(), 1);
}

// parity: compaction-service.test.ts:333-339.
#[tokio::test]
async fn under_threshold_is_a_noop() {
    let (app, _dir, data) = app_with(vec![], true).await;
    over_threshold_seed(&data, "chat_under");
    let summarizer = Arc::new(TestSummarizer::new());
    app.ensure_compacted(deps_of(summarizer.clone(), 10_000_000), "chat_under")
        .await;
    assert_eq!(summarizer.calls(), 0);
    assert!(active_compaction_of(load(&data, "chat_under").messages()).is_none());
}

// parity: compaction-service.test.ts:657-666 — anchored usage over
// threshold but the cut cannot progress: no spend, no marker.
#[tokio::test]
async fn zero_cut_spends_nothing() {
    let (app, _dir, data) = app_with(vec![], true).await;
    seed_chat(
        &data,
        "chat_zero",
        vec![
            json!({"id": "tiny", "role": "user", "content": "tiny visible history", "timestamp": 1}),
            json!({"id": "measured", "role": "assistant", "content": [{"type": "text", "text": "ok"}],
                   "stopReason": "stop",
                   "usage": {"input": 120_000, "output": 1, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 120_001},
                   "timestamp": 2}),
        ],
    );
    let summarizer = Arc::new(TestSummarizer::new());
    app.ensure_compacted(deps_of(summarizer.clone(), 40_000), "chat_zero")
        .await;
    assert_eq!(summarizer.calls(), 0, "no-progress cut must not spend");
    assert!(active_compaction_of(load(&data, "chat_zero").messages()).is_none());
}

// parity: compaction-service.test.ts:688-703 — failure leaves the
// record untouched, events [true, false], next gate retries cleanly.
#[tokio::test]
async fn failure_leaves_record_untouched_and_gate_rearms() {
    let (app, _dir, data) = app_with(vec![], true).await;
    let seed = over_threshold_seed(&data, "chat_fail");
    let summarizer = Arc::new(TestSummarizer::new());
    summarizer.queue(Err("boom".into()));
    let mut rx = app.subscribe();
    app.ensure_compacted(deps_of(summarizer.clone(), 40_000), "chat_fail")
        .await;
    assert_eq!(summarizer.calls(), 1);
    let after_fail = load(&data, "chat_fail");
    assert_eq!(
        after_fail.messages(),
        seed.as_slice(),
        "record untouched on failure"
    );
    assert!(after_fail
        .0
        .get("turns")
        .is_none_or(|t| t.as_array().is_some_and(Vec::is_empty)));
    assert_eq!(
        compaction_events(&mut rx, "chat_fail").await,
        ["true", "false"]
    );
    assert!(
        !app.compaction_in_flight("chat_fail"),
        "gate released for retry"
    );

    app.ensure_compacted(deps_of(summarizer.clone(), 40_000), "chat_fail")
        .await;
    assert!(
        active_compaction_of(load(&data, "chat_fail").messages()).is_some(),
        "next gate retries"
    );
    assert_eq!(summarizer.calls(), 2);
}

// parity: compaction.ts:252-253 — an empty (whitespace) summary is a
// refusal artifact: no marker, no usage, events still [true, false].
#[tokio::test]
async fn empty_summary_writes_no_marker() {
    let (app, _dir, data) = app_with(vec![], true).await;
    over_threshold_seed(&data, "chat_empty");
    let summarizer = Arc::new(TestSummarizer::new());
    summarizer.queue(Ok(("  \n\t ".into(), sparse_usage())));
    let mut rx = app.subscribe();
    app.ensure_compacted(deps_of(summarizer.clone(), 40_000), "chat_empty")
        .await;
    assert_eq!(summarizer.calls(), 1);
    let record = load(&data, "chat_empty");
    assert!(active_compaction_of(record.messages()).is_none());
    assert!(record
        .0
        .get("turns")
        .is_none_or(|t| t.as_array().is_some_and(Vec::is_empty)));
    assert_eq!(
        compaction_events(&mut rx, "chat_empty").await,
        ["true", "false"]
    );
}

// parity: compaction-service.test.ts:491-517 — chained compaction:
// the span carries the PRIOR summary forward exactly once; both
// markers persist; the newest rules on the wire. Loop of 3.
#[tokio::test]
async fn chained_summaries_carry_prior_forward_once() {
    let (app, _dir, data) = app_with(vec![], true).await;
    over_threshold_seed(&data, "chat_chain");
    let summarizer = Arc::new(TestSummarizer::new());
    for n in 1..=3 {
        summarizer.queue(Ok((format!("SUMMARY-{n} UNIQUE."), sparse_usage())));
    }
    for cycle in 1..=3 {
        if cycle > 1 {
            let mut record = load(&data, "chat_chain");
            record
                .messages_mut()
                .push(big_user(&format!("growth{cycle}a"), 100));
            record
                .messages_mut()
                .push(big_user(&format!("growth{cycle}b"), 100));
            store(&data).save(&record).unwrap();
        }
        app.ensure_compacted(deps_of(summarizer.clone(), 40_000), "chat_chain")
            .await;
        assert_eq!(summarizer.calls(), cycle, "cycle {cycle} summarized once");
    }
    let prompts = summarizer.prompts();
    assert_eq!(
        prompts[0].matches(COMPACTED_HISTORY_HEADER).count(),
        0,
        "first span has no prior summary"
    );
    for (i, prompt) in prompts.iter().enumerate().skip(1) {
        assert_eq!(
            prompt.matches(COMPACTED_HISTORY_HEADER).count(),
            1,
            "cycle {}: prior header exactly once",
            i + 1
        );
        assert!(
            prompt.contains(&format!("SUMMARY-{i} UNIQUE.")),
            "cycle {} carries prior summary",
            i + 1
        );
    }
    let record = load(&data, "chat_chain");
    let markers: Vec<&Value> = record
        .messages()
        .iter()
        .filter(|m| m["customType"] == "compaction")
        .collect();
    assert_eq!(
        markers.len(),
        3,
        "all markers persist (history never rewritten)"
    );
    assert!(active_compaction_of(record.messages()).unwrap()["content"]
        .as_str()
        .unwrap()
        .contains("SUMMARY-3 UNIQUE."));
    // Wire projection: exactly one summary head.
    let wire = serde_json::to_string(&lh_agent::to_llm_messages(record.messages())).unwrap();
    assert_eq!(
        wire.matches(COMPACTED_HISTORY_HEADER).count(),
        1,
        "one summary on the wire"
    );
    assert!(wire.contains("SUMMARY-3 UNIQUE."));
}

// parity: compaction-service.test.ts:736-764 (#518) — writes during
// the summary run survive; the marker lands at the pre-run end.
#[tokio::test]
async fn writes_during_run_marker_lands_at_pre_run_end() {
    let (app, _dir, data) = app_with(vec![], true).await;
    let seed = over_threshold_seed(&data, "chat_518");
    let gate = HoldGate::new();
    let summarizer = Arc::new(TestSummarizer::held(gate.clone()));
    let (app2, summ2) = (app.clone(), summarizer.clone());
    let handle = tokio::spawn(async move {
        app2.ensure_compacted(deps_of(summ2, 40_000), "chat_518")
            .await;
    });
    wait_for_calls(&summarizer, 1).await;
    assert!(app.compaction_in_flight("chat_518"));
    // Direct store write while the summary is held (the learner acted).
    let during = json!({"id": "during", "role": "user", "content": "learner wrote during compaction", "timestamp": 9});
    {
        let mut record = load(&data, "chat_518");
        record.messages_mut().push(during.clone());
        store(&data).save(&record).unwrap();
    }
    gate.release();
    let _ = tokio::time::timeout(Duration::from_secs(10), handle)
        .await
        .expect("ensure finished");

    let record = load(&data, "chat_518");
    let marker = active_compaction_of(record.messages())
        .expect("marker landed")
        .clone();
    let marker_at = record
        .messages()
        .iter()
        .position(|m| m["id"] == marker["id"])
        .unwrap();
    assert_eq!(
        marker_at,
        seed.len(),
        "marker stays at the original transcript boundary (#518)"
    );
    assert_eq!(
        record.messages()[..seed.len()],
        seed[..],
        "original transcript intact"
    );
    assert_eq!(
        record.messages()[marker_at + 1]["id"],
        "during",
        "concurrent append survives after the marker"
    );
    // Summary usage still keys to the committed marker.
    let turns = record.0["turns"].as_array().unwrap();
    assert!(turns.iter().any(|t| t["messageId"] == marker["id"]));
}

// parity: compaction-service.test.ts:454-460 (registry mutex → ONE
// summary) + :291-307 (can_start=false still joins a live run).
#[tokio::test]
async fn registry_join_one_call_and_ineligible_still_joins() {
    let (app, _dir, data) = app_with(vec![], true).await;
    over_threshold_seed(&data, "chat_join");
    let gate = HoldGate::new();
    let summarizer = Arc::new(TestSummarizer::held(gate.clone()));

    let (a1, s1) = (app.clone(), summarizer.clone());
    let first =
        tokio::spawn(async move { a1.ensure_compacted(deps_of(s1, 40_000), "chat_join").await });
    wait_for_calls(&summarizer, 1).await;

    // Second caller is ineligible to START (can_start=false) but must
    // still structurally join the live run.
    let denied = Arc::new(Mutex::new(false));
    let (a2, s2, d2) = (app.clone(), summarizer.clone(), denied.clone());
    let second = tokio::spawn(async move {
        let mut deps = deps_of(s2, 40_000);
        deps.can_start = false;
        a2.ensure_compacted(deps, "chat_join").await;
        *d2.lock().unwrap() = true;
    });
    // Give the second caller every chance to (wrongly) return early.
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert!(
        !*denied.lock().unwrap(),
        "ineligible caller must join, not bypass"
    );
    assert_eq!(
        summarizer.calls(),
        1,
        "exactly one summary however many gates race"
    );

    gate.release();
    let _ = tokio::time::timeout(Duration::from_secs(10), first)
        .await
        .expect("first done");
    let _ = tokio::time::timeout(Duration::from_secs(10), second)
        .await
        .expect("second done");
    assert_eq!(summarizer.calls(), 1);
    assert!(active_compaction_of(load(&data, "chat_join").messages()).is_some());
    assert!(!app.compaction_in_flight("chat_join"));
}

// parity: compaction-service.test.ts:633-655 — kick builds deps once,
// runs over-threshold; a second kick beneath threshold builds deps
// but spends nothing; null deps are a silent no-op.
#[tokio::test]
async fn kick_builds_once_and_second_kick_is_noop() {
    let (app, _dir, data) = app_with(vec![], true).await;
    over_threshold_seed(&data, "chat_kick");
    let summarizer = Arc::new(TestSummarizer::new());
    let built = Arc::new(Mutex::new(0usize));
    let (s1, b1) = (summarizer.clone(), built.clone());
    app.kick_compaction("chat_kick", move |_app, _id| {
        *b1.lock().unwrap() += 1;
        Some(deps_of(s1, 40_000))
    });
    assert_eq!(*built.lock().unwrap(), 1, "deps built once");
    app.await_compaction("chat_kick").await;
    assert_eq!(summarizer.calls(), 1);
    assert!(active_compaction_of(load(&data, "chat_kick").messages()).is_some());

    let (s2, b2) = (summarizer.clone(), built.clone());
    app.kick_compaction("chat_kick", move |_app, _id| {
        *b2.lock().unwrap() += 1;
        Some(deps_of(s2, 40_000))
    });
    app.await_compaction("chat_kick").await;
    assert_eq!(
        *built.lock().unwrap(),
        2,
        "second kick builds its deps (the discovery step)"
    );
    assert_eq!(
        summarizer.calls(),
        1,
        "post-compaction record is under threshold — no run"
    );

    app.kick_compaction("chat_kick", |_app, _id| None);
    assert_eq!(summarizer.calls(), 1, "engineless build is a silent no-op");
}

// parity: compaction-service.test.ts:341-358 (prospective trigger) +
// chat-handler.ts:413-443 projectMessages — the send gate triggers on
// saved + about-to-append, but the cut/summary use saved history only.
#[tokio::test]
async fn gate_send_prospective_trigger_excludes_cargo() {
    let (app, _dir, data) = app_with(
        vec![step(vec![json!({"type": "text", "text": "hi"})])],
        true,
    )
    .await;
    set_threshold(&data, 40_000);
    // Saved alone: 4 × 28KB ≈ 28k tokens + system prompt < 40k.
    let seed: Vec<Value> = (1..=4).map(|i| big_user(&format!("s{i}"), 28)).collect();
    seed_chat(&data, "chat_send", seed.clone());
    let summarizer = Arc::new(TestSummarizer::new());
    app.set_compaction_summarizer(Some(summarizer.clone()));
    let mut rx = app.subscribe();

    let cargo = format!("PROSPECTIVE-CARGO {}", "y".repeat(80 * 1024));
    app.send_message("chat_send", cargo).await.unwrap();
    assert_eq!(settled(&mut rx, "chat_send").await, None, "turn settled");
    // The settle kick may legitimately fire a second summary post-turn
    // (the saved cargo is oversized); drain it before asserting.
    app.await_compaction("chat_send").await;

    assert!(
        summarizer.calls() >= 1,
        "prospective send crossed the threshold"
    );
    // The FIRST summary is the gate's (synchronous, pre-turn): it must
    // never carry the undelivered cargo.
    let prompts = summarizer.prompts();
    assert!(
        !prompts[0].contains("PROSPECTIVE-CARGO"),
        "undelivered cargo is never summarized by the gate"
    );
    let record = load(&data, "chat_send");
    let markers: Vec<&Value> = record
        .messages()
        .iter()
        .filter(|m| m["customType"] == "compaction")
        .collect();
    assert!(!markers.is_empty(), "marker landed");
    let gate_marker = markers[0];
    assert_eq!(
        gate_marker["details"]["firstKeptMessageId"], "s2",
        "cut from saved history only"
    );
    let marker_at = record
        .messages()
        .iter()
        .position(|m| m["id"] == gate_marker["id"])
        .unwrap();
    let user_at = record
        .messages()
        .iter()
        .position(|m| {
            m["content"]
                .as_str()
                .is_some_and(|c| c.contains("PROSPECTIVE-CARGO"))
        })
        .expect("user message saved");
    assert!(
        marker_at < user_at,
        "gate compaction lands before the write-ahead append"
    );
    assert_eq!(
        record.messages()[..4],
        seed[..],
        "saved prefix intact, marker after it"
    );
}

// parity: chat-handler.ts:431-438 (answer projection = saved +
// synthesized result) — the gate triggers on the prospective answer
// result but never summarizes it.
#[tokio::test]
async fn gate_answer_prospective_trigger_excludes_result() {
    let (app, _dir, data) = app_with(
        vec![step(vec![json!({"type": "text", "text": "Answered."})])],
        true,
    )
    .await;
    set_threshold(&data, 40_000);
    let recall = json!({"id": "a1", "role": "assistant",
        "content": [{"type": "text", "text": "Tell me about gravity."},
                    {"type": "toolCall", "id": "call_r1", "name": "recall",
                     "arguments": {"question": "Explain gravity in your own words."}}],
        "stopReason": "toolUse", "timestamp": 2});
    // Saved alone ≈ 28k tokens + system prompt < 40k; the 80KB answer
    // result (≈20k tokens) pushes the projection over.
    let seed = vec![
        big_user("s1", 28),
        recall,
        big_user("s2", 28),
        big_user("s3", 28),
        big_user("s4", 28),
    ];
    seed_chat(&data, "chat_answer", seed);
    let summarizer = Arc::new(TestSummarizer::new());
    app.set_compaction_summarizer(Some(summarizer.clone()));
    let mut rx = app.subscribe();

    let answer = QuestionAnswer {
        text: Some(format!("ANSWER-CARGO {}", "z".repeat(80 * 1024))),
        ..Default::default()
    };
    app.answer_question("chat_answer", "call_r1", answer)
        .await
        .unwrap();
    assert_eq!(
        settled(&mut rx, "chat_answer").await,
        None,
        "continuation turn settled"
    );
    app.await_compaction("chat_answer").await;

    assert!(
        summarizer.calls() >= 1,
        "prospective answer crossed the threshold"
    );
    let prompts = summarizer.prompts();
    assert!(
        !prompts[0].contains("ANSWER-CARGO"),
        "the synthesized result is never summarized by the gate"
    );
    let record = load(&data, "chat_answer");
    let markers: Vec<&Value> = record
        .messages()
        .iter()
        .filter(|m| m["customType"] == "compaction")
        .collect();
    assert!(!markers.is_empty(), "marker landed");
    let gate_marker = markers[0];
    let marker_at = record
        .messages()
        .iter()
        .position(|m| m["id"] == gate_marker["id"])
        .unwrap();
    let result_at = record
        .messages()
        .iter()
        .position(|m| m["toolCallId"] == "call_r1")
        .expect("answer result saved");
    assert!(
        marker_at < result_at,
        "answer result inserts post-gate, after the marker"
    );
}

// parity: chat-handler.ts:437-438 + retryDrops — retry projects saved
// MINUS the failed tail, so an as-is-over-threshold record whose tail
// is the failure does NOT trigger compaction at the gate.
#[tokio::test]
async fn gate_retry_projection_drops_failed_tail() {
    let (app, _dir, data) = app_with(
        vec![step(vec![json!({"type": "text", "text": "Retried."})])],
        true,
    )
    .await;
    set_threshold(&data, 40_000);
    let failed = json!({"id": "a_err", "role": "assistant",
        "content": [{"type": "text", "text": format!("FAILED-TAIL {}", "e".repeat(80 * 1024))}],
        "stopReason": "error", "errorMessage": "boom", "timestamp": 9});
    let seed: Vec<Value> = (1..=4)
        .map(|i| big_user(&format!("s{i}"), 28))
        .chain(std::iter::once(failed))
        .collect();
    seed_chat(&data, "chat_retry", seed);
    let summarizer = Arc::new(TestSummarizer::new());
    app.set_compaction_summarizer(Some(summarizer.clone()));
    let mut rx = app.subscribe();

    app.retry("chat_retry").await.unwrap();
    assert_eq!(
        settled(&mut rx, "chat_retry").await,
        None,
        "retry turn settled"
    );
    // The settle kick may fire post-turn on the as-is record (failed
    // tail still on disk) — that is TS law, not a gate trigger. The
    // discriminator is POSITION: a gate marker would land before the
    // retry turn's reply; a kick marker lands after it.
    app.await_compaction("chat_retry").await;
    let record = load(&data, "chat_retry");
    let reply_at = record
        .messages()
        .iter()
        .rposition(|m| m["content"].to_string().contains("Retried."))
        .expect("retry reply saved");
    for m in record.messages() {
        if m["customType"] == "compaction" {
            let at = record
                .messages()
                .iter()
                .position(|x| x["id"] == m["id"])
                .unwrap();
            assert!(
                at > reply_at,
                "no gate marker before the reply (kick-only markers land after)"
            );
        }
    }
    assert!(
        summarizer.calls() <= 1,
        "at most the post-turn kick summarizes: {:?}",
        summarizer.prompts().len()
    );
}

// parity: compaction.ts:100-125 + chat-handler.ts:403-412 — a marker
// seeded by hand (legacy record) reads through the view dividers; the
// active marker is the newest regardless of position.
#[test]
fn seeded_marker_shape_round_trips() {
    let kept = big_user("kept", 1);
    let details = CompactionDetails {
        first_kept_message_id: "kept".into(),
        tokens_before: 150_000.0,
        model: Some("faux:test".into()),
        at: "2026-10-05T00:00:00.000Z".into(),
        extra: Default::default(),
    };
    let marker = new_compaction_marker("Prior summary.", &details);
    let msgs = vec![big_user("old", 1), kept, marker];
    let active = active_compaction_of(&msgs).unwrap();
    assert_eq!(active["details"]["firstKeptMessageId"], "kept");
    assert!(active["content"]
        .as_str()
        .unwrap()
        .starts_with(COMPACTED_HISTORY_HEADER));
}

// ─── B3: the production Pi-backed summarizer ────────────────────────────────

// parity: compaction.ts:92-93 (stopReason "length" throws the exact
// incomplete-summary error) + :248,298 events — the failed run leaves
// the record byte-identical; a growth pass + a complete summary then
// commits, and the incomplete text never lands anywhere.
#[tokio::test]
async fn production_length_stop_leaves_record_untouched_then_complete_commits() {
    let (app, _dir, data) = app_with(vec![], true).await;
    let seed = over_threshold_seed(&data, "chat_prod_len");
    let before = record_json(&data, "chat_prod_len");
    let pi = production_pi().await;
    let mut rx = app.subscribe();

    let length_deps = deps_with_production(
        pi.clone(),
        faux_script("INCOMPLETE SUMMARY: cut off midway", Some("length"), None),
        40_000,
    );
    app.kick_compaction("chat_prod_len", move |_app, _id| Some(length_deps));
    app.await_compaction("chat_prod_len").await;
    assert_eq!(
        compaction_events(&mut rx, "chat_prod_len").await,
        ["true", "false"],
        "length-stop run still brackets with CompactionChanged"
    );
    assert_eq!(
        record_json(&data, "chat_prod_len"),
        before,
        "length-stop leaves the record byte-identical"
    );
    assert!(active_compaction_of(load(&data, "chat_prod_len").messages()).is_none());

    // Growth: more oversized history lands, then a complete summary
    // run commits exactly one marker carrying the complete text.
    {
        let mut record = load(&data, "chat_prod_len");
        record.messages_mut().push(big_user("growth1", 100));
        record.messages_mut().push(big_user("growth2", 100));
        store(&data).save(&record).unwrap();
    }
    let complete_deps = deps_with_production(
        pi,
        faux_script(
            "COMPLETE SUMMARY: the learner covered growth topics.",
            None,
            None,
        ),
        40_000,
    );
    app.kick_compaction("chat_prod_len", move |_app, _id| Some(complete_deps));
    app.await_compaction("chat_prod_len").await;
    assert_eq!(
        compaction_events(&mut rx, "chat_prod_len").await,
        ["true", "record", "false"]
    );
    let record = load(&data, "chat_prod_len");
    let marker = active_compaction_of(record.messages())
        .expect("complete summary commits a marker")
        .clone();
    assert!(marker["content"]
        .as_str()
        .unwrap()
        .contains("COMPLETE SUMMARY"));
    let saved = record_json(&data, "chat_prod_len");
    assert!(
        !saved.contains("INCOMPLETE"),
        "the length-truncated text never persists"
    );
    assert_eq!(
        record.messages()[..seed.len()],
        seed[..],
        "seed prefix intact"
    );
    let turns = record.0["turns"].as_array().expect("turns log");
    assert!(turns.iter().any(|t| t["messageId"] == marker["id"]));
}

// parity: pi-run.ts:140,171 (`errorMessage` throws) + compaction.ts:
// 292-296 (failure leaves the record untouched; the gate re-arms) —
// a provider-error summary writes no marker and no usage.
#[tokio::test]
async fn production_error_message_leaves_record_untouched() {
    let (app, _dir, data) = app_with(vec![], true).await;
    over_threshold_seed(&data, "chat_prod_err");
    let before = record_json(&data, "chat_prod_err");
    let pi = production_pi().await;
    let mut rx = app.subscribe();

    let deps = deps_with_production(
        pi,
        faux_script(
            "partial summary text",
            Some("error"),
            Some("provider exploded while summarizing"),
        ),
        40_000,
    );
    app.kick_compaction("chat_prod_err", move |_app, _id| Some(deps));
    app.await_compaction("chat_prod_err").await;
    assert_eq!(
        compaction_events(&mut rx, "chat_prod_err").await,
        ["true", "false"]
    );
    assert_eq!(
        record_json(&data, "chat_prod_err"),
        before,
        "error summary leaves the record untouched"
    );
    let record = load(&data, "chat_prod_err");
    assert!(active_compaction_of(record.messages()).is_none());
    assert!(record
        .0
        .get("turns")
        .is_none_or(|t| t.as_array().is_some_and(Vec::is_empty)));
    assert!(!app.compaction_in_flight("chat_prod_err"), "gate released");
}

// parity: compaction.ts:250 (production default summarizer) +
// chat-handler.ts gate wiring — NOT injected: App::start's slot
// production summarizer runs at the turn-start gate, spends the
// queued summary script, and the turn then spends the next one.
// Usage keys to the marker with the ?? 0 defaults (compaction.ts:
// 284-285 — faux usage reports neither field).
#[tokio::test]
async fn production_gate_summarizer_spends_summary_script_then_turn() {
    let (app, _dir, data) = app_with(
        vec![
            faux_script(
                "COMPLETE SUMMARY: production gate summary of the span.",
                None,
                None,
            ),
            step(vec![
                json!({"type": "text", "text": "Turn reply after compaction."}),
            ]),
        ],
        true,
    )
    .await;
    set_threshold(&data, 40_000);
    let seed = over_threshold_seed(&data, "chat_prod_gate");
    // No set_compaction_summarizer: the App::start production slot.
    let mut rx = app.subscribe();
    let mut flags_rx = app.subscribe();

    app.send_message("chat_prod_gate", "hi, continue please".into())
        .await
        .unwrap();
    assert_eq!(
        settled(&mut rx, "chat_prod_gate").await,
        None,
        "turn settled"
    );
    app.await_compaction("chat_prod_gate").await;

    // Gate CompactionChanged bracket, exactly one run.
    let mut flags = Vec::new();
    while let Ok(event) = flags_rx.try_recv() {
        if let AppEvent::CompactionChanged { chat_id, running } = event {
            if chat_id == "chat_prod_gate" {
                flags.push(running);
            }
        }
    }
    assert_eq!(flags, [true, false], "one gate compaction run");

    let record = load(&data, "chat_prod_gate");
    let marker = active_compaction_of(record.messages())
        .expect("gate marker landed")
        .clone();
    assert!(marker["content"]
        .as_str()
        .unwrap()
        .contains("COMPLETE SUMMARY: production gate summary"));
    assert_eq!(marker["details"]["model"], "faux:faux");
    assert_eq!(
        record.messages()[..seed.len()],
        seed[..],
        "seed prefix intact"
    );
    // The marker lands before the write-ahead learner message.
    let marker_at = record
        .messages()
        .iter()
        .position(|m| m["id"] == marker["id"])
        .unwrap();
    assert_eq!(
        marker_at,
        seed.len(),
        "gate marker after saved history only"
    );

    // Money channel: entry keyed by the marker, mapped usage with
    // the ?? 0 defaults persisted (faux reports neither field).
    let turns = record.0["turns"].as_array().expect("turns log");
    let entry = turns
        .iter()
        .find(|t| t["messageId"] == marker["id"])
        .expect("summary usage keyed by marker");
    assert_eq!(entry["model"], "faux:faux");
    let steps = entry["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 1);
    assert!(
        steps[0]["inputTokens"].is_number(),
        "input mapped: {}",
        steps[0]
    );
    assert!(steps[0]["outputTokens"].is_number());
    assert!(steps[0]["cacheReadTokens"].is_number());
    assert!(steps[0]["cacheWriteTokens"].is_number());
    assert_eq!(steps[0]["cacheWrite1hTokens"], 0, "cacheWrite1h ?? 0");
    assert_eq!(steps[0]["reasoningTokens"], 0, "reasoning ?? 0");

    // The turn spent the SECOND script (the summarizer consumed the
    // first — no replay of the summary text as the reply), and the
    // shared faux queue is drained.
    let wire = serde_json::to_string(record.messages()).unwrap();
    assert!(wire.contains("Turn reply after compaction."));
    let queue = app.config().faux_scripts.clone().expect("faux queue");
    assert!(
        queue.lock().unwrap().is_empty(),
        "both scripts spent: summary first, turn second"
    );
}

// parity: learnharness/src/server/compaction.ts:291 — spec 03 §2.3.
// The compaction settle emits the distinct `RecordChanged` bus event
// (D89) after the marker write and before `compaction-changed
// {running:false}`; a failed compaction emits neither.
#[tokio::test]
async fn settle_emits_record_changed_before_running_false() {
    let (app, _dir, data) = app_with(vec![], true).await;
    over_threshold_seed(&data, "chat_record");
    let summarizer = Arc::new(TestSummarizer::new());
    let mut rx = app.subscribe();
    app.ensure_compacted(deps_of(summarizer.clone(), 40_000), "chat_record")
        .await;

    let mut shape: Vec<String> = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!remain.is_zero(), "never saw compaction-changed false");
        match tokio::time::timeout(remain, rx.recv()).await {
            Ok(Ok(AppEvent::CompactionChanged { chat_id, running }))
                if chat_id == "chat_record" =>
            {
                shape.push(if running {
                    "true".into()
                } else {
                    "false".into()
                });
                if !running {
                    break;
                }
            }
            Ok(Ok(AppEvent::RecordChanged { chat_id })) if chat_id == "chat_record" => {
                shape.push("record-changed".into())
            }
            Ok(Ok(_)) => {}
            Ok(Err(_)) => break,
            Err(_) => break,
        }
    }
    assert_eq!(shape, ["true", "record-changed", "false"]);
}
