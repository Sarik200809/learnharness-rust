//! Integration tests against the real sidecar with Pi's faux provider.
//! Needs `node` (>= 22.19) and `sidecar/pi-host/node_modules`.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use lh_pi_client::*;
use lh_pi_protocol::*;
use serde_json::{json, Value};

struct Recorder {
    tools: Mutex<Vec<ToolExecuteParams>>,
    events: Mutex<Vec<String>>,
    end_after_tools: bool,
}

#[async_trait]
impl RunHandler for Recorder {
    async fn execute_tool(&self, p: ToolExecuteParams) -> ToolResult {
        self.tools.lock().unwrap().push(p);
        ToolResult::text("ok")
    }
    async fn finish_turn(&self, p: FinishTurnParams) -> FinishTurnResult {
        let has_tools = !p.tool_results.is_empty();
        FinishTurnResult { action: (self.end_after_tools && has_tools).then(|| "end".to_string()) }
    }
    async fn convert_to_llm(&self, messages: Vec<Value>) -> Vec<Value> {
        messages
            .into_iter()
            .map(|mut m| {
                if let Some(o) = m.as_object_mut() {
                    o.remove("id");
                }
                m
            })
            .collect()
    }
    fn on_event(&self, e: Value) {
        self.events.lock().unwrap().push(e["type"].as_str().unwrap_or("").to_string());
    }
}

fn faux(steps: Vec<Vec<Value>>) -> ModelSpec {
    ModelSpec {
        provider: "faux".into(),
        id: "faux".into(),
        thinking_level: None,
        faux: Some(FauxScript { steps: steps.into_iter().map(|content| FauxStep { content, ..Default::default() }).collect() }),
    }
}

#[tokio::test]
async fn runs_a_scripted_turn_with_a_tool_call() {
    let client = PiClient::spawn(SidecarConfig::discover()).await.expect("spawn sidecar");
    let rec = Arc::new(Recorder { tools: Mutex::new(vec![]), events: Mutex::new(vec![]), end_after_tools: true });
    let params = AgentRunParams {
        run_id: "t1".into(),
        model: faux(vec![
            vec![json!({"type":"toolCall","id":"call_a","name":"probe","arguments":{"question":"2+2?"}})],
            vec![json!({"type":"text","text":"unreachable"})],
        ]),
        system_prompt: "sys".into(),
        tools: vec![ToolDecl {
            name: "probe".into(),
            label: "Probe".into(),
            description: "ask".into(),
            parameters: json!({"type":"object","properties":{"question":{"type":"string"}},"required":["question"]}),
            execution_mode: None,
        }],
        messages: vec![],
        prompt: Some(vec![json!({"role":"user","content":"start","timestamp":1, "id":"msg_1"})]),
        hooks: Hooks { finish_turn: true },
        tool_execution: None,
        session_id: None,
    };
    let result = client.run_agent(params, rec.clone()).await.expect("run");
    let roles: Vec<_> = result.messages.iter().map(|m| m["role"].as_str().unwrap().to_string()).collect();
    assert_eq!(roles, ["user", "assistant", "toolResult"]);
    assert_eq!(rec.tools.lock().unwrap().len(), 1);
    assert_eq!(rec.tools.lock().unwrap()[0].tool_call_id, "call_a");
    let events = rec.events.lock().unwrap().clone();
    assert!(events.contains(&"agent_start".to_string()));
    assert!(events.contains(&"agent_end".to_string()));
}

#[tokio::test]
async fn hello_and_models() {
    let client = PiClient::spawn(SidecarConfig::discover()).await.expect("spawn sidecar");
    let models = client.list_models().await.expect("models");
    assert!(models.len() > 10, "pi-ai ships many builtin models");
    assert!(models.iter().any(|m| m.provider == "anthropic"));
}
