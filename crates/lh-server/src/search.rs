//! Search providers + the web_fetch pipeline. TS:
//! `src/server/search.ts` (the five wire adapters + live resolution),
//! `src/core/search.ts` (the port + engine table), `src/agent/tools/web.ts`
//! (the tool contract: honest-unavailable text, failure strings, the
//! Readability → markdown extraction), `src/server/keys.ts` (`keyValue`
//! env-first resolution). Spec 03 §4, design D3.
//!
//! APPROXIMATION (readability): TS runs Mozilla Readability + Turndown
//! (`web.ts:74-81`). Rust has no equivalent dep in this workspace, so
//! [`html_to_markdown`] below is a small structural extractor: article/
//! main/body region, chrome blocks stripped, headings/links/lists/
//! fenced code/inline code/images converted, entities decoded. It
//! mirrors the TS output *shape* (title header, Source line, truncation,
//! the 200-char usefulness floor, Jina fallback) but not Readability's
//! candidate scoring — see the D3 deviation note in spec upkeep.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use lh_pi_protocol::ToolResult;
use serde::Serialize;
use serde_json::{json, Value};

use crate::app::App;

// ─── the port (core/search.ts) ──────────────────────────────────────────────

/// One search result row. TS: `SearchHit` (`src/core/search.ts:24-28`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SearchHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

/// Search engines in automatic preference order: (id, label, env var).
/// TS: `SEARCH_ENGINES` (`src/core/search.ts:32-38`).
pub const SEARCH_ENGINES: [(&str, &str, &str); 5] = [
    ("tavily", "Tavily", "TAVILY_API_KEY"),
    ("brave", "Brave", "BRAVE_API_KEY"),
    ("exa", "Exa", "EXA_API_KEY"),
    ("firecrawl", "Firecrawl", "FIRECRAWL_API_KEY"),
    ("ollama", "Ollama", "OLLAMA_API_KEY"),
];

/// A live search engine. TS: `SearchProvider` (`src/core/search.ts:51-54`) —
/// `search` fails with a plain message string (TS throws `Error`); the
/// tool layer catches and reports it as a tool result.
#[async_trait]
pub trait SearchProvider: Send + Sync {
    fn id(&self) -> &str;
    async fn search(&self, query: &str, max_results: u32) -> Result<Vec<SearchHit>, String>;
}

/// Resolve the live engine purely from a pin + key lookup (testable).
/// TS: `resolveSearchEngineFor` (`src/server/search.ts:249-276`): an
/// explicit pin wins but must be keyed (never falls back); unpinned →
/// the first keyed engine in preference order. An unknown pinned id
/// resolves to nothing (TS would name an undefined env var in its
/// reason string; the tool layer only distinguishes available-or-not).
fn resolve_engine(
    pinned: Option<&str>,
    key_of: &dyn Fn(&str) -> Option<String>,
) -> Option<(&'static str, String)> {
    if let Some(id) = pinned {
        let engine = SEARCH_ENGINES.iter().find(|(eid, _, _)| *eid == id)?;
        let key = key_of(engine.2).filter(|k| !k.is_empty())?;
        return Some((engine.0, key));
    }
    for (id, _, env_var) in SEARCH_ENGINES {
        if let Some(key) = key_of(env_var).filter(|k| !k.is_empty()) {
            return Some((id, key));
        }
    }
    None
}

/// The engine's key, env-first (the env-wins rule). TS: `keyValue`
/// (`src/server/keys.ts:184-191`) via `engineKey` (`search.ts:230-234`):
/// a set-but-empty env var wins and reads as missing (TS's falsy check);
/// `LH_IGNORE_ENV_KEYS=1` counts the auth file only.
fn engine_key(app: &App, env_var: &str) -> Option<String> {
    let ignored = std::env::var_os("LH_IGNORE_ENV_KEYS").is_some_and(|v| v == "1");
    if !ignored {
        if let Some(v) = std::env::var_os(env_var) {
            let s = v.to_string_lossy().into_owned();
            return if s.is_empty() { None } else { Some(s) };
        }
    }
    app.inner
        .auth
        .load()
        .get(env_var)
        .filter(|s| !s.is_empty())
        .cloned()
}

/// The live search provider, composed fresh (settings pin + keys read
/// per call, so key rotations land without a restart). TS:
/// `searchProvider()` (`src/server/search.ts:297-314`).
pub(crate) fn live_search_provider(app: &App) -> Option<Arc<dyn SearchProvider>> {
    let settings = app.inner.settings.load().unwrap_or_default();
    let pinned = settings
        .0
        .get("agent")
        .and_then(|a| a.get("search"))
        .and_then(|s| s.get("engine"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let (id, key) = resolve_engine(pinned.as_deref(), &|env| engine_key(app, env))?;
    Some(Arc::new(HttpProvider {
        engine: id,
        api_key: key,
        client: shared_client(),
    }))
}

/// One shared reqwest client (30s timeout — TS's `AbortSignal.timeout(30_000)`
/// on every wire call, `search.ts` adapters + `web.ts:41`).
fn shared_client() -> reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        })
        .clone()
}

/// The five wire adapters behind one struct. Wire shapes, error
/// strings, and result normalization mirror `src/server/search.ts`
/// adapter by adapter (cited inline).
struct HttpProvider {
    engine: &'static str,
    api_key: String,
    client: reqwest::Client,
}

fn clamp(count: u32, lo: u32, hi: u32) -> u32 {
    count.clamp(lo, hi)
}

/// TS `searchHit` (`search.ts:215-226`): http(s)-only rows for the
/// Firecrawl/Ollama adapters (Exa applies the same gate inline).
fn bounded_hit(title: &Value, url: &Value, snippet: &Value) -> Option<SearchHit> {
    let url = url.as_str().filter(|u| !u.trim().is_empty())?;
    if !lh_core::jobs::is_web_source_url(url) {
        return None;
    }
    let title = match title.as_str() {
        Some(t) if !t.is_empty() => t.to_string(),
        _ => url.to_string(),
    };
    let snippet = match snippet.as_str() {
        Some(s) => s
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(500)
            .collect(),
        None => String::new(),
    };
    Some(SearchHit {
        title,
        url: url.to_string(),
        snippet,
    })
}

#[async_trait]
impl SearchProvider for HttpProvider {
    fn id(&self) -> &str {
        self.engine
    }

    async fn search(&self, query: &str, count: u32) -> Result<Vec<SearchHit>, String> {
        match self.engine {
            // search.ts:35-73 — POST, Bearer, {query, max_results≤20};
            // error detail from {detail:{error}} else body slice; rows
            // filtered on non-empty string url only (no scheme gate).
            "tavily" => {
                let resp = self
                    .client
                    .post("https://api.tavily.com/search")
                    .bearer_auth(&self.api_key)
                    .json(&json!({"query": query, "max_results": count.min(20)}))
                    .send()
                    .await
                    .map_err(|e| e.to_string())?;
                let status = resp.status();
                if !status.is_success() {
                    let body = resp.text().await.unwrap_or_default();
                    let mut detail: String = body.chars().take(200).collect();
                    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&body) {
                        if let Some(err) = obj
                            .get("detail")
                            .and_then(|d| d.get("error"))
                            .and_then(Value::as_str)
                        {
                            detail = err.chars().take(200).collect();
                        }
                    }
                    return Err(format!("Tavily search API {}: {detail}", status.as_u16()));
                }
                let data: Value = resp.json().await.map_err(|e| e.to_string())?;
                let mut out = Vec::new();
                if let Some(results) = data.get("results").and_then(Value::as_array) {
                    for r in results {
                        let Some(url) = r
                            .get("url")
                            .and_then(Value::as_str)
                            .filter(|u| !u.is_empty())
                        else {
                            continue;
                        };
                        out.push(SearchHit {
                            title: r
                                .get("title")
                                .and_then(Value::as_str)
                                .unwrap_or(url)
                                .to_string(),
                            url: url.to_string(),
                            snippet: r
                                .get("content")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .replace('\n', " ")
                                .chars()
                                .take(500)
                                .collect(),
                        });
                    }
                }
                Ok(out)
            }
            // search.ts:79-109 — GET, X-Subscription-Token, count≤20;
            // raw body slice in the error; web.results rows.
            "brave" => {
                let count_s = count.min(20).to_string();
                let resp = self
                    .client
                    .get("https://api.search.brave.com/res/v1/web/search")
                    .query(&[("q", query), ("count", count_s.as_str())])
                    .header("x-subscription-token", &self.api_key)
                    .header("accept", "application/json")
                    .send()
                    .await
                    .map_err(|e| e.to_string())?;
                let status = resp.status();
                if !status.is_success() {
                    let body = resp.text().await.unwrap_or_default();
                    return Err(format!(
                        "Brave search API {}: {}",
                        status.as_u16(),
                        body.chars().take(200).collect::<String>()
                    ));
                }
                let data: Value = resp.json().await.map_err(|e| e.to_string())?;
                let mut out = Vec::new();
                if let Some(results) = data
                    .get("web")
                    .and_then(|w| w.get("results"))
                    .and_then(Value::as_array)
                {
                    for r in results {
                        let Some(url) = r
                            .get("url")
                            .and_then(Value::as_str)
                            .filter(|u| !u.is_empty())
                        else {
                            continue;
                        };
                        out.push(SearchHit {
                            title: r
                                .get("title")
                                .and_then(Value::as_str)
                                .unwrap_or(url)
                                .to_string(),
                            url: url.to_string(),
                            snippet: r
                                .get("description")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .replace('\n', " ")
                                .chars()
                                .take(500)
                                .collect(),
                        });
                    }
                }
                Ok(out)
            }
            // search.ts:123-152 — POST x-api-key, highlights; status-only
            // errors (no body echo); strict shape validation.
            "exa" => {
                let resp = self
                    .client
                    .post("https://api.exa.ai/search")
                    .header("x-api-key", &self.api_key)
                    .json(&json!({
                        "query": query,
                        "type": "auto",
                        "numResults": clamp(count, 1, 100),
                        "contents": {"highlights": true},
                    }))
                    .send()
                    .await
                    .map_err(|e| e.to_string())?;
                let status = resp.status();
                if !status.is_success() {
                    return Err(format!("Exa search API {}", status.as_u16()));
                }
                let data: Value = resp
                    .json()
                    .await
                    .map_err(|_| "Exa search API returned an invalid response".to_string())?;
                let Some(results) = data.get("results").and_then(Value::as_array) else {
                    return Err("Exa search API returned an invalid response".to_string());
                };
                let mut out = Vec::new();
                for r in results {
                    let Some(url) = r
                        .get("url")
                        .and_then(Value::as_str)
                        .filter(|u| !u.trim().is_empty())
                    else {
                        continue;
                    };
                    if !lh_core::jobs::is_web_source_url(url) {
                        continue;
                    }
                    let highlights = r
                        .get("highlights")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .unwrap_or_default();
                    let raw = if !highlights.is_empty() {
                        highlights
                    } else {
                        r.get("text")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string()
                    };
                    out.push(SearchHit {
                        title: match r.get("title").and_then(Value::as_str) {
                            Some(t) if !t.is_empty() => t.to_string(),
                            _ => url.to_string(),
                        },
                        url: url.to_string(),
                        snippet: raw
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .chars()
                            .take(500)
                            .collect(),
                    });
                }
                Ok(out)
            }
            // search.ts:157-186 — POST Bearer /v2/search {query, limit};
            // success===true and data.web array required.
            "firecrawl" => {
                let resp = self
                    .client
                    .post("https://api.firecrawl.dev/v2/search")
                    .bearer_auth(&self.api_key)
                    .json(&json!({"query": query, "limit": clamp(count, 1, 100)}))
                    .send()
                    .await
                    .map_err(|e| e.to_string())?;
                let status = resp.status();
                if !status.is_success() {
                    return Err(format!("Firecrawl search API {}", status.as_u16()));
                }
                let data: Value = resp
                    .json()
                    .await
                    .map_err(|_| "Firecrawl search API returned an invalid response".to_string())?;
                if data.get("success") != Some(&Value::Bool(true)) {
                    return Err("Firecrawl search API returned an invalid response".to_string());
                }
                let Some(web) = data
                    .get("data")
                    .and_then(|d| d.get("web"))
                    .and_then(Value::as_array)
                else {
                    return Err("Firecrawl search API returned an invalid response".to_string());
                };
                Ok(web
                    .iter()
                    .filter_map(|r| {
                        bounded_hit(
                            r.get("title").unwrap_or(&Value::Null),
                            r.get("url").unwrap_or(&Value::Null),
                            r.get("description").unwrap_or(&Value::Null),
                        )
                    })
                    .collect())
            }
            // search.ts:190-212 — POST Bearer ollama.com/api/web_search
            // {query, max_results 1..=10}; results rows via searchHit.
            _ => {
                let resp = self
                    .client
                    .post("https://ollama.com/api/web_search")
                    .bearer_auth(&self.api_key)
                    .json(&json!({"query": query, "max_results": clamp(count, 1, 10)}))
                    .send()
                    .await
                    .map_err(|e| e.to_string())?;
                let status = resp.status();
                if !status.is_success() {
                    return Err(format!("Ollama search API {}", status.as_u16()));
                }
                let data: Value = resp
                    .json()
                    .await
                    .map_err(|_| "Ollama search API returned an invalid response".to_string())?;
                let Some(results) = data.get("results").and_then(Value::as_array) else {
                    return Err("Ollama search API returned an invalid response".to_string());
                };
                Ok(results
                    .iter()
                    .filter_map(|r| {
                        bounded_hit(
                            r.get("title").unwrap_or(&Value::Null),
                            r.get("url").unwrap_or(&Value::Null),
                            r.get("content").unwrap_or(&Value::Null),
                        )
                    })
                    .collect())
            }
        }
    }
}

