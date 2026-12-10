//! End-to-end custom-provider wiring against the real sidecar: a local stub
//! OpenAI-compatible HTTP server (std TcpListener thread) records the request
//! and answers with a canned SSE chat-completion stream. Verifies the full
//! path: protocol spec → sidecar `createProvider` install → pi-ai
//! openai-completions stream → stub, including the Authorization header the
//! sidecar's auth resolver reads from its own environment.
//!
//! parity: learnharness/src/server/custom-provider.ts:91-111
//! (buildOpenAiCompatibleProvider) + :65-88 (toPiModel) — spec: custom endpoint.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use lh_pi_client::*;
use lh_pi_protocol::*;
use serde_json::{json, Value};

#[derive(Debug, Clone)]
struct Recorded {
    path: String,
    authorization: Option<String>,
    body: Value,
}

/// Serve `POST /v1/chat/completions` with a canned SSE stream; record every
/// request. One request per connection (Connection: close), loop to accept.
fn stub_server(recorded: Arc<Mutex<Vec<Recorded>>>) -> (u16, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub");
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let recorded = recorded.clone();
            std::thread::spawn(move || {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut buf: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 8192];
                // Read headers first.
                let header_end = loop {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if let Some(pos) = find(&buf, b"\r\n\r\n") {
                                break pos + 4;
                            }
                        }
                    }
                };
                let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let content_length: usize = head
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .and_then(|v| v.trim().parse().ok())
                    })
                    .unwrap_or(0);
                while buf.len() < header_end + content_length {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                let request_line = head.lines().next().unwrap_or_default().to_string();
                let path = request_line.split_whitespace().nth(1).unwrap_or_default().to_string();
                let authorization = head.lines().find_map(|l| {
                    let (name, value) = l.split_once(':')?;
                    name.eq_ignore_ascii_case("authorization")
                        .then(|| value.trim().to_string())
                });
                let body: Value =
                    serde_json::from_slice(&buf[header_end..header_end + content_length])
                        .unwrap_or(Value::Null);
                recorded.lock().unwrap().push(Recorded { path, authorization, body });

                let chunk_for = |content: &str, finish: Option<&str>| {
                    json!({
                        "id": "chatcmpl-stub", "object": "chat.completion.chunk",
                        "created": 0, "model": "muse-ember-1.1-free",
                        "choices": [{
                            "index": 0,
                            "delta": {"role": "assistant", "content": content},
                            "finish_reason": finish
                        }]
                    })
                    .to_string()
                };
                let usage_chunk = json!({
                    "id": "chatcmpl-stub", "object": "chat.completion.chunk",
                    "created": 0, "model": "muse-ember-1.1-free",
                    "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}
                })
                .to_string();
                let sse = format!(
                    "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                    chunk_for("Hello ", None),
                    chunk_for("custom!", None),
                    usage_chunk
                );
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse.len(),
                    sse
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            });
        }
    });
    (port, handle)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

struct Quiet;
#[async_trait]
impl RunHandler for Quiet {
    async fn execute_tool(&self, _p: ToolExecuteParams) -> ToolResult {
        ToolResult::text("unused")
    }
    async fn convert_to_llm(&self, messages: Vec<Value>) -> Vec<Value> {
        messages
    }
}

fn spec(port: u16, keyless: bool) -> CustomProviderSpec {
    CustomProviderSpec {
        base_url: format!("http://127.0.0.1:{port}/v1"),
        models: vec![CustomModelWire {
            id: "muse-ember-1.1-free".into(),
            image: Some(true),
            reasoning: Some(true),
            context: Some(1_048_576),
            max_tokens: Some(270_000),
        }],
        overrides: Default::default(),
        api_key_env: "CUSTOM_OPENAI_API_KEY".into(),
        keyless,
    }
}

fn config_with_env(pairs: Vec<(String, String)>) -> SidecarConfig {
    let mut config = SidecarConfig::discover();
    config.env.extend(pairs);
    config
}

