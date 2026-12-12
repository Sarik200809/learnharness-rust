//! S3a substrate-wire integration pins against the real sidecar:
//! `PiClient::clear_steering_queue` on unknown/settled runs and the
//! `subscription.change` listener firing when a native subscription
//! run's first catalog refresh accepts a changed snapshot.
//! parity: learnharness/src/server/jobs.ts:395,656-671;
//! src/agent/subscription-connections.ts:20-23. Temp 0600 credential
//! fixture + the sidecar native fetch stub only — no network.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use lh_pi_client::*;
use lh_pi_protocol::*;
use serde_json::{json, Value};

struct Passthrough;

#[async_trait]
impl RunHandler for Passthrough {
    async fn execute_tool(&self, _p: ToolExecuteParams) -> ToolResult {
        ToolResult::text("ok")
    }
    async fn convert_to_llm(&self, messages: Vec<Value>) -> Vec<Value> {
        messages
            .into_iter()
            .map(|mut m| {
                if let Some(o) = m.as_object_mut() {
                    // The native cycle's staged-derivation reads ids
                    // sidecar-side before convertToLlm; the model-facing
                    // copy drops them like the node harness does.
                    o.remove("id");
                }
                m
            })
            .collect()
    }
}

#[tokio::test]
async fn clear_unknown_run_and_subscription_change_listener() {
    let dir = std::env::temp_dir().join(format!("lh-pi-client-s3a-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let cred = dir.join("xai-credentials.json");
    let body = json!({
        "version": 1,
        "allowBackgroundUse": true,
        "connectionId": "123e4567-e89b-42d3-a456-426614174000",
        "credential": {"type": "oauth", "access": "fixture-access", "refresh": "fixture-refresh", "expires": 4102444800000u64},
    });
    std::fs::write(&cred, body.to_string()).expect("credential fixture");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cred, std::fs::Permissions::from_mode(0o600)).expect("0600");
    }
    let stub = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../sidecar/pi-host/test/fixtures/native-fetch-stub.mjs"
    );
    let mut config = SidecarConfig::discover();
    config.env.push((
        "LH_XAI_CREDENTIALS_FILE".to_string(),
        cred.to_string_lossy().into_owned(),
    ));
    config
        .env
        .push(("NODE_OPTIONS".to_string(), format!("--import={stub}")));
    let client = PiClient::spawn(config).await.expect("spawn sidecar");

    // Unknown run: clear reports false (agent.steer/abort parity).
    assert!(!client
        .clear_steering_queue("no-such-run")
        .await
        .expect("clear rpc"));

    let changes = Arc::new(AtomicUsize::new(0));
    let counter = changes.clone();
    client
        .add_subscription_change_listener(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }))
        .await;

    let params = AgentRunParams {
        run_id: "s3a-native-1".into(),
        model: ModelSpec {
            provider: "xai-subscription".into(),
            id: "grok-4.3".into(),
            thinking_level: None,
            faux: None,
            custom_provider: None,
        },
        system_prompt: "s".into(),
        tools: vec![],
        messages: vec![],
        prompt: Some(vec![json!({"role":"user","content":"hi","timestamp":1})]),
        hooks: Hooks::default(),
        tool_execution: None,
        session_id: None,
        worker_concurrency: None,
        bypass_worker_admission: false,
        background: false,
    };
    let result = client
        .run_agent(params, Arc::new(Passthrough))
        .await
        .expect("native run");
    assert_eq!(
        result.messages.last().expect("transcript")["content"][0]["text"],
        "Recovered answer"
    );

    // The first native snapshot acceptance changed the bridge state,
    // so the sidecar notified and the listener fired (poll briefly:
    // the reader task processes lines in order, this is belt-and-braces).
    let mut fired = 0;
    for _ in 0..100 {
        fired = changes.load(Ordering::SeqCst);
        if fired >= 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        fired >= 1,
        "subscription.change listener fired on snapshot acceptance"
    );

    // Settled run: the sidecar no longer holds it, clear reports false.
    assert!(!client
        .clear_steering_queue("s3a-native-1")
        .await
        .expect("clear rpc"));
    let _ = std::fs::remove_dir_all(&dir);
}