// ─── web_fetch (web.ts:83-123, 162-187) ─────────────────────────────────────

const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/122.0.0.0 Safari/537.36";
const MAX_RESPONSE_BYTES: u64 = 5 * 1024 * 1024;
const MAX_CONTENT_CHARS: usize = 40_000;
const MIN_USEFUL_CONTENT: usize = 200;

/// The honest unavailable text (never an error result, never a crash).
/// TS: `web.ts:149-152`.
pub(crate) const SEARCH_UNAVAILABLE: &str = "web_search is not available: no search engine is configured. Set a Tavily, Brave, Exa, Firecrawl, or Ollama search API key in settings. Report in your brief that web search is unavailable.";

/// One raw HTTP GET's outcome — the low-level seam the extraction
/// pipeline (content-type handling, readability, Jina fallback) runs
/// over. Production is [`ReqwestWebFetch`]; tests stub this trait.
#[derive(Debug, Clone)]
pub struct FetchedPage {
    pub status: u16,
    pub status_text: String,
    /// URL after redirects (TS `resp.url`, web.ts:97).
    pub final_url: String,
    pub content_type: String,
    /// The `content-length` header only (TS checks the header, web.ts:108-109).
    pub content_length: Option<u64>,
    pub body: String,
}

/// One raw HTTP GET's outcome in bytes — the `web_fetch_pdf` seam
/// (pdf-read.ts downloads binary PDFs; the text pipeline's lossy-UTF8
/// body would corrupt them).
#[derive(Debug, Clone)]
pub struct FetchedBytes {
    pub status: u16,
    pub status_text: String,
    pub final_url: String,
    pub content_type: String,
    pub content_length: Option<u64>,
    pub body: Vec<u8>,
}

#[async_trait]
pub trait WebFetch: Send + Sync {
    async fn get(&self, url: &str, accept: &str) -> Result<FetchedPage, String>;
    /// Binary fetch with its own caps (TS `safeFetch` + the pdf-read
    /// 25 MB / 60 s law, pdf-read.ts:28-30). The default rides the text
    /// fetch (test stubs); production overrides with the guarded byte
    /// pipeline.
    async fn get_bytes(
        &self,
        url: &str,
        accept: &str,
        _max_bytes: u64,
        _timeout: Duration,
    ) -> Result<FetchedBytes, String> {
        let page = self.get(url, accept).await?;
        Ok(FetchedBytes {
            status: page.status,
            status_text: page.status_text,
            final_url: page.final_url,
            content_type: page.content_type,
            content_length: page.content_length,
            body: page.body.into_bytes(),
        })
    }
}

// ─── SSRF guard (safe-fetch.ts; deviation D22 interim fix) ────────────────
//
// TS parity (safe-fetch.ts): the public-address ranges below are the
// `NON_PUBLIC` BlockList verbatim (safe-fetch.ts:15-44), including
// IPv4-mapped IPv6 judged as the embedded IPv4 (:46-56). TS checks the
// *actual peer* after connect, per connection (:70-84); this guard is
// stricter in two recorded ways: (a) a hostname resolving to ANY
// non-public address is refused outright, and (b) the connection is
// pinned to the validated addresses (`resolve_to_addrs`), so there is
// no second resolution to race. TLS SNI/cert verification still runs
// against the original host: reqwest's DNS override only changes the
// addresses a host resolves to (its `DnsResolverWithOverrides`).
// Timeouts mirror web.ts: a single 30s budget for the whole fetch
// (`FETCH_TIMEOUT_MS`, web.ts:41, applied as one `AbortSignal.timeout`
// at web.ts:90). Redirects: TS sets no `redirect` option (web.ts:84-91,
// safe-fetch.ts:100), so undici follows the Fetch-spec default —
// 301/302/303/307/308, at most 20 hops, https→http downgrade allowed;
// each hop re-enters this loop and is re-validated.

/// web.ts:41 `FETCH_TIMEOUT_MS = 30_000` — one budget across resolution,
/// every redirect hop, and the body read (TS's single abort signal).
const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
/// Fetch-spec redirect cap undici applies by default (TS sets none).
const MAX_REDIRECTS: usize = 20;
/// The `AbortSignal.timeout` rejection undici surfaces (web.ts:90).
const TIMEOUT_MESSAGE: &str = "The operation was aborted due to timeout";

/// TS `NON_PUBLIC` IPv4 subnets (safe-fetch.ts:16-32), verbatim.
const NON_PUBLIC_V4: [(Ipv4Addr, u8); 15] = [
    (Ipv4Addr::new(0, 0, 0, 0), 8),       // "this network"
    (Ipv4Addr::new(10, 0, 0, 0), 8),      // private
    (Ipv4Addr::new(100, 64, 0, 0), 10),   // carrier-grade NAT
    (Ipv4Addr::new(127, 0, 0, 0), 8),     // loopback
    (Ipv4Addr::new(169, 254, 0, 0), 16),  // link-local, cloud metadata
    (Ipv4Addr::new(172, 16, 0, 0), 12),   // private
    (Ipv4Addr::new(192, 0, 0, 0), 24),    // IETF protocol assignments
    (Ipv4Addr::new(192, 0, 2, 0), 24),    // documentation
    (Ipv4Addr::new(192, 88, 99, 0), 24),  // 6to4 relay anycast
    (Ipv4Addr::new(192, 168, 0, 0), 16),  // private
    (Ipv4Addr::new(198, 18, 0, 0), 15),   // benchmarking
    (Ipv4Addr::new(198, 51, 100, 0), 24), // documentation
    (Ipv4Addr::new(203, 0, 113, 0), 24),  // documentation
    (Ipv4Addr::new(224, 0, 0, 0), 4),     // multicast
    (Ipv4Addr::new(240, 0, 0, 0), 4),     // reserved, broadcast
];

/// TS `NON_PUBLIC` IPv6 subnets (safe-fetch.ts:33-44), verbatim.
const NON_PUBLIC_V6: [(Ipv6Addr, u8); 10] = [
    (Ipv6Addr::new(0, 0, 0, 0, 0, 0, 0, 0), 128), // unspecified
    (Ipv6Addr::new(0, 0, 0, 0, 0, 0, 0, 1), 128), // loopback
    (Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, 0, 0), 96), // NAT64
    (Ipv6Addr::new(0x64, 0xff9b, 1, 0, 0, 0, 0, 0), 48), // local-use NAT64
    (Ipv6Addr::new(0x100, 0, 0, 0, 0, 0, 0, 0), 64), // discard-only
    (Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0), 32), // documentation
    (Ipv6Addr::new(0x2002, 0, 0, 0, 0, 0, 0, 0), 16), // 6to4
    (Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0), 7), // unique local
    (Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0), 10), // link-local
    (Ipv6Addr::new(0xff00, 0, 0, 0, 0, 0, 0, 0), 8), // multicast
];

fn v4_in_subnet(ip: u32, network: u32, prefix: u8) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - u32::from(prefix))
    };
    ip & mask == network & mask
}

fn v6_in_subnet(ip: u128, network: u128, prefix: u8) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u128::MAX << (128 - u32::from(prefix))
    };
    ip & mask == network & mask
}

/// True when `ip` is on the public internet — TS `isPublicAddress`
/// (safe-fetch.ts:48-56) over a parsed address: non-public iff it falls
/// in any `NON_PUBLIC` subnet above; IPv4-mapped IPv6 (`::ffff:a.b.c.d`)
/// is judged as the IPv4 it carries.
pub(crate) fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => !NON_PUBLIC_V4
            .iter()
            .any(|(net, p)| v4_in_subnet(u32::from(v4), u32::from(*net), *p)),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_public_ip(IpAddr::V4(mapped));
            }
            !NON_PUBLIC_V6
                .iter()
                .any(|(net, p)| v6_in_subnet(u128::from(v6), u128::from(*net), *p))
        }
    }
}

