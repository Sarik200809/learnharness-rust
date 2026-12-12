//! Client for the Pi sidecar.
//!
//! [`PiClient::spawn`] starts `node sidecar/pi-host/src/main.mjs` and keeps one
//! long-lived process. Every `agent.run` gets a [`RunHandler`] that answers the
//! sidecar's callbacks (tool execution, `finishTurn`, `convertToLlm`) and
//! receives the run's streamed Pi events. (Argument healing at Pi's
//! synchronous `prepareArguments` seam runs in the sidecar itself — see
//! `sidecar/pi-host/src/heal.mjs` and deviation D10.)

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use lh_pi_protocol::*;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{oneshot, Mutex};

#[derive(Debug, thiserror::Error)]
pub enum PiError {
    #[error("failed to start the Pi sidecar: {0}")]
    Spawn(std::io::Error),
    #[error("Pi sidecar exited")]
    Closed,
    #[error("Pi sidecar error: {0}")]
    Remote(String),
    #[error("protocol error: {0}")]
    Protocol(String),
}

/// Answers the sidecar's callbacks for one agent run.
#[async_trait]
pub trait RunHandler: Send + Sync {
    async fn execute_tool(&self, params: ToolExecuteParams) -> ToolResult;
    async fn finish_turn(&self, _params: FinishTurnParams) -> FinishTurnResult {
        FinishTurnResult::default()
    }
    /// Map stored messages to model-facing messages (strip app metadata).
    async fn convert_to_llm(&self, messages: Vec<Value>) -> Vec<Value>;
    /// Fresh entries to append before the next internal model call
    /// (Pi `prepareNextTurnWithContext`; TS `contextUpdates`,
    /// chat-handler.ts:714-735). Default: append nothing.
    async fn context_updates(&self, _messages: Vec<Value>) -> Vec<Value> {
        Vec::new()
    }
    /// Validate the assembled request context before dispatch (Pi
    /// `prepareRequest`; TS `validateContext`, chat-handler.ts:698-713).
    /// `Err(message)` refuses the request: the sidecar throws it through
    /// Pi's failed-response lifecycle. Default: admit.
    async fn validate_context(&self, _messages: Vec<Value>) -> Result<(), String> {
        Ok(())
    }
    /// Durable-effect callback from the sidecar-resident subscription
    /// cycle (S2a substrate, spike DD-1): the cycle awaits this at
    /// dispatch, before the gated fetch — TS `commitStaged`
    /// (chat-handler.ts:684-688, save + noteSteersDurable). `Err`
    /// refuses dispatch (the cycle throws → noDispatch). Default:
    /// no-op admit. The real durable save is the S2c consumer; until
    /// it lands no production subscription run can dispatch (the
    /// owner/registry flip is S3), so the default cannot silently
    /// skip a real durable write today.
    async fn commit_staged(&self, _params: CommitStagedParams) -> Result<(), String> {
        Ok(())
    }
    /// Wake-registry callback from the sidecar cycle's
    /// `finishNativeCycle` (TS `restoreAutomatic`,
    /// chat-handler.ts:689): automatic ids go back to the queue,
    /// installed before the admission promise resolves. Default:
    /// no-op (S2c consumer).
    async fn restore_automatic(&self, _params: RestoreAutomaticParams) -> Result<(), String> {
        Ok(())
    }
    /// A streamed Pi `AgentEvent` for this run.
    fn on_event(&self, _event: Value) {}
}

#[derive(Debug, Clone)]
pub struct SidecarConfig {
    /// Node executable (>= 22.19).
    pub node: PathBuf,
    /// `sidecar/pi-host/src/main.mjs`.
    pub script: PathBuf,
    /// Extra environment (provider API keys etc.).
    pub env: Vec<(String, String)>,
}

