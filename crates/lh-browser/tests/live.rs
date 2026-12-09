//! Live CDP tests against the system Chrome/Chromium.
//!
//! Gated twice: `#[ignore]` (not run by the default suite) and an
//! `LH_BROWSER_LIVE=1` env check inside each test. Run with:
//! `LH_BROWSER_LIVE=1 cargo test -p lh-browser -- --ignored --nocapture`
//!
//! Parity: `learnharness/src/agent/subagents/headless.ts` `runDemoOnPage`
//! (:374-422) and the isolation guarantees of
//! `learnharness/tests/headless-isolation.test.ts`.

use lh_browser::{DemoVerifier, RunDemoOptions, SystemChromeVerifier};

fn live_verifier() -> Option<SystemChromeVerifier> {
    if std::env::var("LH_BROWSER_LIVE").ok().as_deref() != Some("1") {
        eprintln!("skipping: LH_BROWSER_LIVE is not set");
        return None;
    }
    Some(SystemChromeVerifier::new())
}

fn opts(settle_ms: u64) -> RunDemoOptions {
    RunDemoOptions {
        settle_ms,
        probe: None,
    }
}

#[tokio::test]
#[ignore = "live browser test; run with LH_BROWSER_LIVE=1 cargo test -p lh-browser -- --ignored"]
async fn clean_page_is_ok() {
    let Some(v) = live_verifier() else { return };
    eprintln!("exe: {:?}", v.unavailable_reason());
    let r = v
        .run_demo("<p>hi</p><script>console.log('fine')</script>", opts(200))
        .await
        .expect("run_demo");
    assert!(r.ok, "expected clean run, got {r:?}");
    assert!(!r.probed);
    assert_eq!(r.probe_result, None);
}

#[tokio::test]
#[ignore = "live browser test; run with LH_BROWSER_LIVE=1 cargo test -p lh-browser -- --ignored"]
async fn console_error_is_captured() {
    let Some(v) = live_verifier() else { return };
    let r = v
        .run_demo(
            "<script>console.error('boom console', 42)</script>",
            opts(200),
        )
        .await
        .expect("run_demo");
    assert!(!r.ok);
    assert!(
        r.console_errors.iter().any(|e| e.contains("boom console")),
        "console_errors: {:?}",
        r.console_errors
    );
    eprintln!("console_errors: {:?}", r.console_errors);
}

#[tokio::test]
#[ignore = "live browser test; run with LH_BROWSER_LIVE=1 cargo test -p lh-browser -- --ignored"]
async fn uncaught_throw_is_page_error() {
    let Some(v) = live_verifier() else { return };
    let r = v
        .run_demo("<script>throw new Error('boom page')</script>", opts(200))
        .await
        .expect("run_demo");
    assert!(!r.ok);
    assert!(
        r.page_errors.iter().any(|e| e.contains("boom page")),
        "page_errors: {:?}",
        r.page_errors
    );
    eprintln!("page_errors: {:?}", r.page_errors);
}

#[tokio::test]
#[ignore = "live browser test; run with LH_BROWSER_LIVE=1 cargo test -p lh-browser -- --ignored"]
async fn failed_request_is_captured() {
    let Some(v) = live_verifier() else { return };
    let r = v
        .run_demo("<img src=\"http://127.0.0.1:1/x.png\">", opts(300))
        .await
        .expect("run_demo");
    assert!(!r.ok);
    assert!(
        r.failed_requests
            .iter()
            .any(|f| f.contains("http://127.0.0.1:1/x.png")),
        "failed_requests: {:?}",
        r.failed_requests
    );
    eprintln!("failed_requests: {:?}", r.failed_requests);
}

#[tokio::test]
#[ignore = "live browser test; run with LH_BROWSER_LIVE=1 cargo test -p lh-browser -- --ignored"]
async fn probe_returns_value() {
    let Some(v) = live_verifier() else { return };
    let r = v
        .run_demo(
            "<p id=\"x\">probe-me</p>",
            RunDemoOptions {
                settle_ms: 100,
                probe: Some("document.getElementById('x').textContent".into()),
            },
        )
        .await
        .expect("run_demo");
    assert!(r.ok, "expected clean run, got {r:?}");
    assert!(r.probed);
    assert_eq!(r.probe_result, Some(serde_json::json!("probe-me")));
}

