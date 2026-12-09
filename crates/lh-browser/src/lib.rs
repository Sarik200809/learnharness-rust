//! Thin CDP demo verifier over a system Chrome/Chromium.
//!
//! Parity: `learnharness/src/agent/subagents/headless.ts` (`runDemo`,
//! `loadIsolatedPage`, `resolveChromeExecutablePath`, `DemoRunResult`,
//! `RunDemoOptions`) — see `spec/07-architecture.md` (lh-browser row) and
//! `PORT-PLAN.md` "Demo/visual design (09 Dec 2026)".
//!
//! Delegated defaults for this batch (Batch V2):
//! - System Chrome/Chromium only: there is no Electron browser-service
//!   helper in the Rust app, so the TS helper-first resolution collapses
//!   to [`find_browser_exe`] (CHROME_PATH, then absolute install paths;
//!   never a PATH search). The unavailable wording is new accordingly
//!   (deviation recorded by the coordinator).
//! - One persistent, lazy browser process with one page target; runs are
//!   serialized behind a lock, exactly like the TS helper queue.
//! - The document is loaded in memory on `about:blank` (opaque origin)
//!   with a Fetch-domain scheme filter aborting everything but
//!   http/https/data/blob/about, mirroring `loadIsolatedPage`.
//! - If retiring a run's document fails, the whole browser session is
//!   killed (TS: `IsolatedPageCleanupError` discards the helper).

mod chrome;
pub mod discovery;
pub mod fake;
mod format;

pub use chrome::SystemChromeVerifier;
pub use discovery::{default_candidates, find_browser_exe, find_browser_exe_with};
pub use format::{
    format_console_args, format_exception, is_allowed_scheme, is_isolated_page_request_allowed,
    parse_version_response,
};

use serde_json::Value;

/// Why verification is unavailable, when no system Chrome/Chromium exists.
/// Mirrors the TS `NO_CHROME_MESSAGE` law (headless.ts:127-130) with the
/// Electron-helper clause removed (no helper exists in Rust) and Chromium
/// added to the install advice.
pub const UNAVAILABLE_MESSAGE: &str = "No render engine available: no system Chrome/Chromium was found. Install Google Chrome or Chromium, or set CHROME_PATH to a Chrome/Chromium binary. (Verification is mandatory — demos are never delivered untested.)";

/// Errors from a demo verification run.
///
/// Parity: `learnharness/src/agent/subagents/headless.ts` — launch/connect
/// failures throw; a load failure does not (it lands in `pageErrors`);
/// `IsolatedPageCleanupError` ("Could not retire the untrusted browser
/// document") is the one cleanup error that propagates.
#[derive(Debug, thiserror::Error)]
pub enum BrowserError {
    /// No usable browser executable was found ([`UNAVAILABLE_MESSAGE`]).
    #[error("{0}")]
    Unavailable(String),
    /// The browser process could not be spawned or reached over HTTP/WS.
    #[error("failed to launch browser: {0}")]
    Launch(String),
    /// A CDP command failed at the protocol level.
    #[error("CDP protocol error: {0}")]
    Protocol(String),
    /// The untrusted document could not be retired; the session was killed.
    #[error("Could not retire the untrusted browser document")]
    Cleanup,
}

/// Options for one demo run. Mirrors TS `RunDemoOptions` (headless.ts:36-42).
#[derive(Debug, Clone, PartialEq)]
pub struct RunDemoOptions {
    /// How long to let the page settle before probing — default 2000 ms.
    pub settle_ms: u64,
    /// Optional JS expression evaluated in the page after settling; its
    /// value is returned so the builder can assert on internal state.
    pub probe: Option<String>,
}

impl Default for RunDemoOptions {
    fn default() -> Self {
        Self {
            settle_ms: 2000,
            probe: None,
        }
    }
}

