//! Web-subscription control routes — desktop-owned mode only.
//! parity: `app/api/subscriptions/route.ts`,
//! `app/api/subscriptions/browser/route.ts` →
//! `src/server/web-subscription-http.ts:18-61` — spec 03 Appendix A.
//!
//! TS `webSubscriptionsEnabled()` (`src/agent/subscription-runtime.ts:
//! 15-17`) is `LH_DESKTOP_SERVER !== "1" && !LH_DESKTOP_API_SECRET &&
//! !!runtime().request`, where the runtime request is configured by
//! the web-subscription owner (`configureWebSubscriptionRuntime`,
//! `src/server/web-subscriptions.ts:121`). The Rust port has no
//! subscription cycle and configures no such runtime/owner anywhere
//! in `lh-server`, so the enabled branch (authorized status/control
//! and one-use browser actions) is unreachable here: every method
//! answers the desktop-owned 404s with the TS header set. This is
//! the wave's delegated default (PORT-PLAN, Wave H3/H5: "subscriptions
//! keep the desktop-owned-mode unavailable shapes (no subscription
//! cycle yet, D14 family)") — see the deviation note in the report.

use axum::extract::State;
use axum::http::{header, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use serde_json::json;

use crate::HttpState;

const CONTROLS_UNAVAILABLE: &str =
    "Web subscription controls are unavailable in desktop-owned mode.";
const BROWSER_UNAVAILABLE: &str = "Unavailable.";

/// TS `HEADERS` (`web-subscription-http.ts:9`): every response from
/// both handlers carries exactly this set.
fn unavailable(message: &str) -> Response {
    (
        StatusCode::NOT_FOUND,
        [
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (
                HeaderName::from_static("referrer-policy"),
                HeaderValue::from_static("no-referrer"),
            ),
            (
                HeaderName::from_static("x-content-type-options"),
                HeaderValue::from_static("nosniff"),
            ),
        ],
        Json(json!({ "error": message })),
    )
        .into_response()
}

fn controls_unavailable() -> Response {
    unavailable(CONTROLS_UNAVAILABLE)
}

fn browser_unavailable() -> Response {
    unavailable(BROWSER_UNAVAILABLE)
}

/// `GET /api/subscriptions` — parity: `subscriptionControlsResponse`
/// GET arm (`web-subscription-http.ts:19` desktop-owned refusal).
pub async fn get_subscriptions(State(_state): State<HttpState>) -> Response {
    controls_unavailable()
}

/// `POST /api/subscriptions` — parity: `subscriptionControlsResponse`
/// POST arm (same desktop-owned refusal precedes any body work).
pub async fn post_subscriptions(State(_state): State<HttpState>) -> Response {
    controls_unavailable()
}

/// `GET /api/subscriptions/browser` — parity:
/// `subscriptionBrowserResponse` (`web-subscription-http.ts:53`
/// desktop-owned refusal).
pub async fn get_subscription_browser(State(_state): State<HttpState>) -> Response {
    browser_unavailable()
}

/// `POST /api/subscriptions/browser` — parity:
/// `subscriptionBrowserResponse` POST arm (same refusal).
pub async fn post_subscription_browser(State(_state): State<HttpState>) -> Response {
    browser_unavailable()
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use axum::body::{to_bytes, Body};
    use axum::http::{HeaderMap, Request, StatusCode};
    use axum::routing::get;
    use axum::Router;
    use lh_pi_client::SidecarConfig;
    use lh_pi_protocol::FauxScript;
    use lh_server::{App, AppConfig};
    use serde_json::{json, Value};
    use tower::ServiceExt;

    use super::*;
    use crate::{GuardConfig, HttpState};

    async fn test_app() -> (App, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let config = AppConfig {
            data_dir: dir.path().join("data"),
            auth_file: dir.path().join("auth.json"),
            sidecar: SidecarConfig::discover(),
            faux_scripts: Some(Arc::new(Mutex::new(VecDeque::<FauxScript>::new()))),
            job_faux_scripts: None,
            enable_compaction: true,
            enable_extraction: true,
            prepare_stages: None,
        };
        (App::start(config).await.expect("start"), dir)
    }

    fn router(app: &App, guard: GuardConfig) -> Router {
        Router::new()
            .route(
                "/subscriptions",
                get(get_subscriptions).post(post_subscriptions),
            )
            .route(
                "/subscriptions/browser",
                get(get_subscription_browser).post(post_subscription_browser),
            )
            .with_state(HttpState::new(app.clone()).with_guard(guard))
    }

    fn request(method: &str, path: &str) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(format!("http://localhost{path}"))
            .body(Body::empty())
            .unwrap()
    }

    async fn call_json(router: Router, req: Request<Body>) -> (StatusCode, HeaderMap, Value) {
        let response = router.oneshot(req).await.unwrap();
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, 1 << 20).await.unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (parts.status, parts.headers, value)
    }

    fn assert_ts_headers(headers: &HeaderMap) {
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(headers["referrer-policy"], "no-referrer");
        assert_eq!(headers["x-content-type-options"], "nosniff");
    }

    // parity: web-subscription-http.ts:19 — desktop-owned controls
    // refusal (both methods, exact string + header set).
    #[tokio::test]
    async fn controls_desktop_owned_404_shapes_and_headers() {
        let (app, _dir) = test_app().await;
        // Desktop-owned: per-launch secret present (TS
        // LH_DESKTOP_API_SECRET set => webSubscriptionsEnabled false).
        let r = router(&app, GuardConfig::desktop("s".repeat(64)));
        for method in ["GET", "POST"] {
            let (status, headers, value) =
                call_json(r.clone(), request(method, "/subscriptions")).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method}: {value}");
            assert_eq!(
                value,
                json!({ "error": "Web subscription controls are unavailable in desktop-owned mode." })
            );
            assert_ts_headers(&headers);
        }
    }

    // parity: web-subscription-http.ts:53 — browser route refusal.
    #[tokio::test]
    async fn browser_desktop_owned_404_shapes_and_headers() {
        let (app, _dir) = test_app().await;
        let r = router(&app, GuardConfig::desktop("s".repeat(64)));
        for method in ["GET", "POST"] {
            let (status, headers, value) = call_json(
                r.clone(),
                request(
                    method,
                    "/subscriptions/browser?id=00000000-0000-4000-8000-000000000001",
                ),
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method}: {value}");
            assert_eq!(value, json!({ "error": "Unavailable." }));
            assert_ts_headers(&headers);
        }
    }

    // Rust configures no web-subscription runtime/owner, so the TS
    // enabled branch stays unreachable even under the browser guard:
    // the desktop-owned shapes hold in every mode (wave default).
    #[tokio::test]
    async fn browser_guard_still_desktop_owned_no_owner() {
        let (app, _dir) = test_app().await;
        let r = router(&app, GuardConfig::browser());
        let (status, headers, value) = call_json(r.clone(), request("GET", "/subscriptions")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            value,
            json!({ "error": "Web subscription controls are unavailable in desktop-owned mode." })
        );
        assert_ts_headers(&headers);

        let (status, headers, value) = call_json(r, request("GET", "/subscriptions/browser")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(value, json!({ "error": "Unavailable." }));
        assert_ts_headers(&headers);
    }
}
