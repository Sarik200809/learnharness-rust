//! The desktop-access guard: a verbatim port of TS
//! `src/server/desktop-access.ts` + `proxy.ts` (spec 03 Appendix A,
//! "Global"). parity: learnharness/src/server/desktop-access.ts:6-79,
//! learnharness/proxy.ts:8-17.
//!
//! The environment is snapshotted once at router construction
//! ([`GuardConfig::from_env`]); tests pin modes with the explicit
//! constructors instead of mutating process env.

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Request};
use axum::middleware::Next;
use axum::response::{IntoResponse, Json, Response};
use serde_json::json;
use subtle::ConstantTimeEq;

/// TS refusal strings, verbatim (desktop-access.ts:61,71,77).
pub const DESKTOP_REFUSAL: &str = "Desktop API access requires the trusted LearnHarness window.";
pub const HOST_REFUSAL: &str =
    "This host name is not allowed. Use localhost or an IP address, or add the name to LH_ALLOWED_HOSTS.";
pub const CROSS_SITE_REFUSAL: &str = "Cross-site requests to the LearnHarness API are not allowed.";

/// Snapshot of the guard-relevant environment (`LH_DESKTOP_SERVER`,
/// `LH_DESKTOP_API_SECRET`, `LH_ALLOWED_HOSTS`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardConfig {
    /// `LH_DESKTOP_SERVER == "1"`.
    pub desktop_server: bool,
    /// `LH_DESKTOP_API_SECRET` when set and non-empty (JS falsiness:
    /// `""` counts as unset, desktop-access.ts:7).
    pub desktop_secret: Option<String>,
    /// `LH_ALLOWED_HOSTS`: comma-separated, trimmed, lowercased.
    pub allowed_hosts: Vec<String>,
}

impl GuardConfig {
    pub fn from_env() -> Self {
        Self {
            desktop_server: std::env::var("LH_DESKTOP_SERVER").ok().as_deref() == Some("1"),
            desktop_secret: std::env::var("LH_DESKTOP_API_SECRET")
                .ok()
                .filter(|s| !s.is_empty()),
            allowed_hosts: std::env::var("LH_ALLOWED_HOSTS")
                .unwrap_or_default()
                .split(',')
                .map(|name| name.trim().to_lowercase())
                .filter(|name| !name.is_empty())
                .collect(),
        }
    }

    /// Browser-only mode (`next dev`/`next start` without the shell).
    pub fn browser() -> Self {
        Self {
            desktop_server: false,
            desktop_secret: None,
            allowed_hosts: Vec::new(),
        }
    }

    /// Desktop mode with the given per-launch secret.
    pub fn desktop(secret: impl Into<String>) -> Self {
        let secret = secret.into();
        Self {
            desktop_server: false,
            desktop_secret: if secret.is_empty() {
                None
            } else {
                Some(secret)
            },
            allowed_hosts: Vec::new(),
        }
    }

    pub fn with_allowed_hosts(mut self, hosts: &[&str]) -> Self {
        self.allowed_hosts = hosts
            .iter()
            .map(|h| h.trim().to_lowercase())
            .filter(|h| !h.is_empty())
            .collect();
        self
    }

    /// TS `browserOnlyMode` (desktop-access.ts:6-8).
    pub fn browser_only(&self) -> bool {
        !self.desktop_server && self.desktop_secret.is_none()
    }

    /// Whether a (non-empty) desktop secret is configured. Empty
    /// counts as unset (JS falsiness, desktop-access.ts:7), matching
    /// [`GuardConfig::from_env`]'s filter even for direct field
    /// construction.
    pub fn has_secret(&self) -> bool {
        self.desktop_secret
            .as_ref()
            .is_some_and(|secret| !secret.is_empty())
    }
}

/// TS `desktopAPIAuthorized` (desktop-access.ts:13-25): browser-only
/// mode authorizes (the browser gate runs instead); otherwise the
/// secret must exist, be ≥64 chars, and match the
/// `x-learnharness-desktop` header in constant time.
pub fn desktop_authorized(headers: &HeaderMap, cfg: &GuardConfig) -> bool {
    if cfg.browser_only() {
        return true;
    }
    let Some(expected) = &cfg.desktop_secret else {
        return false;
    };
    if expected.len() < 64 {
        return false;
    }
    let Some(supplied) = headers.get("x-learnharness-desktop") else {
        return false;
    };
    let Ok(supplied) = supplied.to_str() else {
        return false;
    };
    supplied.len() == expected.len() && bool::from(supplied.as_bytes().ct_eq(expected.as_bytes()))
}