impl SidecarConfig {
    /// Find node and the sidecar script. `LH_NODE` and `LH_PI_HOST` override;
    /// otherwise `node` on PATH and the script relative to the workspace or
    /// the executable.
    pub fn discover() -> Self {
        let node = std::env::var_os("LH_NODE")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("node"));
        let script = std::env::var_os("LH_PI_HOST")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let candidates = [
                    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                        .join("../../sidecar/pi-host/src/main.mjs"),
                    std::env::current_exe()
                        .ok()
                        .and_then(|p| p.parent().map(|d| d.join("pi-host/src/main.mjs")))
                        .unwrap_or_default(),
                    PathBuf::from("sidecar/pi-host/src/main.mjs"),
                ];
                candidates
                    .into_iter()
                    .find(|p| p.exists())
                    .unwrap_or_else(|| PathBuf::from("sidecar/pi-host/src/main.mjs"))
            });
        Self {
            node,
            script,
            env: vec![],
        }
    }
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, PiError>>>>>;
type Runs = Arc<Mutex<HashMap<String, Arc<dyn RunHandler>>>>;
/// Sidecar → host `subscription.change` listeners (S3a): synchronous
/// callbacks fired on the reader task when a bridge change notification
/// arrives. TS's listener is synchronous in-process
/// (subscription-connections.ts:20-23), so listeners must stay quick
/// and hand async work to `tokio::spawn` themselves.
type SubscriptionChangeListeners = Arc<Mutex<Vec<Arc<dyn Fn() + Send + Sync>>>>;

/// A running sidecar. Cheap to clone.
#[derive(Clone)]
pub struct PiClient {
    inner: Arc<Inner>,
}

struct Inner {
    stdin: Mutex<ChildStdin>,
    next_id: AtomicU64,
    pending: Pending,
    runs: Runs,
    subscription_change_listeners: SubscriptionChangeListeners,
    _child: Mutex<Child>,
}