/// TS `BlockedAddressError` message (safe-fetch.ts:79), rethrown as a
/// plain `Error` by `safeFetch` (:103) and surfaced through the
/// `web_fetch failed for {url}: …` envelope (web.ts:184).
fn blocked_message(host: &str) -> String {
    format!("refusing to connect to a private or local address ({host})")
}

/// Statuses the Fetch-spec redirect algorithm follows (undici default;
/// TS sets no `redirect` option, web.ts:84-91).
fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

/// The host key for resolution/override/errors: the URL's host with any
/// IPv6 brackets removed (reqwest matches DNS overrides against the
/// bracket-less URI host).
fn url_host_key(url: &reqwest::Url) -> Option<String> {
    let host = url.host_str()?;
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    Some(host.to_string())
}

/// Host resolution seam (production: tokio's `lookup_host`).
#[async_trait]
pub(crate) trait HostAddrResolver: Send + Sync {
    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, String>;
}

struct TokioHostResolver;

#[async_trait]
impl HostAddrResolver for TokioHostResolver {
    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
        tokio::net::lookup_host((host, port))
            .await
            .map(|addrs| addrs.collect())
            .map_err(|e| e.to_string())
    }
}

/// One validated hop handed to the transport: the connection may only
/// reach `addrs` (already classified public by the guard loop).
pub(crate) struct TransportRequest {
    url: reqwest::Url,
    addrs: Vec<SocketAddr>,
    accept: String,
    timeout: Duration,
    /// Streaming body cap for this hop (the 5 MiB text cap, or the
    /// 25 MB PDF cap — pdf-read.ts:30).
    max_bytes: u64,
}

/// A transport-level response. `chunks` streams the body in production
/// (collected under the same cap there — see `ReqwestTransport`); the
/// guard loop re-applies the cap over whatever arrives.
#[derive(Debug, Clone)]
pub(crate) struct TransportResponse {
    status: u16,
    status_text: String,
    content_type: String,
    content_length: Option<u64>,
    location: Option<String>,
    chunks: Vec<Result<Vec<u8>, String>>,
}

/// The network seam (production: a per-hop pinned reqwest client).
#[async_trait]
pub(crate) trait GuardedTransport: Send + Sync {
    async fn fetch(&self, req: &TransportRequest) -> Result<TransportResponse, String>;
}

struct ReqwestTransport;

#[async_trait]
impl GuardedTransport for ReqwestTransport {
    async fn fetch(&self, req: &TransportRequest) -> Result<TransportResponse, String> {
        // Pinning: the client resolves this host ONLY to the validated
        // addresses, follows no redirects itself (the guard loop does,
        // re-validating each hop), and ignores proxy env — a proxy
        // would resolve/connect remotely and defeat the address check,
        // and TS's undici fetch sets no proxy dispatcher (web.ts:84-91).
        // SNI/cert verification still uses the URL host.
        let domain = url_host_key(&req.url).ok_or_else(|| req.url.to_string())?;
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(req.timeout)
            .connect_timeout(req.timeout)
            .resolve_to_addrs(&domain, &req.addrs)
            .build()
            .map_err(|e| e.to_string())?;
        let mut builder = client
            .get(req.url.clone())
            .header("User-Agent", USER_AGENT)
            .header("Accept", &req.accept)
            .header("Accept-Language", "en-US,en;q=0.9");
        if req.url.as_str().starts_with("https://r.jina.ai/") {
            // TS fetchViaJina's headers (web.ts:57-60).
            builder = builder.header("X-No-Cache", "true");
        }
        let mut resp = builder.send().await.map_err(|e| e.to_string())?;
        let status = resp.status();
        let header = |name: &str| {
            resp.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        let location = header("location");
        let content_type = header("content-type").unwrap_or_default();
        let content_length = header("content-length").and_then(|v| v.trim().parse::<u64>().ok());
        // A redirect's body is never consumed (the guard follows the
        // `Location` or returns the response when there is none).
        let mut chunks = Vec::new();
        if !(is_redirect_status(status.as_u16()) && location.is_some()) {
            // Stream with a running total: a server lying about
            // `content-length` is aborted at the cap here, before the
            // bytes accumulate unboundedly (TS checks the header only,
            // web.ts:108-109 — see the fetched-page note below).
            let mut total: u64 = 0;
            while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
                total += chunk.len() as u64;
                if total > req.max_bytes {
                    return Err("Response too large".to_string());
                }
                chunks.push(Ok(chunk.to_vec()));
            }
        }
        Ok(TransportResponse {
            status: status.as_u16(),
            status_text: status.canonical_reason().unwrap_or_default().to_string(),
            content_type,
            content_length,
            location,
            chunks,
        })
    }
}

/// The guarded fetch's raw-bytes outcome (the text wrapper lossy-decodes
/// it into a [`FetchedPage`]).
#[derive(Debug, Clone)]
struct RawFetchedPage {
    status: u16,
    status_text: String,
    final_url: String,
    content_type: String,
    content_length: Option<u64>,
    body: Vec<u8>,
}

/// The guarded fetch: resolve → classify every address → pinned
/// transport → manual redirect loop (re-validating scheme, host, and
/// resolution per hop) → streamed body under `max_bytes`. One timeout
/// budget spans the whole operation (TS's single abort signal).
async fn guarded_fetch_raw(
    resolver: &dyn HostAddrResolver,
    transport: &dyn GuardedTransport,
    url: &str,
    accept: &str,
    max_bytes: u64,
    budget: Duration,
) -> Result<RawFetchedPage, String> {
    let mut current = reqwest::Url::parse(url).map_err(|e| e.to_string())?;
    let deadline = Instant::now() + budget;
    let mut followed = 0usize;
    loop {
        // web.ts:176-177's scheme gate, re-applied per hop (a redirect
        // to a non-http(s) scheme is not followed — no such fetch exists
        // in the Fetch algorithm either).
        if current.scheme() != "http" && current.scheme() != "https" {
            return Err("Only http(s) URLs are supported".to_string());
        }
        let host = url_host_key(&current)
            .filter(|h| !h.is_empty())
            .ok_or_else(|| format!("invalid URL \"{url}\""))?;
        let port = current.port_or_known_default().unwrap_or(0);
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| TIMEOUT_MESSAGE.to_string())?;
        let addrs = tokio::time::timeout(remaining, resolver.resolve(&host, port))
            .await
            .map_err(|_| TIMEOUT_MESSAGE.to_string())??;
        if addrs.is_empty() {
            return Err(format!("failed to lookup address information: {host}"));
        }
        // ANY non-public address refuses the hop before any request
        // bytes are sent (stricter than TS's chosen-peer check — see
        // the section doc).
        if addrs.iter().any(|a| !is_public_ip(a.ip())) {
            return Err(blocked_message(&host));
        }
        let resp = transport
            .fetch(&TransportRequest {
                url: current.clone(),
                addrs,
                accept: accept.to_string(),
                timeout: remaining,
                max_bytes,
            })
            .await?;
        let TransportResponse {
            status,
            status_text,
            content_type,
            content_length,
            location,
            chunks,
        } = resp;
        if is_redirect_status(status) {
            if let Some(location) = location {
                if followed >= MAX_REDIRECTS {
                    return Err("too many redirects".to_string());
                }
                // Relative Locations resolve against the current URL
                // (the `url` crate's RFC 3986 join, as WHATWG URL does).
                current = current.join(&location).map_err(|e| e.to_string())?;
                followed += 1;
                continue;
            }
            // No Location: the redirect response itself is final.
        }
        // Streamed cap: abort the moment the running total passes the
        // TS cap (web.ts:42,109), even when the `content-length`
        // header under-reports or is absent. Deliberately stricter
        // than TS (which checks the header only, after the status /
        // PDF / content-type gates in fetch_and_extract): a >5 MiB
        // body reports "Response too large" here before those gates.
        let mut body: Vec<u8> = Vec::new();
        for chunk in chunks {
            let chunk = chunk?;
            if body.len() as u64 + chunk.len() as u64 > max_bytes {
                return Err("Response too large".to_string());
            }
            body.extend_from_slice(&chunk);
        }
        return Ok(RawFetchedPage {
            status,
            status_text,
            // TS `resp.url` (web.ts:97): the URL after redirects,
            // which is `current` in this loop.
            final_url: current.to_string(),
            content_type,
            content_length,
            body,
        });
    }
}

/// The guarded text fetch (5 MiB / 30 s — web.ts:41-42).
async fn guarded_fetch(
    resolver: &dyn HostAddrResolver,
    transport: &dyn GuardedTransport,
    url: &str,
    accept: &str,
) -> Result<FetchedPage, String> {
    let raw = guarded_fetch_raw(
        resolver,
        transport,
        url,
        accept,
        MAX_RESPONSE_BYTES,
        FETCH_TIMEOUT,
    )
    .await?;
    Ok(FetchedPage {
        status: raw.status,
        status_text: raw.status_text,
        final_url: raw.final_url,
        content_type: raw.content_type,
        content_length: raw.content_length,
        // UTF-8 lossy matches the previous `resp.text()` under this
        // build (reqwest's `charset` feature is off, so it decodes
        // lossy UTF-8 too).
        body: String::from_utf8_lossy(&raw.body).into_owned(),
    })
}

/// Production fetch: the SSRF-guarded pipeline above (safe-fetch.ts
/// parity, deviation D22 interim fix) with the TS browser headers
/// (web.ts:85-89) applied per hop by the transport.
pub struct ReqwestWebFetch {
    resolver: Arc<dyn HostAddrResolver>,
    transport: Arc<dyn GuardedTransport>,
}

impl ReqwestWebFetch {
    pub fn new() -> Self {
        Self {
            resolver: Arc::new(TokioHostResolver),
            transport: Arc::new(ReqwestTransport),
        }
    }
}

impl Default for ReqwestWebFetch {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl WebFetch for ReqwestWebFetch {
    async fn get(&self, url: &str, accept: &str) -> Result<FetchedPage, String> {
        guarded_fetch(&*self.resolver, &*self.transport, url, accept).await
    }