/// The request's effective host: the `Host` header, else the URI
/// authority (TS: `headers.get("host") ?? new URL(request.url).host`).
fn request_host(req: &Request<Body>) -> Option<String> {
    if let Some(host) = req.headers().get(axum::http::header::HOST) {
        if let Ok(host) = host.to_str() {
            return Some(host.to_string());
        }
    }
    req.uri().authority().map(|a| a.as_str().to_string())
}

/// Extract the lowercase hostname from a `host[:port]` value the way
/// `new URL("http://<host>").hostname` does (port and userinfo off,
/// IPv6 brackets off): enough for the allowlist law below.
fn hostname_of(host: &str) -> String {
    let host = host.trim();
    let after_userinfo = host.rsplit('@').next().unwrap_or(host);
    if let Some(rest) = after_userinfo.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest).to_lowercase();
    }
    // One colon = host:port; two or more = a bare IPv6 literal.
    if after_userinfo.matches(':').count() >= 2 {
        return after_userinfo.to_lowercase();
    }
    after_userinfo
        .split(':')
        .next()
        .unwrap_or(after_userinfo)
        .to_lowercase()
}

/// TS `browserHostAllowed` (desktop-access.ts:43-55). `None` host → false.
pub fn browser_host_allowed(host: Option<&str>, cfg: &GuardConfig) -> bool {
    let Some(host) = host else {
        return false;
    };
    let hostname = hostname_of(host);
    if hostname.is_empty() {
        return false;
    }
    if hostname == "localhost" || hostname.ends_with(".localhost") {
        return true;
    }
    if hostname.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    cfg.allowed_hosts.contains(&hostname)
}

/// TS `subscriptionRequestOrigin` (desktop-access.ts:30-38), simplified
/// to the scheme+host origin (the host header cannot smuggle a path,
/// query or credentials through this API surface — and one that tries
/// simply never matches a browser `Origin`).
fn subscription_request_origin(req: &Request<Body>) -> Option<String> {
    let scheme = req.uri().scheme_str().unwrap_or("http");
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let host = request_host(req)?;
    if host.is_empty() || host.contains(['/', '?', '#', '@', ' ', '\t']) {
        return None;
    }
    Some(format!("{scheme}://{host}"))
}

/// TS `browserAPIRefusal` (desktop-access.ts:69-79): host allowlist
/// first (DNS-rebinding), then the write cross-site checks.
pub fn browser_api_refusal(req: &Request<Body>, cfg: &GuardConfig) -> Option<&'static str> {
    let host = request_host(req);
    if !browser_host_allowed(host.as_deref(), cfg) {
        return Some(HOST_REFUSAL);
    }
    if matches!(
        req.method(),
        &Method::GET | &Method::HEAD | &Method::OPTIONS
    ) {
        return None;
    }
    let site = req.headers().get("sec-fetch-site");
    let site_bad = site.is_some_and(|v| v.to_str().ok() != Some("same-origin"));
    let origin = req.headers().get(axum::http::header::ORIGIN);
    let origin_bad = origin.is_some_and(|v| {
        let derived = subscription_request_origin(req);
        v.to_str().ok().map(str::to_string) != derived
    });
    if site_bad || origin_bad {
        return Some(CROSS_SITE_REFUSAL);
    }
    None
}

/// TS `apiRequestRefusal` (desktop-access.ts:59-62).
pub fn api_request_refusal(req: &Request<Body>, cfg: &GuardConfig) -> Option<&'static str> {
    if cfg.browser_only() {
        return browser_api_refusal(req, cfg);
    }
    if !desktop_authorized(req.headers(), cfg) {
        return Some(DESKTOP_REFUSAL);
    }
    None
}

/// The guard layer (`proxy.ts` : the refusal is `403 {error}` with
/// `Cache-Control: no-store`).
pub async fn guard_middleware(
    State(cfg): State<GuardConfig>,
    req: Request<Body>,
    next: Next,
) -> Response {
    if let Some(refusal) = api_request_refusal(&req, &cfg) {
        let mut response = (
            axum::http::StatusCode::FORBIDDEN,
            Json(json!({ "error": refusal })),
        )
            .into_response();
        response.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store"),
        );
        return response;
    }
    next.run(req).await
}