impl PiClient {
    pub async fn spawn(config: SidecarConfig) -> Result<Self, PiError> {
        let mut cmd = Command::new(&config.node);
        cmd.arg(&config.script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        for (k, v) in &config.env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().map_err(PiError::Spawn)?;
        let stdin = child.stdin.take().ok_or(PiError::Closed)?;
        let stdout = child.stdout.take().ok_or(PiError::Closed)?;

        let inner = Arc::new(Inner {
            stdin: Mutex::new(stdin),
            next_id: AtomicU64::new(1),
            pending: Arc::new(Mutex::new(HashMap::new())),
            runs: Arc::new(Mutex::new(HashMap::new())),
            subscription_change_listeners: Arc::new(Mutex::new(Vec::new())),
            _child: Mutex::new(child),
        });

        let reader_inner = Arc::downgrade(&inner);
        let pending = inner.pending.clone();
        let runs = inner.runs.clone();
        let subscription_change_listeners = inner.subscription_change_listeners.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let env: Envelope = match serde_json::from_str(&line) {
                    Ok(e) => e,
                    Err(e) => {
                        tracing::warn!("pi-host sent bad json: {e}");
                        continue;
                    }
                };
                match (env.id, env.method.as_deref()) {
                    // a callback request from the sidecar
                    (Some(id), Some(method)) => {
                        let Some(inner) = reader_inner.upgrade() else {
                            break;
                        };
                        let runs = runs.clone();
                        let method = method.to_string();
                        let params = env.params.unwrap_or(Value::Null);
                        tokio::spawn(async move {
                            let reply = handle_callback(&runs, &method, params).await;
                            let env = match reply {
                                Ok(result) => Envelope {
                                    id: Some(id),
                                    result: Some(result),
                                    ..Default::default()
                                },
                                Err(message) => Envelope {
                                    id: Some(id),
                                    error: Some(RpcError { message }),
                                    ..Default::default()
                                },
                            };
                            let _ = write_line(&inner.stdin, &env).await;
                        });
                    }
                    // a notification
                    (None, Some(method)) => {
                        if method == method::AGENT_EVENT {
                            if let Some(p) = env
                                .params
                                .and_then(|p| serde_json::from_value::<AgentEventParams>(p).ok())
                            {
                                if let Some(h) = runs.lock().await.get(&p.run_id).cloned() {
                                    h.on_event(p.event);
                                }
                            }
                        } else if method == method::SUBSCRIPTION_CHANGE {
                            // S3a (TS onSubscriptionChange, jobs.ts:656):
                            // fire synchronously in arrival order, no
                            // debounce — the listener re-reads live state.
                            let listeners = subscription_change_listeners.lock().await.clone();
                            for listener in listeners {
                                listener();
                            }
                        }
                    }
                    // a response to one of our requests
                    (Some(id), None) => {
                        if let Some(tx) = pending.lock().await.remove(&id) {
                            let r = match env.error {
                                Some(e) => Err(PiError::Remote(e.message)),
                                None => Ok(env.result.unwrap_or(Value::Null)),
                            };
                            let _ = tx.send(r);
                        }
                    }
                    (None, None) => {}
                }
            }
            // sidecar gone: fail everything still waiting
            for (_, tx) in pending.lock().await.drain() {
                let _ = tx.send(Err(PiError::Closed));
            }
        });

        let client = Self { inner };
        let hello: HelloResult = client.call(method::HELLO, &serde_json::json!({})).await?;
        if hello.protocol_version != PROTOCOL_VERSION {
            return Err(PiError::Protocol(format!(
                "sidecar protocol {} != host {}",
                hello.protocol_version, PROTOCOL_VERSION
            )));
        }
        tracing::info!(pi_ai = %hello.pi_ai_version, node = %hello.node, "Pi sidecar ready");
        Ok(client)
    }

    /// Send a request and await the typed result.
    pub async fn call<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: &P,
    ) -> Result<R, PiError> {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.inner.pending.lock().await.insert(id, tx);
        let env = Envelope {
            id: Some(id),
            method: Some(method.to_string()),
            params: Some(
                serde_json::to_value(params).map_err(|e| PiError::Protocol(e.to_string()))?,
            ),
            ..Default::default()
        };
        write_line(&self.inner.stdin, &env).await?;
        let value = rx.await.map_err(|_| PiError::Closed)??;
        serde_json::from_value(value).map_err(|e| PiError::Protocol(e.to_string()))
    }

    /// Run a Pi agent to completion. Callbacks and events go to `handler`.
    pub async fn run_agent(
        &self,
        params: AgentRunParams,
        handler: Arc<dyn RunHandler>,
    ) -> Result<AgentRunResult, PiError> {
        let run_id = params.run_id.clone();
        self.inner.runs.lock().await.insert(run_id.clone(), handler);
        let result = self.call(method::AGENT_RUN, &params).await;
        self.inner.runs.lock().await.remove(&run_id);
        result
    }

    pub async fn abort(&self, run_id: &str) -> Result<(), PiError> {
        let _: Value = self
            .call(method::AGENT_ABORT, &serde_json::json!({ "runId": run_id }))
            .await?;
        Ok(())
    }

    pub async fn steer(&self, run_id: &str, message: Value) -> Result<bool, PiError> {
        let v: Value = self
            .call(
                method::AGENT_STEER,
                &serde_json::json!({ "runId": run_id, "message": message }),
            )
            .await?;
        Ok(v.get("ok").and_then(Value::as_bool).unwrap_or(false))
    }

    /// Drop every unconsumed steering message queued for one live run
    /// (TS `agent.clearSteeringQueue()`, jobs.ts:395,663). Returns
    /// `false` when the sidecar has no live run with that id. This is
    /// a host → sidecar request like `steer`/`abort`, not a
    /// [`RunHandler`] callback: the caller awaits it before re-steering
    /// learner input so the wire order is clear-then-steer.
    pub async fn clear_steering_queue(&self, run_id: &str) -> Result<bool, PiError> {
        let result: ClearSteeringQueueResult = self
            .call(
                method::AGENT_CLEAR_STEERING_QUEUE,
                &ClearSteeringQueueParams {
                    run_id: run_id.to_string(),
                },
            )
            .await?;
        Ok(result.ok)
    }

    /// Register a synchronous listener for sidecar
    /// `subscription.change` notifications (S3a; TS `onSubscriptionChange`,
    /// subscription-connections.ts:20-23, jobs.ts:656-671). Listeners
    /// fire on the reader task in arrival order with no debounce; keep
    /// them quick and spawn async work instead of blocking. Multiple
    /// listeners may be registered; notifications with none registered
    /// are dropped.
    pub async fn add_subscription_change_listener(&self, listener: Arc<dyn Fn() + Send + Sync>) {
        self.inner
            .subscription_change_listeners
            .lock()
            .await
            .push(listener);
    }

    pub async fn set_env(&self, vars: &[(String, Option<String>)]) -> Result<(), PiError> {
        let map: serde_json::Map<String, Value> = vars
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    v.clone().map(Value::String).unwrap_or(Value::Null),
                )
            })
            .collect();
        let _: Value = self
            .call(method::ENV_SET, &serde_json::json!({ "vars": map }))
            .await?;
        Ok(())
    }

    pub async fn list_models(&self) -> Result<Vec<ModelInfo>, PiError> {
        self.list_models_for(None, None, false).await
    }

    /// List models, optionally syncing the sidecar's `custom` provider first
    /// (TS `piModels()` sync, `server/custom-provider.ts:36-54`): with
    /// `synced = true`, `custom = Some(spec)` installs/replaces the provider
    /// and `custom = None` deletes it; with `false` the sidecar's custom
    /// provider is left untouched.
    pub async fn list_models_for(
        &self,
        provider: Option<&str>,
        custom: Option<CustomProviderSpec>,
        synced: bool,
    ) -> Result<Vec<ModelInfo>, PiError> {
        let params = ModelsListParams {
            provider: provider.map(str::to_string),
            custom_provider: custom,
            custom_provider_synced: synced,
        };
        self.call(method::MODELS_LIST, &params).await
    }
}