    async fn get_bytes(
        &self,
        url: &str,
        accept: &str,
        max_bytes: u64,
        timeout: Duration,
    ) -> Result<FetchedBytes, String> {
        let raw = guarded_fetch_raw(
            &*self.resolver,
            &*self.transport,
            url,
            accept,
            max_bytes,
            timeout,
        )
        .await?;
        Ok(FetchedBytes {
            status: raw.status,
            status_text: raw.status_text,
            final_url: raw.final_url,
            content_type: raw.content_type,
            content_length: raw.content_length,
            body: raw.body,
        })
    }
}

// ─── web_fetch_pdf (pdf-read.ts) ────────────────────────────────────────────

/// TS `MAX_PDF_BYTES` (pdf-read.ts:30).
const MAX_PDF_BYTES: u64 = 25 * 1024 * 1024;
/// TS `FETCH_TIMEOUT_MS` for PDFs (pdf-read.ts:28).
const PDF_FETCH_TIMEOUT: Duration = Duration::from_secs(60);

/// TS `sizeClass` (pdf-read.ts:32-37): the pdf-reader doctrine's classes.
pub(crate) fn pdf_size_class(page_count: usize) -> &'static str {
    if page_count <= 10 {
        "short"
    } else if page_count <= 40 {
        "medium"
    } else {
        "long"
    }
}

/// Six zero-padded base-36 chars for a download filename suffix. TS uses
/// `Math.random().toString(36).slice(2, 8)` (pdf-read.ts:63); uniqueness
/// within the job's temp dir is the point, not the distribution. Rust
/// scans 0, 1, 2, … and creates the file `create_new`, so the first
/// download in a fresh job dir is deterministically `{stem}-000000.pdf`
/// (suggested deviation note in the D4 report: shape identical, entropy
/// replaced by an existence probe).
fn base36_6(mut v: u64) -> String {
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = vec![b'0'; 6];
    for i in (0..6).rev() {
        out[i] = digits[(v % 36) as usize];
        v /= 36;
    }
    String::from_utf8(out).expect("base36 digits are ASCII")
}

/// TS `pdfFileName`'s slug half (pdf-read.ts:58-67): slug of the URL's
/// last segment (last 80 chars), `.pdf` suffix stripped.
fn pdf_stem(url: &str) -> String {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return "document".to_string();
    };
    let last = parsed
        .path()
        .split('/')
        .filter(|s| !s.is_empty())
        .last()
        .unwrap_or("document");
    let mut slug = String::with_capacity(last.len());
    let mut in_run = false;
    for c in last.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            slug.push(c);
            in_run = false;
        } else if !in_run {
            slug.push('-');
            in_run = true;
        }
    }
    let slug = slug.trim_matches('-');
    let slug: String = slug
        .chars()
        .rev()
        .take(80)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    let slug = if slug.is_empty() {
        "document".to_string()
    } else {
        slug
    };
    let stem = if slug.len() >= 4 && slug[slug.len() - 4..].eq_ignore_ascii_case(".pdf") {
        &slug[..slug.len() - 4]
    } else {
        &slug
    };
    stem.to_string()
}

/// Write the download into `dir` under the first free
/// `{stem}-{base36_6(n)}.pdf` name (create_new makes the uniqueness probe
/// atomic under parallel tool calls). Returns the written path.
fn write_pdf_download(
    dir: &std::path::Path,
    url: &str,
    body: &[u8],
) -> std::io::Result<std::path::PathBuf> {
    use std::io::Write;
    let stem = pdf_stem(url);
    for n in 0..1_000_000u64 {
        let candidate = dir.join(format!("{stem}-{}.pdf", base36_6(n)));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                file.write_all(body)?;
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "no free download filename in the job temp dir",
    ))
}

/// TS `flaggedPages` (pdf-read.ts:40-45): math/image-heavy, first 30.
fn flagged_pages(info: &lh_media::PdfInfo) -> Vec<usize> {
    info.pages
        .iter()
        .filter(|p| p.math_density >= 0.03 || p.image_count > 0)
        .take(30)
        .map(|p| p.page)
        .collect()
}

/// Tool-result helper mirroring TS `toToolResult` (tool-execute.ts:162-180):
/// string results ride verbatim as content AND details.
pub(crate) fn pdf_text_result(text: String) -> ToolResult {
    let mut r = ToolResult::text(text.clone());
    r.details = Value::String(text);
    r
}

/// Object results: content is the JSON text, details the raw object.
pub(crate) fn pdf_object_result(value: Value) -> ToolResult {
    let mut r = ToolResult::text(serde_json::to_string(&value).unwrap_or_else(|_| "{}".into()));
    r.details = value;
    r
}

/// The `web_fetch_pdf` tool body (pdf-read.ts:106-153): download capped
/// and probe-validated into the job's temp dir, then the triage summary.
/// Every failure is a clear string, never an error result.
pub(crate) async fn execute_web_fetch_pdf(
    fetcher: &dyn WebFetch,
    url: &str,
    dir: &std::path::Path,
) -> ToolResult {
    let parsed = match reqwest::Url::parse(url) {
        Ok(u) if u.scheme() == "http" || u.scheme() == "https" => u,
        _ => return pdf_text_result(format!("web_fetch_pdf failed: invalid URL \"{url}\"")),
    };
    let failed = |e: String| pdf_text_result(format!("web_fetch_pdf failed for {url}: {e}"));
    let page = match fetcher
        .get_bytes(
            url,
            "application/pdf,application/octet-stream,*/*",
            MAX_PDF_BYTES,
            PDF_FETCH_TIMEOUT,
        )
        .await
    {
        Ok(p) => p,
        Err(e) => return failed(e),
    };
    if !(200..300).contains(&page.status) {
        return failed(format!("HTTP {} {}", page.status, page.status_text));
    }
    let path_is_pdf = {
        let p = parsed.path().to_lowercase();
        p.ends_with(".pdf")
    };
    if !page.content_type.to_lowercase().contains("application/pdf") && !path_is_pdf {
        let base = page
            .content_type
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_string();
        let shown = if base.is_empty() {
            "unknown".to_string()
        } else {
            base
        };
        return failed(format!("Not a PDF (content-type {shown})"));
    }
    if page.content_length.is_some_and(|n| n > MAX_PDF_BYTES) {
        return failed("PDF too large (over 25 MB)".to_string());
    }
    if page.body.is_empty() {
        return failed("Empty response".to_string());
    }
    if page.body.len() as u64 > MAX_PDF_BYTES {
        return failed("PDF too large (over 25 MB)".to_string());
    }
    let file_path = match write_pdf_download(dir, url, &page.body) {
        Ok(p) => p,
        Err(e) => return failed(e.to_string()),
    };
    if lh_media::probe_pdf(&file_path).is_err() {
        let _ = std::fs::remove_file(&file_path);
        return failed("The download is not a readable PDF".to_string());
    }
    match lh_media::pdf_info(&file_path) {
        Ok(info) => pdf_object_result(json!({
            "path": file_path.to_string_lossy(),
            "url": url,
            "page_count": info.page_count,
            "size_class": pdf_size_class(info.page_count),
            "mean_text_length": info.mean_text_length,
            "flagged_pages": flagged_pages(&info),
        })),
        Err(e) => failed(e),
    }
}

/// TS `truncate` (web.ts:49-52). Lengths are Unicode chars here; TS
/// slices UTF-16 code units — a divergence only past the 40k cap.
fn truncate(text: &str) -> String {
    if text.chars().count() <= MAX_CONTENT_CHARS {
        return text.to_string();
    }
    let head: String = text.chars().take(MAX_CONTENT_CHARS).collect();
    format!("{head}\n\n[Truncated at {MAX_CONTENT_CHARS} characters]")
}

/// WHATWG `new URL` acceptance for the tool's gate (web.ts:170-180):
/// http(s) scheme + a non-empty host, no whitespace anywhere.
fn valid_http_url(url: &str) -> bool {
    if url.chars().any(char::is_whitespace) {
        return false;
    }
    let rest = ["http://", "https://"].iter().find_map(|p| {
        url.get(..p.len())
            .filter(|s| s.eq_ignore_ascii_case(p))
            .map(|_| &url[p.len()..])
    });
    let Some(rest) = rest else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_port = authority.rsplit('@').next().unwrap_or_default();
    if let Some(stripped) = host_port.strip_prefix('[') {
        return stripped.contains(']');
    }
    !host_port.split(':').next().unwrap_or_default().is_empty()
}

/// `fetchAndExtract` (web.ts:83-123) over the [`WebFetch`] seam.
async fn fetch_and_extract(fetcher: &dyn WebFetch, url: &str) -> Result<String, String> {
    let page = fetcher
        .get(
            url,
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        )
        .await?;
    if !(200..300).contains(&page.status) {
        return Err(format!("HTTP {} {}", page.status, page.status_text));
    }
    let source_line = format!(
        "Source: {} (HTTP {})",
        if page.final_url.is_empty() {
            url
        } else {
            page.final_url.as_str()
        },
        page.status
    );
    let content_type = page.content_type.as_str();
    if content_type.contains("application/pdf") {
        // Pointer, not dead-end (web.ts:100-104). The PDF tools behind
        // it land in D4; the researcher is told to call web_fetch_pdf.
        return Ok(
            "web_fetch: this URL is a PDF document — call web_fetch_pdf on it to download and read it."
                .to_string(),
        );
    }
    if ["image/", "audio/", "video/", "zip", "octet-stream"]
        .iter()
        .any(|p| content_type.contains(p))
    {
        let base = content_type.split(';').next().unwrap_or_default();
        return Err(format!("Unsupported content type: {base}"));
    }
    if page.content_length.is_some_and(|n| n > MAX_RESPONSE_BYTES) {
        return Err("Response too large".to_string());
    }
    if !content_type.contains("html") {
        return Ok(format!("{}\n\n{}", source_line, truncate(&page.body)));
    }
    if let Some((title, markdown)) = html_to_markdown(&page.body) {
        let header = if title.is_empty() {
            format!("{source_line}\n\n---\n\n")
        } else {
            format!("# {title}\n\n{source_line}\n\n---\n\n")
        };
        return Ok(format!("{}{}", header, truncate(&markdown)));
    }
    // Readability failed — likely JS-rendered. Try Jina Reader
    // (web.ts:55-72,119-122).
    if let Ok(jina) = fetcher
        .get(&format!("https://r.jina.ai/{url}"), "text/markdown")
        .await
    {
        if (200..300).contains(&jina.status) {
            if let Some(marker) = jina.body.find("Markdown Content:") {
                let markdown = jina.body[marker + "Markdown Content:".len()..].trim();
                if markdown.chars().count() >= MIN_USEFUL_CONTENT
                    && !markdown.starts_with("Loading...")
                {
                    return Ok(truncate(markdown));
                }
            }
        }
    }
    Err("Could not extract readable content (the page may be JavaScript-rendered)".to_string())
}

