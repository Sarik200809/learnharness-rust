//! Scripted [`crate::DemoVerifier`] for downstream (lh-server) tests.
//!
//! Parity: the TS test seam `headlessOverride` (headless.ts:19-21, 89-94)
//! — tests inject a fake so nothing touches a real browser. Hidden from
//! docs; the type is public so other crates' tests can use it.

use crate::{BrowserError, DemoRunResult, DemoVerifier, RunDemoOptions};
use std::sync::Mutex;

/// One recorded fake run.
#[derive(Debug, Clone, PartialEq)]
pub struct FakeCall {
    pub html: String,
    pub settle_ms: u64,
    pub probe: Option<String>,
}

/// A scripted verifier: returns a preset result (or a preset protocol
/// error) and records every call.
#[derive(Debug)]
pub struct FakeVerifier {
    result: DemoRunResult,
    error: Option<String>,
    calls: Mutex<Vec<FakeCall>>,
}

impl FakeVerifier {
    /// Returns `result` for every run.
    pub fn new(result: DemoRunResult) -> Self {
        Self {
            result,
            error: None,
            calls: Mutex::new(Vec::new()),
        }
    }

    /// Returns an ok result (no errors, not probed) for every run.
    pub fn ok() -> Self {
        Self::new(DemoRunResult {
            ok: true,
            ..DemoRunResult::default()
        })
    }

    /// Fails every run with `BrowserError::Protocol(message)`.
    pub fn failing(message: impl Into<String>) -> Self {
        let mut v = Self::ok();
        v.error = Some(message.into());
        v
    }

    /// Every run recorded so far, in order.
    pub fn calls(&self) -> Vec<FakeCall> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl DemoVerifier for FakeVerifier {
    fn unavailable_reason(&self) -> Option<String> {
        None
    }

    async fn run_demo(
        &self,
        html: &str,
        opts: RunDemoOptions,
    ) -> Result<DemoRunResult, BrowserError> {
        self.calls.lock().unwrap().push(FakeCall {
            html: html.to_string(),
            settle_ms: opts.settle_ms,
            probe: opts.probe.clone(),
        });
        match &self.error {
            Some(e) => Err(BrowserError::Protocol(e.clone())),
            None => Ok(self.result.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn fake_records_calls_and_returns_preset() {
        let preset = DemoRunResult::new(vec!["c".into()], vec![], vec![], Some(json!(42)), true);
        let fake = FakeVerifier::new(preset.clone());
        assert_eq!(fake.unavailable_reason(), None);
        let got = fake
            .run_demo(
                "<p>x</p>",
                RunDemoOptions {
                    settle_ms: 5,
                    probe: Some("1+1".into()),
                },
            )
            .await
            .unwrap();
        assert_eq!(got, preset);
        assert_eq!(
            fake.calls(),
            vec![FakeCall {
                html: "<p>x</p>".into(),
                settle_ms: 5,
                probe: Some("1+1".into()),
            }]
        );
    }

    #[tokio::test]
    async fn fake_failing_returns_protocol_error() {
        let fake = FakeVerifier::failing("nope");
        let err = fake
            .run_demo("<p>x</p>", RunDemoOptions::default())
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "CDP protocol error: nope");
    }
}
