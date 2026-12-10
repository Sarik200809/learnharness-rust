//! Events-bus parity (D84/D89): `sources-changed` on organization
//! writes and the DELETE-route `finally` triple
//! (`sources-changed` + `chats-changed` + `activity-changed`).
//! parity: learnharness/src/store/source-organization.ts:28,
//! learnharness/app/api/graph/sources/route.ts:18 — spec 03 §2.2-2.3.
//! No network, no real keys: a bare `App` over a temp data dir.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lh_pi_client::SidecarConfig;
use lh_server::{App, AppConfig, AppEvent};
use serde_json::json;

async fn bare_app() -> (App, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let config = AppConfig {
        data_dir: dir.path().join("data"),
        auth_file: dir.path().join("auth.json"),
        sidecar: SidecarConfig::discover(),
        faux_scripts: Some(Arc::new(Mutex::new(VecDeque::new()))),
        job_faux_scripts: None,
        enable_compaction: true,
        enable_extraction: true,
        prepare_stages: None,
    };
    (App::start(config).await.expect("start"), dir)
}

async fn next_matching(
    rx: &mut tokio::sync::broadcast::Receiver<AppEvent>,
    what: &str,
) -> AppEvent {
    tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
        .expect("broadcast open")
}

// parity: learnharness/src/store/source-organization.ts:28 — every
// organization write emits `sources-changed` post-write.
#[tokio::test]
async fn org_change_emits_sources_changed() {
    let (app, _dir) = bare_app().await;
    let mut rx = app.subscribe();
    let outcome = app
        .source_directory_change(&json!({"action": "create-folder", "name": "X", "parentId": null}))
        .await
        .expect("create-folder succeeds");
    assert!(outcome.created_folder_id.is_some());
    match next_matching(&mut rx, "sources-changed").await {
        AppEvent::SourcesChanged => {}
        other => panic!("expected SourcesChanged, got {other:?}"),
    }
}

// parity: learnharness/app/api/graph/sources/route.ts:18 and
// .../folders/[id]/route.ts:22 — the DELETE finally emits
// sources-changed, chats-changed, activity-changed in that order.
#[tokio::test]
async fn deletion_finally_emits_triple_in_ts_order() {
    let (app, _dir) = bare_app().await;
    let mut rx = app.subscribe();
    app.emit_deletion_finally_events();
    for expected in ["sources", "chats", "activity"] {
        let got = next_matching(&mut rx, expected).await;
        match (expected, got) {
            ("sources", AppEvent::SourcesChanged) => {}
            ("chats", AppEvent::ChatsChanged) => {}
            ("activity", AppEvent::ActivityChanged) => {}
            (want, other) => panic!("expected {want} event, got {other:?}"),
        }
    }
}