/// The `web_fetch` tool body (web.ts:169-186): never an error result —
/// every failure is a clear string the researcher can adapt to.
pub(crate) async fn execute_web_fetch(fetcher: &dyn WebFetch, url: &str) -> ToolResult {
    if !valid_http_url(url) {
        return ToolResult::text(format!("web_fetch failed: invalid URL \"{url}\""));
    }
    match fetch_and_extract(fetcher, url).await {
        Ok(text) => ToolResult::text(text),
        Err(e) => ToolResult::text(format!("web_fetch failed for {url}: {e}")),
    }
}

/// The `web_search` tool body (web.ts:146-159): provider absent →
/// honest unavailable string; provider failure → `web_search failed: …`
/// string; success → the hits array as JSON text.
pub(crate) async fn execute_web_search(
    provider: Option<&dyn SearchProvider>,
    query: &str,
    count: u32,
) -> ToolResult {
    let Some(provider) = provider else {
        return ToolResult::text(SEARCH_UNAVAILABLE);
    };
    match provider.search(query, count).await {
        Ok(hits) => ToolResult::text(
            serde_json::to_string(&Value::Array(
                hits.iter()
                    .map(|h| json!({"title": h.title, "url": h.url, "snippet": h.snippet}))
                    .collect(),
            ))
            .unwrap_or_else(|_| "[]".to_string()),
        ),
        Err(e) => ToolResult::text(format!("web_search failed: {e}")),
    }
}

// ─── HTML → markdown (the Readability approximation) ────────────────────────