#[tokio::test]
#[ignore = "live browser test; run with LH_BROWSER_LIVE=1 cargo test -p lh-browser -- --ignored"]
async fn probe_throw_is_probe_failed_page_error() {
    let Some(v) = live_verifier() else { return };
    let r = v
        .run_demo(
            "<p>x</p>",
            RunDemoOptions {
                settle_ms: 100,
                probe: Some("(() => { throw new Error('probe boom'); })()".into()),
            },
        )
        .await
        .expect("run_demo");
    assert!(!r.ok);
    assert!(r.probed, "probed must be true even when the probe throws");
    assert_eq!(r.probe_result, None);
    assert!(
        r.page_errors
            .iter()
            .any(|e| e.contains("probe failed:") && e.contains("probe boom")),
        "page_errors: {:?}",
        r.page_errors
    );
    eprintln!("page_errors: {:?}", r.page_errors);
}

#[tokio::test]
#[ignore = "live browser test; run with LH_BROWSER_LIVE=1 cargo test -p lh-browser -- --ignored"]
async fn file_scheme_request_is_aborted() {
    let Some(v) = live_verifier() else { return };
    let r = v
        .run_demo("<script src=\"file:///etc/passwd\"></script>", opts(300))
        .await
        .expect("run_demo");
    assert!(!r.ok, "file:// load must not be ok: {r:?}");
    assert!(
        r.failed_requests
            .iter()
            .any(|f| f.contains("file:///etc/passwd")),
        "failed_requests: {:?}",
        r.failed_requests
    );
    eprintln!("failed_requests: {:?}", r.failed_requests);
}

/// setContent spike evidence (Batch V2): the document loaded via
/// evaluated `document.open/write/close` on `about:blank` reports an
/// opaque origin (`"null"`), `about:blank` href and baseURI — the same
/// isolation TS relies on (headless.ts:311-315).
#[tokio::test]
#[ignore = "live browser test; run with LH_BROWSER_LIVE=1 cargo test -p lh-browser -- --ignored"]
async fn origin_probe() {
    let Some(v) = live_verifier() else { return };
    let r = v
        .run_demo(
            "<p>x</p>",
            RunDemoOptions {
                settle_ms: 100,
                probe: Some(
                    "location.origin + '|' + document.baseURI + '|' + location.href".into(),
                ),
            },
        )
        .await
        .expect("run_demo");
    eprintln!("origin probe result: {:?}", r.probe_result);
    assert_eq!(
        r.probe_result,
        Some(serde_json::json!("null|about:blank|about:blank"))
    );
}

#[tokio::test]
#[ignore = "live browser test; run with LH_BROWSER_LIVE=1 cargo test -p lh-browser -- --ignored"]
async fn session_is_reused_and_document_reset_between_runs() {
    let Some(v) = live_verifier() else { return };
    let first = v
        .run_demo(
            "<script>window.__demoMark = 'first'</script><p>one</p>",
            RunDemoOptions {
                settle_ms: 100,
                probe: Some("typeof window.__demoMark".into()),
            },
        )
        .await
        .expect("first run");
    assert!(first.ok, "first: {first:?}");
    assert_eq!(first.probe_result, Some(serde_json::json!("string")));

    // Same verifier/session: the second run starts from about:blank
    // again, so the first document's globals are gone.
    let second = v
        .run_demo(
            "<p>two</p>",
            RunDemoOptions {
                settle_ms: 100,
                probe: Some("typeof window.__demoMark".into()),
            },
        )
        .await
        .expect("second run");
    assert!(second.ok, "second: {second:?}");
    assert_eq!(second.probe_result, Some(serde_json::json!("undefined")));
}