async fn write_line(stdin: &Mutex<ChildStdin>, env: &Envelope) -> Result<(), PiError> {
    let mut line = serde_json::to_string(env).map_err(|e| PiError::Protocol(e.to_string()))?;
    line.push('\n');
    let mut w = stdin.lock().await;
    w.write_all(line.as_bytes())
        .await
        .map_err(|_| PiError::Closed)?;
    w.flush().await.map_err(|_| PiError::Closed)
}

async fn handle_callback(runs: &Runs, method: &str, params: Value) -> Result<Value, String> {
    let run_id = params
        .get("runId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let handler = runs
        .lock()
        .await
        .get(&run_id)
        .cloned()
        .ok_or_else(|| format!("unknown run {run_id}"))?;
    let to_val = |v: Result<Value, serde_json::Error>| v.map_err(|e| e.to_string());
    match method {
        method::TOOL_EXECUTE => {
            let p: ToolExecuteParams = serde_json::from_value(params).map_err(|e| e.to_string())?;
            to_val(serde_json::to_value(handler.execute_tool(p).await))
        }
        method::HOOK_FINISH_TURN => {
            let p: FinishTurnParams = serde_json::from_value(params).map_err(|e| e.to_string())?;
            to_val(serde_json::to_value(handler.finish_turn(p).await))
        }
        method::HOOK_CONVERT_TO_LLM => {
            let p: ConvertToLlmParams =
                serde_json::from_value(params).map_err(|e| e.to_string())?;
            let messages = handler.convert_to_llm(p.messages).await;
            to_val(serde_json::to_value(ConvertToLlmResult { messages }))
        }
        method::HOOK_CONTEXT_UPDATES => {
            let p: ContextUpdatesParams =
                serde_json::from_value(params).map_err(|e| e.to_string())?;
            let messages = handler.context_updates(p.messages).await;
            to_val(serde_json::to_value(ContextUpdatesResult { messages }))
        }
        method::HOOK_VALIDATE_CONTEXT => {
            let p: ValidateContextParams =
                serde_json::from_value(params).map_err(|e| e.to_string())?;
            let result = ValidateContextResult {
                error: handler.validate_context(p.messages).await.err(),
            };
            to_val(serde_json::to_value(result))
        }
        method::HOOK_COMMIT_STAGED => {
            let p: CommitStagedParams =
                serde_json::from_value(params).map_err(|e| e.to_string())?;
            handler.commit_staged(p).await?;
            to_val(serde_json::to_value(serde_json::json!({})))
        }
        method::HOOK_RESTORE_AUTOMATIC => {
            let p: RestoreAutomaticParams =
                serde_json::from_value(params).map_err(|e| e.to_string())?;
            handler.restore_automatic(p).await?;
            to_val(serde_json::to_value(serde_json::json!({})))
        }
        other => Err(format!("unknown callback {other}")),
    }
}