/// Case-insensitive (ASCII) substring search; `needle` must be lowercase
/// ASCII. Byte offsets stay valid in `hay` because '<'/'/' etc. are
/// ASCII and UTF-8 continuation bytes never alias them.
fn find_ci(hay: &str, needle: &str, from: usize) -> Option<usize> {
    let h = hay.as_bytes();
    let n = needle.as_bytes();
    if from > h.len() || n.is_empty() || h.len() < n.len() {
        return None;
    }
    let mut i = from;
    while i + n.len() <= h.len() {
        if h[i..i + n.len()]
            .iter()
            .zip(n.iter())
            .all(|(a, b)| a.to_ascii_lowercase() == *b)
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Index of the '>' closing the tag opened at `lt`, respecting quotes.
fn tag_gt(s: &str, lt: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = lt + 1;
    while i < bytes.len() {
        match quote {
            Some(q) => {
                if bytes[i] == q {
                    quote = None;
                }
            }
            None => match bytes[i] {
                b'"' | b'\'' => quote = Some(bytes[i]),
                b'>' => return Some(i),
                _ => {}
            },
        }
        i += 1;
    }
    None
}

fn tag_name_at(s: &str, lt: usize) -> (String, bool) {
    // (lowercased name, closing?) for the tag starting at `lt` ("<").
    let bytes = s.as_bytes();
    let mut i = lt + 1;
    let closing = i < bytes.len() && bytes[i] == b'/';
    if closing {
        i += 1;
    }
    let start = i;
    while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
        i += 1;
    }
    (s[start..i].to_ascii_lowercase(), closing)
}

fn is_name_boundary(s: &str, after: usize) -> bool {
    match s.as_bytes().get(after) {
        None => true,
        Some(b) => matches!(b, b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r' | 0x0c),
    }
}

/// The inner HTML of the first `<tag>…</tag>` block (same-tag nesting
/// counted), or None.
fn inner_of_block(html: &str, tag: &str) -> Option<String> {
    let open_needle = format!("<{tag}");
    let close_needle = format!("</{tag}");
    let lt = find_ci(html, &open_needle, 0)?;
    if !is_name_boundary(html, lt + open_needle.len()) {
        return None;
    }
    let gt = tag_gt(html, lt)?;
    let mut depth = 1usize;
    let mut pos = gt + 1;
    loop {
        let next_open = find_ci(html, &open_needle, pos)
            .filter(|p| is_name_boundary(html, p + open_needle.len()));
        let next_close = find_ci(html, &close_needle, pos)
            .filter(|p| is_name_boundary(html, p + close_needle.len()));
        match (next_open, next_close) {
            (Some(o), Some(c)) if o < c => {
                depth += 1;
                pos = o + open_needle.len();
            }
            (_, Some(c)) => {
                depth -= 1;
                if depth == 0 {
                    return Some(html[gt + 1..c].to_string());
                }
                pos = c + close_needle.len();
            }
            _ => return None,
        }
    }
}

/// Remove every `<tag>…</tag>` block (same-tag nesting counted).
fn remove_tag_blocks(html: &str, tag: &str) -> String {
    let open_needle = format!("<{tag}");
    let close_needle = format!("</{tag}");
    let mut out = html.to_string();
    let mut search_from = 0;
    loop {
        let Some(lt) = find_ci(&out, &open_needle, search_from) else {
            return out;
        };
        if !is_name_boundary(&out, lt + open_needle.len()) {
            // e.g. <navigation> — step past this occurrence.
            search_from = lt + open_needle.len();
            continue;
        }
        let Some(gt) = tag_gt(&out, lt) else {
            return out;
        };
        let mut depth = 1usize;
        let mut pos = gt + 1;
        let mut close_end: Option<usize> = None;
        loop {
            let next_open = find_ci(&out, &open_needle, pos)
                .filter(|p| is_name_boundary(&out, p + open_needle.len()));
            let next_close = find_ci(&out, &close_needle, pos)
                .filter(|p| is_name_boundary(&out, p + close_needle.len()));
            match (next_open, next_close) {
                (Some(o), Some(c)) if o < c => {
                    depth += 1;
                    pos = o + open_needle.len();
                }
                (_, Some(c)) => {
                    depth -= 1;
                    if depth == 0 {
                        close_end = tag_gt(&out, c).map(|g| g + 1);
                        break;
                    }
                    pos = c + close_needle.len();
                }
                _ => break,
            }
        }
        let Some(end) = close_end else {
            return out;
        };
        out.replace_range(lt..end, "");
        search_from = lt;
    }
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos + 1..];
        let Some(semi) = tail.find(';') else {
            out.push('&');
            rest = tail;
            continue;
        };
        if semi > 12 {
            out.push('&');
            rest = tail;
            continue;
        }
        let decoded: Option<String> = match &tail[..semi] {
            "amp" => Some("&".into()),
            "lt" => Some("<".into()),
            "gt" => Some(">".into()),
            "quot" => Some("\"".into()),
            "apos" => Some("'".into()),
            "nbsp" => Some(" ".into()),
            other => {
                let num = other
                    .strip_prefix("#x")
                    .or_else(|| other.strip_prefix("#X"));
                let code = if let Some(hex) = num {
                    u32::from_str_radix(hex, 16).ok()
                } else if let Some(dec) = other.strip_prefix('#') {
                    dec.parse::<u32>().ok()
                } else {
                    None
                };
                code.and_then(char::from_u32).map(|c| c.to_string())
            }
        };
        match decoded {
            Some(d) => {
                out.push_str(&d);
                rest = &tail[semi + 1..];
            }
            None => {
                out.push('&');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Text content of an HTML fragment: tags stripped, entities decoded,
/// whitespace collapsed (the inline-text rule used inside headings,
/// links, code spans).
fn inline_text(fragment: &str) -> String {
    let mut out = String::new();
    let mut pos = 0;
    while pos < fragment.len() {
        match fragment[pos..].find('<') {
            Some(rel) => {
                out.push_str(&fragment[pos..pos + rel]);
                let lt = pos + rel;
                pos = tag_gt(fragment, lt)
                    .map(|g| g + 1)
                    .unwrap_or(fragment.len());
            }
            None => {
                out.push_str(&fragment[pos..]);
                break;
            }
        }
    }
    collapse_ws(&decode_entities(&out))
}

fn attr_value(tag_inner: &str, name: &str) -> Option<String> {
    // tag_inner: everything between the tag name and '>'.
    let lower = tag_inner.to_ascii_lowercase();
    let mut from = 0;
    while let Some(rel) = lower[from..].find(name) {
        let at = from + rel;
        let before_ok = at == 0
            || matches!(
                lower.as_bytes()[at - 1],
                b' ' | b'\t' | b'\n' | b'\r' | b'/'
            );
        let after = at + name.len();
        if before_ok {
            let tail = tag_inner[after..].trim_start();
            if let Some(eq) = tail.strip_prefix('=') {
                let v = eq.trim_start();
                if let Some(rest) = v.strip_prefix('"') {
                    return Some(rest.split('"').next().unwrap_or_default().to_string());
                }
                if let Some(rest) = v.strip_prefix('\'') {
                    return Some(rest.split('\'').next().unwrap_or_default().to_string());
                }
                let end = v
                    .find(|c: char| c.is_whitespace() || c == '>')
                    .unwrap_or(v.len());
                return Some(v[..end].to_string());
            }
        }
        from = at + name.len();
    }
    None
}

/// Pull `<pre>…</pre>` blocks out as fenced-code placeholders (their
/// internal whitespace must survive the converter's collapsing).
fn extract_pres(html: &str) -> (String, Vec<String>) {
    let mut pres: Vec<String> = Vec::new();
    let mut out = html.to_string();
    while let Some(lt) = find_ci(&out, "<pre", 0) {
        if !is_name_boundary(&out, lt + 4) {
            break;
        }
        let Some(gt) = tag_gt(&out, lt) else {
            break;
        };
        let Some(close) = find_ci(&out, "</pre", gt + 1) else {
            break;
        };
        let Some(close_gt) = tag_gt(&out, close) else {
            break;
        };
        let inner = &out[gt + 1..close];
        let text = {
            let stripped = inline_text_preserving(inner);
            stripped.trim_matches('\n').to_string()
        };
        let idx = pres.len();
        pres.push(format!("```\n{text}\n```"));
        out.replace_range(lt..close_gt + 1, &format!("\n\n\u{e000}{idx}\u{e001}\n\n"));
    }
    (out, pres)
}

/// Pre content: tags stripped, entities decoded, newlines kept.
fn inline_text_preserving(fragment: &str) -> String {
    let mut out = String::new();
    let mut pos = 0;
    while pos < fragment.len() {
        match fragment[pos..].find('<') {
            Some(rel) => {
                out.push_str(&fragment[pos..pos + rel]);
                let lt = pos + rel;
                pos = tag_gt(fragment, lt)
                    .map(|g| g + 1)
                    .unwrap_or(fragment.len());
            }
            None => {
                out.push_str(&fragment[pos..]);
                break;
            }
        }
    }
    decode_entities(&out)
}

/// Convert one HTML region to markdown (chrome already stripped).
/// Turndown-shaped output; not byte-identical to Turndown.
fn region_to_markdown(region: &str) -> String {
    let (work, pres) = extract_pres(region);
    let mut out = String::new();
    let mut pos = 0;
    let push_text = |out: &mut String, raw: &str| {
        let decoded = decode_entities(raw);
        // Collapse whitespace runs but keep a single space at edges.
        let mut last_space = false;
        for ch in decoded.chars() {
            if ch.is_whitespace() {
                if !last_space {
                    out.push(' ');
                }
                last_space = true;
            } else {
                out.push(ch);
                last_space = false;
            }
        }
    };
    while pos < work.len() {
        let lt_rel = work[pos..].find('<');
        let Some(rel) = lt_rel else {
            push_text(&mut out, &work[pos..]);
            break;
        };
        push_text(&mut out, &work[pos..pos + rel]);
        let lt = pos + rel;
        // Comments / declarations: drop to their terminator.
        if work[lt..].starts_with("<!--") {
            pos = work[lt + 4..]
                .find("-->")
                .map(|e| lt + 4 + e + 3)
                .unwrap_or(work.len());
            continue;
        }
        let Some(gt) = tag_gt(&work, lt) else {
            push_text(&mut out, "<");
            pos = lt + 1;
            continue;
        };
        let (name, closing) = tag_name_at(&work, lt);
        let inner_attrs = {
            let name_end = lt + 1 + if closing { 1 } else { 0 } + name.len();
            if name_end <= gt {
                &work[name_end..gt]
            } else {
                ""
            }
        };
        let after = gt + 1;
        match name.as_str() {
            "br" if !closing => out.push('\n'),
            "hr" if !closing => out.push_str("\n\n---\n\n"),
            "p" => out.push_str("\n\n"),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" if !closing => {
                // `name` is `h<digit>`: the digit is the markdown level
                // (the previous `name.len()` was always 2).
                let level = (name.as_bytes()[1] - b'0') as usize;
                let close_needle = format!("</{name}");
                let end = find_ci(&work, &close_needle, after)
                    .and_then(|c| tag_gt(&work, c).map(|g| g + 1))
                    .unwrap_or(work.len());
                let inner_end = find_ci(&work, &close_needle, after).unwrap_or(work.len());
                out.push_str(&format!(
                    "\n\n{} {}\n\n",
                    "#".repeat(level),
                    inline_text(&work[after..inner_end])
                ));
                pos = end;
                continue;
            }
            "code" if !closing => {
                let end = find_ci(&work, "</code", after)
                    .and_then(|c| tag_gt(&work, c).map(|g| g + 1))
                    .unwrap_or(work.len());
                let inner_end = find_ci(&work, "</code", after).unwrap_or(work.len());
                let text = inline_text(&work[after..inner_end]);
                if text.contains('`') {
                    out.push_str(&format!("`` {text} ``"));
                } else {
                    out.push_str(&format!("`{text}`"));
                }
                pos = end;
                continue;
            }
            "a" if !closing => {
                let href = attr_value(inner_attrs, "href").unwrap_or_default();
                let end = find_ci(&work, "</a", after)
                    .and_then(|c| tag_gt(&work, c).map(|g| g + 1))
                    .unwrap_or(work.len());
                let inner_end = find_ci(&work, "</a", after).unwrap_or(work.len());
                let text = inline_text(&work[after..inner_end]);
                let href = decode_entities(&href);
                if href.is_empty() {
                    out.push_str(&text);
                } else if text.is_empty() {
                    out.push_str(&href);
                } else {
                    out.push_str(&format!("[{text}]({href})"));
                }
                pos = end;
                continue;
            }
            "img" if !closing => {
                let alt = decode_entities(&attr_value(inner_attrs, "alt").unwrap_or_default());
                let src = decode_entities(&attr_value(inner_attrs, "src").unwrap_or_default());
                if !src.is_empty() {
                    out.push_str(&format!("![{alt}]({src})"));
                } else if !alt.is_empty() {
                    out.push_str(&alt);
                }
            }
            "li" if !closing => out.push_str("\n- "),
            "li" => out.push('\n'),
            "ul" | "ol" => {
                if closing {
                    out.push('\n');
                }
            }
            "blockquote" if !closing => out.push_str("\n\n> "),
            "blockquote" => out.push_str("\n\n"),
            "strong" | "b" => out.push_str("**"),
            "em" | "i" => out.push('*'),
            "script" | "style" if !closing => {
                let close_needle = format!("</{name}");
                pos = find_ci(&work, &close_needle, after)
                    .and_then(|c| tag_gt(&work, c).map(|g| g + 1))
                    .unwrap_or(work.len());
                continue;
            }
            "div" | "section" | "article" | "main" | "header" | "footer" | "table" | "tr" => {
                if closing || name == "div" || name == "section" {
                    out.push_str("\n\n");
                }
            }
            "td" | "th" if closing => out.push_str(" | "),
            _ => {}
        }
        pos = after;
    }
    // Cleanup before placeholder restore (placeholders are single
    // tokens that must survive line trimming untouched inside).
    let cleaned: Vec<String> = out
        .lines()
        .map(|l| l.trim_end().to_string())
        .collect::<Vec<_>>()
        .join("\n")
        .lines()
        .map(|l| l.to_string())
        .collect();
    let mut text = cleaned.join("\n");
    while text.contains("\n\n\n") {
        text = text.replace("\n\n\n", "\n\n");
    }
    for (i, block) in pres.iter().enumerate() {
        text = text.replace(&format!("\u{e000}{i}\u{e001}"), block);
    }
    text.trim().to_string()
}

/// HTML → (title, markdown), or None when the extraction is not useful
/// (< 200 chars after trim — `MIN_USEFUL_CONTENT`, web.ts:79). The
/// Readability approximation described in the module doc.
fn html_to_markdown(html: &str) -> Option<(String, String)> {
    let title = inner_of_block(html, "title")
        .map(|t| inline_text(&t))
        .filter(|t| !t.is_empty())
        .or_else(|| {
            inner_of_block(html, "h1")
                .map(|h| inline_text(&h))
                .filter(|t| !t.is_empty())
        })
        .unwrap_or_default();
    let region = inner_of_block(html, "article")
        .or_else(|| inner_of_block(html, "main"))
        .or_else(|| inner_of_block(html, "body"))
        .unwrap_or_else(|| html.to_string());
    let mut work = region;
    for tag in [
        "head", "script", "style", "nav", "footer", "aside", "form", "noscript", "iframe", "svg",
    ] {
        work = remove_tag_blocks(&work, tag);
    }
    // HTML comments go before token conversion.
    while let Some(open) = find_ci(&work, "<!--", 0) {
        match find_ci(&work, "-->", open + 4) {
            Some(close) => work.replace_range(open..close + 3, ""),
            None => break,
        }
    }
    let markdown = region_to_markdown(&work);
    if markdown.trim().chars().count() < MIN_USEFUL_CONTENT {
        return None;
    }
    Some((title, markdown))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    // parity: src/core/search.ts:32-38 + src/server/search.ts:249-276
    #[test]
    fn resolve_engine_pin_and_auto_order() {
        let keyed = |envs: &[&str]| {
            let owned: Vec<String> = envs.iter().map(|s| s.to_string()).collect();
            move |env: &str| owned.iter().any(|e| e == env).then(|| "k".to_string())
        };
        // Auto-pick order: tavily → brave → exa → firecrawl → ollama.
        let (id, _) = resolve_engine(None, &keyed(&["OLLAMA_API_KEY", "BRAVE_API_KEY"])).unwrap();
        assert_eq!(id, "brave");
        let (id, _) = resolve_engine(None, &keyed(&["FIRECRAWL_API_KEY", "EXA_API_KEY"])).unwrap();
        assert_eq!(id, "exa");
        // Explicit pin wins when keyed…
        let (id, _) = resolve_engine(
            Some("ollama"),
            &keyed(&["OLLAMA_API_KEY", "TAVILY_API_KEY"]),
        )
        .unwrap();
        assert_eq!(id, "ollama");
        // …and never falls back when its key is missing.
        assert!(resolve_engine(Some("exa"), &keyed(&["TAVILY_API_KEY"])).is_none());
        assert!(resolve_engine(None, &keyed(&[])).is_none());
        assert!(resolve_engine(Some("google"), &keyed(&["TAVILY_API_KEY"])).is_none());
    }

    struct StubProvider {
        id: &'static str,
        result: Result<Vec<SearchHit>, String>,
        calls: std::sync::Mutex<Vec<(String, u32)>>,
    }

    #[async_trait]
    impl SearchProvider for StubProvider {
        fn id(&self) -> &str {
            self.id
        }
        async fn search(&self, query: &str, count: u32) -> Result<Vec<SearchHit>, String> {
            self.calls.lock().unwrap().push((query.to_string(), count));
            match &self.result {
                Ok(h) => Ok(h.clone()),
                Err(e) => Err(e.clone()),
            }
        }
    }

    fn hit() -> SearchHit {
        SearchHit {
            title: "sigma.js".into(),
            url: "https://www.sigmajs.org/".into(),
            snippet: "v3 released".into(),
        }
    }

    // parity: web.ts:146-159 — keyless, failure, and success shapes.
    #[tokio::test]
    async fn web_search_tool_shapes() {
        let none = execute_web_search(None, "q", 5).await;
        assert!(!none.is_error);
        assert_eq!(none.content[0]["text"], SEARCH_UNAVAILABLE);

        let failing = StubProvider {
            id: "tavily",
            result: Err("Tavily search API 401: bad key".into()),
            calls: Default::default(),
        };
        let failed = execute_web_search(Some(&failing), "sigma.js latest", 5).await;
        assert!(
            !failed.is_error,
            "the failure is a tool string, not an error result"
        );
        assert_eq!(
            failed.content[0]["text"],
            "web_search failed: Tavily search API 401: bad key"
        );

        let ok = StubProvider {
            id: "tavily",
            result: Ok(vec![hit()]),
            calls: Default::default(),
        };
        let done = execute_web_search(Some(&ok), "sigma.js latest version", 5).await;
        let text = done.content[0]["text"].as_str().unwrap();
        assert!(
            text.contains("\"url\":\"https://www.sigmajs.org/\""),
            "{text}"
        );
        assert_eq!(
            ok.calls.lock().unwrap().as_slice(),
            [("sigma.js latest version".to_string(), 5)]
        );
    }

    #[derive(Default)]
    struct StubFetch {
        pages: HashMap<String, FetchedPage>,
    }

    #[async_trait]
    impl WebFetch for StubFetch {
        async fn get(&self, url: &str, _accept: &str) -> Result<FetchedPage, String> {
            // The Jina URL is composed by fetch_and_extract; serve it via
            // its own key when a fixture provides one.
            self.pages
                .get(url)
                .cloned()
                .ok_or_else(|| format!("no stub page for {url}"))
        }
    }

    fn page(status: u16, ct: &str, body: &str) -> FetchedPage {
        FetchedPage {
            status,
            status_text: if status == 404 {
                "Not Found".into()
            } else {
                "OK".into()
            },
            final_url: String::new(),
            content_type: ct.into(),
            content_length: None,
            body: body.into(),
        }
    }

    fn fetcher_with(pairs: Vec<(&str, FetchedPage)>) -> StubFetch {
        StubFetch {
            pages: pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
        }
    }

    const LONG: &str = "Sigma.js is a JavaScript library for drawing and exploring graphs in the browser without any server round trip at all. Version three keeps the familiar API while adding first class support for WebGL2 rendering, faster layout passes, and a much smaller bundle for everyday embedding in teaching pages everywhere.";

    fn article_html(title: &str, body: &str) -> String {
        format!(
            "<!DOCTYPE html><html><head><title>{title}</title><script>track()</script><style>.x{{}}</style></head><body><nav>Menu Home About</nav><article><h1>Heading One</h1><p>{body} See the <a href=\"https://example.com/docs\">docs page</a> for details.</p><ul><li>first point</li><li>second point</li></ul><pre>fn main() {{\n    go();\n}}</pre></article><footer>Copyright</footer></body></html>"
        )
    }

    // parity: web.ts:83-122 — HTML happy path: title header, Source
    // line, markdown body; chrome stripped.
    #[tokio::test]
    async fn fetch_extracts_article_markdown() {
        let html = article_html("Sigma.js docs", LONG);
        let f = fetcher_with(vec![(
            "https://example.com/a",
            page(200, "text/html; charset=utf-8", &html),
        )]);
        let out = fetch_and_extract(&f, "https://example.com/a")
            .await
            .unwrap();
        assert!(
            out.starts_with(
                "# Sigma.js docs\n\nSource: https://example.com/a (HTTP 200)\n\n---\n\n"
            ),
            "{out}"
        );
        assert!(!out.contains("<h1"), "no raw h-tags survive: {out}");
        assert!(out.contains("\n# Heading One\n"), "{out}");
        assert!(
            out.contains("[docs page](https://example.com/docs)"),
            "{out}"
        );
        assert!(out.contains("- first point"), "{out}");
        assert!(out.contains("```\nfn main() {"), "{out}");
        assert!(
            out.contains("    go();"),
            "pre indentation preserved: {out}"
        );
        assert!(!out.contains("Menu Home"), "nav stripped: {out}");
        assert!(!out.contains("Copyright"), "footer stripped: {out}");
        assert!(!out.contains("track()"), "script stripped: {out}");
    }

    // parity: web.ts:112 — non-HTML passes through with the Source line.
    #[tokio::test]
    async fn fetch_plain_text_passthrough() {
        let f = fetcher_with(vec![(
            "https://example.com/t",
            page(200, "text/plain", "plain body text"),
        )]);
        let out = fetch_and_extract(&f, "https://example.com/t")
            .await
            .unwrap();
        assert_eq!(
            out,
            "Source: https://example.com/t (HTTP 200)\n\nplain body text"
        );
    }

    // parity: web.ts:92,100-109 — HTTP error, PDF pointer, unsupported
    // content type, oversize header.
    #[tokio::test]
    async fn fetch_rejection_shapes() {
        let f = fetcher_with(vec![
            ("https://x.test/404", page(404, "text/html", "nope")),
            (
                "https://x.test/doc.pdf",
                page(200, "application/pdf", "%PDF"),
            ),
            (
                "https://x.test/img.png",
                page(200, "image/png; charset=binary", ""),
            ),
        ]);
        assert_eq!(
            fetch_and_extract(&f, "https://x.test/404")
                .await
                .unwrap_err(),
            "HTTP 404 Not Found"
        );
        assert_eq!(
            fetch_and_extract(&f, "https://x.test/doc.pdf").await.unwrap(),
            "web_fetch: this URL is a PDF document — call web_fetch_pdf on it to download and read it."
        );
        assert_eq!(
            fetch_and_extract(&f, "https://x.test/img.png")
                .await
                .unwrap_err(),
            "Unsupported content type: image/png"
        );
        let mut big = page(200, "text/html", "x");
        big.content_length = Some(MAX_RESPONSE_BYTES + 1);
        let f = fetcher_with(vec![("https://x.test/big", big)]);
        assert_eq!(
            fetch_and_extract(&f, "https://x.test/big")
                .await
                .unwrap_err(),
            "Response too large"
        );
    }

    // parity: web.ts:114-122 — short extraction falls to Jina; both
    // failing surfaces the honest error.
    #[tokio::test]
    async fn fetch_jina_fallback_and_failure() {
        let tiny = "<html><head><title>T</title></head><body><p>tiny</p></body></html>";
        let jina_body = format!("Title: T\n\nMarkdown Content:\n\n{}", "x".repeat(250));
        let f = fetcher_with(vec![
            ("https://x.test/js", page(200, "text/html", tiny)),
            (
                "https://r.jina.ai/https://x.test/js",
                page(200, "text/markdown", &jina_body),
            ),
        ]);
        let out = fetch_and_extract(&f, "https://x.test/js").await.unwrap();
        assert_eq!(out, "x".repeat(250));

        let f2 = fetcher_with(vec![("https://x.test/js2", page(200, "text/html", tiny))]);
        assert_eq!(
            fetch_and_extract(&f2, "https://x.test/js2")
                .await
                .unwrap_err(),
            "Could not extract readable content (the page may be JavaScript-rendered)"
        );
    }

    // parity: web.ts:169-186 — invalid URL and failure strings.
    #[tokio::test]
    async fn web_fetch_tool_strings() {
        let f = StubFetch::default();
        let bad = execute_web_fetch(&f, "ftp://x.test/a").await;
        assert_eq!(
            bad.content[0]["text"],
            "web_fetch failed: invalid URL \"ftp://x.test/a\""
        );
        assert!(!bad.is_error);
        let missing = execute_web_fetch(&f, "https://x.test/none").await;
        assert_eq!(
            missing.content[0]["text"],
            "web_fetch failed for https://x.test/none: no stub page for https://x.test/none"
        );
    }

    // HTML fixtures for the converter (derived from web.ts:74-81
    // Readability/Turndown behavior by reading; see module doc).
    #[test]
    fn html_fixtures_convert() {
        // Fixture 1: article with heading/link/list (above LONG floor).
        let html = article_html("T", LONG);
        let (title, md) = html_to_markdown(&html).unwrap();
        assert_eq!(title, "T");
        assert!(md.contains("**") || md.contains("Heading One"));
        // Fixture 2: no article/main — body region, entities, inline
        // code + emphasis.
        let body2 = format!(
            "<html><body><p>{LONG}</p><p>Use <code>render()</code> &amp; <em>now</em> &lt;today&gt;.</p></body></html>"
        );
        let (_, md2) = html_to_markdown(&body2).unwrap();
        assert!(md2.contains("`render()`"), "{md2}");
        assert!(md2.contains("& *now*"), "{md2}");
        assert!(md2.contains("<today>"), "{md2}");
        // Fixture 3: too-short content is not useful (web.ts:79).
        assert!(html_to_markdown("<html><body><p>short</p></body></html>").is_none());
        // Fixture 4: entities numeric + image alt.
        let body4 = format!(
            "<html><body><article><p>{LONG}</p><p>&#72;&#105; <img alt=\"A diagram\" src=\"https://x.test/d.png\"></p></article></body></html>"
        );
        let (_, md4) = html_to_markdown(&body4).unwrap();
        assert!(md4.contains("Hi"), "{md4}");
        assert!(md4.contains("![A diagram](https://x.test/d.png)"), "{md4}");
    }

    // Heading conversion: h1..h6 map to markdown levels 1..6 (the tag
    // digit, not the tag-name length — which is always 2).
    #[test]
    fn html_headings_keep_their_levels() {
        for (tag, level) in [
            ("h1", 1),
            ("h2", 2),
            ("h3", 3),
            ("h4", 4),
            ("h5", 5),
            ("h6", 6),
        ] {
            let html = format!("<{tag}>Heading</{tag}>");
            assert_eq!(
                region_to_markdown(&html),
                format!("{} Heading", "#".repeat(level)),
                "{tag}"
            );
        }
    }

    // ─── SSRF guard (safe-fetch.ts; D22 interim fix) ─────────────────────

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    // parity: safe-fetch.ts:16-32 NON_PUBLIC v4 ranges (each range's
    // edges + just-outside neighbors); safe-fetch.test.ts:40-54.
    #[test]
    fn public_ip_v4_table() {
        let blocked = [
            "0.0.0.0",
            "0.255.255.255", // 0.0.0.0/8 "this network"
            "10.0.0.0",
            "10.255.255.255", // private
            "100.64.0.0",
            "100.127.255.255", // CGNAT
            "127.0.0.0",
            "127.0.0.1",
            "127.255.255.254", // loopback
            "169.254.0.0",
            "169.254.169.254",
            "169.254.255.255", // link-local/metadata
            "172.16.0.0",
            "172.31.255.255", // private
            "192.0.0.0",
            "192.0.0.255", // IETF protocol assignments
            "192.0.2.0",
            "192.0.2.255", // documentation
            "192.88.99.0",
            "192.88.99.255", // 6to4 relay anycast
            "192.168.0.0",
            "192.168.1.1",
            "192.168.255.255", // private
            "198.18.0.0",
            "198.19.255.255", // benchmarking
            "198.51.100.0",
            "198.51.100.255", // documentation
            "203.0.113.0",
            "203.0.113.255", // documentation
            "224.0.0.0",
            "224.0.0.1",
            "239.255.255.255", // multicast
            "240.0.0.0",
            "255.255.255.255", // reserved, broadcast
        ];
        for s in blocked {
            assert!(!is_public_ip(ip(s)), "v4 must be blocked: {s}");
        }
        let public = [
            "1.0.0.0",
            "9.255.255.255",
            "11.0.0.0",
            "100.63.255.255",
            "100.128.0.0",
            "126.255.255.255",
            "128.0.0.0",
            "169.253.255.255",
            "169.255.0.0",
            "172.15.255.255",
            "172.32.0.1",
            "191.255.255.255",
            "192.0.1.0",
            "192.0.3.0",
            "192.88.98.255",
            "192.88.100.0",
            "192.167.255.255",
            "192.169.0.0",
            "198.17.255.255",
            "198.20.0.0",
            "198.51.99.255",
            "198.51.101.0",
            "203.0.112.255",
            "203.0.114.0",
            "223.255.255.255", // just outside every range
            "8.8.8.8",
            "1.1.1.1",
            "93.184.215.14", // public controls
        ];
        for s in public {
            assert!(is_public_ip(ip(s)), "v4 must be public: {s}");
        }
    }

    // parity: safe-fetch.ts:33-44 NON_PUBLIC v6 ranges (edges +
    // neighbors) + the ::ffff: mapping at :49-53; safe-fetch.test.ts:43-53.
    #[test]
    fn public_ip_v6_table() {
        let blocked = [
            "::",  // unspecified /128 exactly
            "::1", // loopback /128 exactly
            "64:ff9b::",
            "64:ff9b::a00:1",
            "64:ff9b::ffff:ffff", // NAT64 /96
            "64:ff9b:1::",
            "64:ff9b:1:ffff:ffff:ffff:ffff:ffff", // local-use NAT64 /48
            "100::",
            "100:0:0:0:ffff:ffff:ffff:ffff", // discard-only /64
            "2001:db8::",
            "2001:db8:ffff:ffff:ffff:ffff:ffff:ffff", // documentation /32
            "2002::",
            "2002:a00:1::",
            "2002:ffff:ffff:ffff:ffff:ffff:ffff:ffff", // 6to4 /16
            "fc00::",
            "fc00::1",
            "fd00::1",
            "fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff", // ULA /7
            "fe80::",
            "fe80::1",
            "febf:ffff:ffff:ffff:ffff:ffff:ffff:ffff", // link-local /10
            "ff00::",
            "ff02::1",
            "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff", // multicast /8
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:192.168.0.1", // mapped: judged as the embedded v4
        ];
        for s in blocked {
            assert!(!is_public_ip(ip(s)), "v6 must be blocked: {s}");
        }
        let public = [
            "::2",                                // only :: and ::1 themselves are listed
            "64:ff9b:0:ffff:ffff:ffff:ffff:ffff", // outside the /96 (4th seg != 0)
            "64:ff9b:2::",
            "64:ff9c::", // outside /48 and /96
            "100:0:0:1::",
            "101::",
            "ff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "2001:db7:ffff:ffff:ffff:ffff:ffff:ffff",
            "2001:db9::",
            "2001:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "2003::",
            "fbff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "fe00::",
            "fe7f:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "fec0::",
            "feff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "2606:4700:4700::1111",
            "2a00:1450:4001:80b::200e", // public controls
            "::ffff:8.8.8.8",
            "::ffff:93.184.215.14", // mapped public v4
        ];
        for s in public {
            assert!(is_public_ip(ip(s)), "v6 must be public: {s}");
        }
    }

    struct StubResolver {
        by_host: HashMap<String, Vec<IpAddr>>,
    }

    #[async_trait]
    impl HostAddrResolver for StubResolver {
        async fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
            self.by_host
                .get(host)
                .map(|ips| ips.iter().map(|i| SocketAddr::new(*i, port)).collect())
                .ok_or_else(|| format!("no stub resolution for {host}"))
        }
    }

    fn transport_resp(status: u16, ct: &str, chunks: Vec<Vec<u8>>) -> TransportResponse {
        TransportResponse {
            status,
            status_text: if status == 302 {
                "Found".into()
            } else {
                "OK".into()
            },
            content_type: ct.into(),
            content_length: None,
            location: None,
            chunks: chunks.into_iter().map(Ok).collect(),
        }
    }

    fn redirect_resp(location: &str) -> TransportResponse {
        TransportResponse {
            location: Some(location.to_string()),
            ..transport_resp(302, "text/html", vec![])
        }
    }

    struct StubTransport {
        responses: HashMap<String, TransportResponse>,
        calls: Arc<std::sync::Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl GuardedTransport for StubTransport {
        async fn fetch(&self, req: &TransportRequest) -> Result<TransportResponse, String> {
            self.calls.lock().unwrap().push(req.url.to_string());
            self.responses
                .get(req.url.as_str())
                .cloned()
                .ok_or_else(|| format!("no stub response for {}", req.url))
        }
    }

    fn stubbed_fetch(
        resolutions: Vec<(&str, Vec<&str>)>,
        responses: Vec<(&str, TransportResponse)>,
    ) -> (ReqwestWebFetch, Arc<std::sync::Mutex<Vec<String>>>) {
        let transport = StubTransport {
            responses: responses
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
            calls: Arc::new(std::sync::Mutex::new(Vec::new())),
        };
        let calls = transport.calls.clone();
        let resolver = StubResolver {
            by_host: resolutions
                .into_iter()
                .map(|(h, ips)| (h.to_string(), ips.iter().map(|s| ip(s)).collect()))
                .collect(),
        };
        (
            ReqwestWebFetch {
                resolver: Arc::new(resolver),
                transport: Arc::new(transport),
            },
            calls,
        )
    }

    // parity: safe-fetch.ts:77-80 — a refused address stops the fetch
    // before any request; here ANY non-public resolved address refuses
    // (stricter than TS's chosen-peer check), even beside a public one.
    #[tokio::test]
    async fn guard_rejects_any_non_public_resolution() {
        let (f, calls) = stubbed_fetch(vec![("a.test", vec!["93.184.215.14", "10.0.0.1"])], vec![]);
        assert_eq!(
            f.get("https://a.test/x", "text/html").await.unwrap_err(),
            "refusing to connect to a private or local address (a.test)"
        );
        assert!(calls.lock().unwrap().is_empty(), "no request was sent");

        let (f, calls) = stubbed_fetch(vec![("127.0.0.1", vec!["127.0.0.1"])], vec![]);
        assert_eq!(
            f.get("http://127.0.0.1:8080/x", "text/html")
                .await
                .unwrap_err(),
            "refusing to connect to a private or local address (127.0.0.1)"
        );
        assert!(calls.lock().unwrap().is_empty());
    }

    // parity: safe-fetch.test.ts:91-109 — redirects checked at every
    // hop; the second request never reaches the refused address.
    #[tokio::test]
    async fn guard_redirect_to_private_rejected_on_hop_2() {
        let (f, calls) = stubbed_fetch(
            vec![
                ("a.test", vec!["93.184.215.14"]),
                ("b.test", vec!["127.0.0.1"]),
            ],
            vec![(
                "https://a.test/start",
                redirect_resp("https://b.test/secret"),
            )],
        );
        assert_eq!(
            f.get("https://a.test/start", "text/html")
                .await
                .unwrap_err(),
            "refusing to connect to a private or local address (b.test)"
        );
        assert_eq!(
            calls.lock().unwrap().as_slice(),
            ["https://a.test/start".to_string()]
        );
    }

    // Fetch-spec redirect default (TS sets none, web.ts:84-91): relative
    // Location resolves against the current URL; https→http is followed.
    #[tokio::test]
    async fn guard_relative_redirect_and_downgrade_followed() {
        let (f, calls) = stubbed_fetch(
            vec![("a.test", vec!["93.184.215.14"])],
            vec![
                ("https://a.test/start", redirect_resp("/next")),
                (
                    "https://a.test/next",
                    transport_resp(200, "text/plain", vec![b"hello relative".to_vec()]),
                ),
            ],
        );
        let page = f.get("https://a.test/start", "text/html").await.unwrap();
        assert_eq!(page.final_url, "https://a.test/next");
        assert_eq!(page.body, "hello relative");
        assert_eq!(calls.lock().unwrap().len(), 2);

        let (f, _) = stubbed_fetch(
            vec![("a.test", vec!["93.184.215.14"])],
            vec![
                ("https://a.test/start", redirect_resp("http://a.test/down")),
                (
                    "http://a.test/down",
                    transport_resp(200, "text/plain", vec![b"downgraded".to_vec()]),
                ),
            ],
        );
        let page = f.get("https://a.test/start", "text/html").await.unwrap();
        assert_eq!(page.final_url, "http://a.test/down");
        assert_eq!(page.body, "downgraded");
    }

    #[tokio::test]
    async fn guard_redirect_limit_and_scheme_gate() {
        let (f, calls) = stubbed_fetch(
            vec![("a.test", vec!["93.184.215.14"])],
            vec![("https://a.test/loop", redirect_resp("https://a.test/loop"))],
        );
        assert_eq!(
            f.get("https://a.test/loop", "text/html").await.unwrap_err(),
            "too many redirects"
        );
        // Initial request + 20 followed redirects; the 21st is refused.
        assert_eq!(calls.lock().unwrap().len(), 21);

        let (f, calls) = stubbed_fetch(
            vec![("a.test", vec!["93.184.215.14"])],
            vec![("https://a.test/start", redirect_resp("ftp://a.test/file"))],
        );
        assert_eq!(
            f.get("https://a.test/start", "text/html")
                .await
                .unwrap_err(),
            "Only http(s) URLs are supported"
        );
        assert_eq!(calls.lock().unwrap().len(), 1);
    }

    // parity: web.ts:42,108-109 cap (5 MiB) — the streamed total is
    // enforced even when no content-length header reports it.
    #[tokio::test]
    async fn guard_oversize_stream_aborted() {
        let big = vec![vec![b'x'; MAX_RESPONSE_BYTES as usize], b"y".to_vec()];
        let (f, _) = stubbed_fetch(
            vec![("a.test", vec!["93.184.215.14"])],
            vec![("https://a.test/big", transport_resp(200, "text/plain", big))],
        );
        assert_eq!(
            f.get("https://a.test/big", "text/html").await.unwrap_err(),
            "Response too large"
        );

        // The exact envelope (web.ts:184) over the guarded fetcher.
        let (f, _) = stubbed_fetch(
            vec![("a.test", vec!["93.184.215.14"])],
            vec![(
                "https://a.test/big",
                transport_resp(
                    200,
                    "text/plain",
                    vec![vec![b'x'; MAX_RESPONSE_BYTES as usize + 1]],
                ),
            )],
        );
        let out = execute_web_fetch(&f, "https://a.test/big").await;
        assert_eq!(
            out.content[0]["text"],
            "web_fetch failed for https://a.test/big: Response too large"
        );
    }

    // Happy path through the guard + the unchanged execute_web_fetch
    // envelope (web.ts:83-123,169-186).
    #[tokio::test]
    async fn guard_happy_path_passes_envelope_unchanged() {
        let html = article_html("Sigma.js docs", LONG);
        let (f, calls) = stubbed_fetch(
            vec![("a.test", vec!["93.184.215.14"])],
            vec![(
                "https://a.test/page",
                transport_resp(200, "text/html; charset=utf-8", vec![html.into_bytes()]),
            )],
        );
        let out = execute_web_fetch(&f, "https://a.test/page").await;
        assert!(!out.is_error);
        let text = out.content[0]["text"].as_str().unwrap();
        assert!(
            text.starts_with(
                "# Sigma.js docs\n\nSource: https://a.test/page (HTTP 200)\n\n---\n\n"
            ),
            "{text}"
        );
        assert_eq!(
            calls.lock().unwrap().as_slice(),
            ["https://a.test/page".to_string()]
        );
    }
}