// parity: learnharness/src/server/custom-provider.ts:49 — a ready spec
// installs the provider; its key resolves from the sidecar's environment.
#[tokio::test]
async fn custom_provider_runs_against_stub_with_env_key() {
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let (port, _server) = stub_server(recorded.clone());
    let client = PiClient::spawn(config_with_env(vec![(
        "CUSTOM_OPENAI_API_KEY".into(),
        "test-key".into(),
    )]))
    .await
    .expect("spawn sidecar");

    // models.list sync installs the provider; the catalog row carries the
    // mapped limits and zero cost (TS toPiModel).
    let listed = client
        .list_models_for(None, Some(spec(port, false)), true)
        .await
        .expect("models.list with custom sync");
    let model = listed
        .iter()
        .find(|m| m.provider == "custom" && m.id == "muse-ember-1.1-free")
        .expect("custom model in catalog");
    assert!(model.reasoning);
    assert_eq!(model.input, ["text", "image"]);
    assert_eq!(model.context_window, Some(1_048_576));
    assert_eq!(model.max_tokens, Some(270_000));
    let cost = model.cost.clone().expect("cost");
    assert_eq!((cost.input, cost.output, cost.cache_read, cost.cache_write), (0.0, 0.0, 0.0, 0.0));
    assert!(model.key_present, "env key resolves at check time");

    // Syncing to absent deletes the provider again (TS deleteProvider).
    let listed = client.list_models_for(None, None, true).await.expect("models.list unsync");
    assert!(
        !listed.iter().any(|m| m.provider == "custom"),
        "custom provider deleted on absent sync"
    );

    // A run attaches the spec on the pin; the sidecar installs and streams.
    let params = AgentRunParams {
        run_id: "custom-1".into(),
        model: ModelSpec {
            provider: "custom".into(),
            id: "muse-ember-1.1-free".into(),
            thinking_level: None,
            faux: None,
            custom_provider: Some(spec(port, false)),
        },
        system_prompt: "sys".into(),
        tools: vec![],
        messages: vec![],
        prompt: Some(vec![json!({"role":"user","content":"hi","timestamp":1})]),
        hooks: Hooks { finish_turn: false, prepare_arguments: false, context_updates: false, validate_context: false },
        tool_execution: None,
        session_id: None,
        worker_concurrency: None,
        bypass_worker_admission: false,
        background: false,
    };
    let result = client
        .run_agent(params, Arc::new(Quiet))
        .await
        .expect("custom run completes");
    let text: Vec<String> = result
        .messages
        .iter()
        .filter(|m| m["role"] == "assistant")
        .flat_map(|m| m["content"].as_array().cloned().unwrap_or_default())
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str().map(str::to_string))
        .collect();
    assert_eq!(text.join(""), "Hello custom!");
    assert_eq!(result.error_message, None);

    let requests = recorded.lock().unwrap().clone();
    assert_eq!(requests.len(), 1, "exactly one completion request: {requests:?}");
    let req = &requests[0];
    assert_eq!(req.path, "/v1/chat/completions");
    assert_eq!(req.authorization.as_deref(), Some("Bearer test-key"));
    assert_eq!(req.body["model"], "muse-ember-1.1-free");
    assert_eq!(req.body["stream"], true);
}

// parity: learnharness/src/server/custom-provider.ts:26-27,104-107 — keyless
// resolves the placeholder even when an env key happens to be present.
#[tokio::test]
async fn custom_provider_keyless_uses_placeholder_despite_env_key() {
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let (port, _server) = stub_server(recorded.clone());
    let client = PiClient::spawn(config_with_env(vec![(
        "CUSTOM_OPENAI_API_KEY".into(),
        "env-key-that-must-not-leak".into(),
    )]))
    .await
    .expect("spawn sidecar");

    let params = AgentRunParams {
        run_id: "custom-keyless".into(),
        model: ModelSpec {
            provider: "custom".into(),
            id: "muse-ember-1.1-free".into(),
            thinking_level: None,
            faux: None,
            custom_provider: Some(spec(port, true)),
        },
        system_prompt: "sys".into(),
        tools: vec![],
        messages: vec![],
        prompt: Some(vec![json!({"role":"user","content":"hi","timestamp":1})]),
        hooks: Hooks { finish_turn: false, prepare_arguments: false, context_updates: false, validate_context: false },
        tool_execution: None,
        session_id: None,
        worker_concurrency: None,
        bypass_worker_admission: false,
        background: false,
    };
    let result = client.run_agent(params, Arc::new(Quiet)).await.expect("keyless run completes");
    assert_eq!(result.error_message, None);
    let requests = recorded.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].authorization.as_deref(), Some("Bearer not-needed"));
}