/// Result of one demo run. Mirrors TS `DemoRunResult` (headless.ts:23-34):
/// `ok` is true exactly when all three error lists are empty. `probed` is
/// true whenever a probe was requested — even when the probe threw (the
/// failure is then in `page_errors` as `probe failed: …`, and
/// `probe_result` stays `None`, as is also the case when a probe succeeds
/// with the JS value `undefined`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DemoRunResult {
    /// console.error / console messages of type "error".
    pub console_errors: Vec<String>,
    /// Uncaught exceptions (window.onerror / unhandled rejections), probe
    /// failures, and load failures.
    pub page_errors: Vec<String>,
    /// Network requests that failed (`"{url} ({errorText})"`).
    pub failed_requests: Vec<String>,
    /// Value of the probe expression when requested and it produced a
    /// (serializable) value.
    pub probe_result: Option<Value>,
    /// True when a probe was requested, whatever its outcome.
    pub probed: bool,
    /// True when nothing above recorded anything.
    pub ok: bool,
}

impl DemoRunResult {
    /// Build a result, computing `ok` the TS way (headless.ts:420).
    pub fn new(
        console_errors: Vec<String>,
        page_errors: Vec<String>,
        failed_requests: Vec<String>,
        probe_result: Option<Value>,
        probed: bool,
    ) -> Self {
        let ok = console_errors.is_empty() && page_errors.is_empty() && failed_requests.is_empty();
        Self {
            console_errors,
            page_errors,
            failed_requests,
            probe_result,
            probed,
            ok,
        }
    }
}

/// The demo-verification seam. Mirrors the TS `HeadlessApi` demo slice
/// (`available` / `unavailableReason` / `runDemo`, headless.ts:76-87)
/// minus SVG/PDF rendering (native in lh-media).
#[async_trait::async_trait]
pub trait DemoVerifier: Send + Sync {
    /// Why verification is unavailable, or `None` when it can run.
    /// Cheap existence check only (TS `available()` semantics, headless.ts:15-17):
    /// finding an executable does not prove it launches.
    fn unavailable_reason(&self) -> Option<String>;

    /// Execute `html` in an isolated page, capture errors, optionally probe.
    async fn run_demo(
        &self,
        html: &str,
        opts: RunDemoOptions,
    ) -> Result<DemoRunResult, BrowserError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    // parity: learnharness/src/agent/subagents/headless.ts:415-421 — ok computation.
    #[test]
    fn ok_requires_all_three_lists_empty() {
        let ok = DemoRunResult::new(vec![], vec![], vec![], None, false);
        assert!(ok.ok);
        assert!(!DemoRunResult::new(vec!["c".into()], vec![], vec![], None, false).ok);
        assert!(!DemoRunResult::new(vec![], vec!["p".into()], vec![], None, false).ok);
        assert!(!DemoRunResult::new(vec![], vec![], vec!["f".into()], None, false).ok);
    }

    // parity: headless.ts:395-402 — probed is set even when the probe throws,
    // and a probe failure lands in pageErrors as "probe failed: …". The
    // throwing path itself is exercised by the live tests; here we pin the
    // resulting shape.
    #[test]
    fn probed_result_shape_after_failed_probe() {
        let r = DemoRunResult::new(
            vec![],
            vec!["probe failed: Error: boom".into()],
            vec![],
            None,
            true,
        );
        assert!(r.probed);
        assert_eq!(r.probe_result, None);
        assert!(!r.ok);
    }

    #[test]
    fn default_settle_is_2000ms() {
        // parity: headless.ts:375 — `opts.settleMs ?? 2000`.
        assert_eq!(RunDemoOptions::default().settle_ms, 2000);
    }

    #[test]
    fn unavailable_message_keeps_mandatory_parenthetical() {
        // parity: headless.ts:127-130 (TS law kept with the new wording,
        // deviation recorded by the coordinator).
        assert!(UNAVAILABLE_MESSAGE
            .ends_with("(Verification is mandatory — demos are never delivered untested.)"));
        assert!(UNAVAILABLE_MESSAGE.contains("CHROME_PATH"));
    }
}
