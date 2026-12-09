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

use std::sync::{Arc, OnceLock};
use std::time::Duration;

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

#[async_trait]
pub trait WebFetch: Send + Sync {
    async fn get(&self, url: &str, accept: &str) -> Result<FetchedPage, String>;
}

/// Production fetch: redirects followed (reqwest default, as TS
/// `fetch`), 30s timeout, the TS browser headers (web.ts:85-89).
/// DEVIATION (D3): TS routes through `safeFetch` (public-address-only
/// SSRF guard, src/agent/tools/safe-fetch.ts); reqwest has no
/// per-connection address hook in this build, so the guard is not
/// enforced here yet — recorded for spec upkeep.
pub struct ReqwestWebFetch {
    client: reqwest::Client,
}

impl ReqwestWebFetch {
    pub fn new() -> Self {
        Self {
            client: shared_client(),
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
        let mut req = self
            .client
            .get(url)
            .header("User-Agent", USER_AGENT)
            .header("Accept", accept)
            .header("Accept-Language", "en-US,en;q=0.9");
        if url.starts_with("https://r.jina.ai/") {
            // TS fetchViaJina's headers (web.ts:57-60).
            req = req.header("X-No-Cache", "true");
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        let status = resp.status();
        let status_text = status.canonical_reason().unwrap_or_default().to_string();
        let final_url = resp.url().to_string();
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let content_length = resp
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        let body = resp.text().await.map_err(|e| e.to_string())?;
        Ok(FetchedPage {
            status: status.as_u16(),
            status_text,
            final_url,
            content_type,
            content_length,
            body,
        })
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
                let level = name.len();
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
        assert!(out.contains("##"), "no raw h-tags survive");
        assert!(out.contains("# Heading One"), "{out}");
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
}
