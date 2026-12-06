//! Turn lifecycle. TS: `src/server/chat-handler.ts`, `turn-service.ts`,
//! `turn-runs.ts` (first slice: admission → write-ahead input → Pi run →
//! settlement; no compaction, jobs or side chats yet).
//!
//! Order (TS admission order, simplified):
//! 1. refuse a competing turn (`Busy`, TS 409),
//! 2. resolve the model (`ModelsNotConfigured`, TS 503),
//! 3. save the learner input BEFORE inference (write-ahead),
//! 4. run a fresh Pi agent from saved history in the sidecar,
//! 5. settle: persist new messages (question placeholders dropped, ids
//!    stamped, partial output kept on abort/failure), plan tree, then
//!    release liveness and emit `TurnSettled`.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use lh_agent::{AgentKind, ToolContext, ToolSettings};
use lh_core::chat::{ChatKind, ChatRecord};
use lh_core::ids::{new_id, now_iso, now_ms};
use lh_core::messages;
use lh_core::question::QuestionAnswer;
use lh_pi_client::RunHandler;
use lh_pi_protocol::*;
use serde_json::{json, Value};

use crate::app::{App, AppError, AppEvent, ChatRuntime};

/// What starts a turn.
pub(crate) enum TurnInput {
    /// New messages (already saved write-ahead) to prompt with.
    Prompt(Vec<Value>),
    /// Continue from saved history (after answers, or retry).
    Continue,
}

pub(crate) async fn create_chat(app: &App, practice: bool, first_message: String) -> Result<String, AppError> {
    let text = first_message.trim().to_string();
    if text.is_empty() {
        return Err(AppError::Invalid("write what you want to learn first".into()));
    }
    // Refuse before creating anything when no model is configured.
    resolve_model(app, None)?;
    let id = new_id("chat");
    let title = lh_core::title::title_from_prompt(&text);
    let mut record = ChatRecord::new(id.clone(), if title.is_empty() { "Untitled session".into() } else { title }, now_iso());
    if practice {
        record.0.insert("kind".into(), json!("practice"));
    }
    save(app, &record)?;
    app.emit(AppEvent::ChatsChanged);
    send_message(app, &id, text).await?;
    Ok(id)
}

pub(crate) async fn send_message(app: &App, chat_id: &str, text: String) -> Result<(), AppError> {
    let text = text.trim().to_string();
    if text.is_empty() {
        return Err(AppError::Invalid("empty message".into()));
    }
    let lock = app.chat_lock(chat_id);
    let _g = lock.lock().await;
    claim(app, chat_id)?;
    let prepared = (|| {
        let mut record = app.load_chat(chat_id)?;
        resolve_model(app, Some(&record))?;
        // Typing past an open question dismisses it (keeps the transcript valid
        // for the provider: every tool call needs a result).
        dismiss_open_questions(&mut record);
        let msg = messages::user_text(new_id("msg"), &text, now_ms());
        record.messages_mut().push(msg.clone());
        record.touch(now_iso());
        save(app, &record)?;
        Ok::<_, AppError>(msg)
    })();
    match prepared {
        Ok(msg) => {
            spawn_turn(app.clone(), chat_id.to_string(), TurnInput::Prompt(vec![msg]));
            Ok(())
        }
        Err(e) => {
            release(app, chat_id, None);
            Err(e)
        }
    }
}

pub(crate) async fn answer_question(app: &App, chat_id: &str, tool_call_id: &str, answer: QuestionAnswer) -> Result<(), AppError> {
    let lock = app.chat_lock(chat_id);
    let _g = lock.lock().await;
    if app.is_running(chat_id) {
        return Err(AppError::Busy);
    }
    let mut record = app.load_chat(chat_id)?;
    let open = messages::unanswered_tool_calls(record.messages());
    let call = open
        .iter()
        .find(|c| c.get("id").and_then(Value::as_str) == Some(tool_call_id))
        .cloned()
        .ok_or_else(|| AppError::Invalid("that question is no longer open".into()))?;
    let mut result = lh_agent::answer_tool_result(&call, &answer, &now_iso(), now_ms());
    stamp_id(&mut result);
    record.messages_mut().push(result);
    record.touch(now_iso());
    save(app, &record)?;
    app.emit(AppEvent::Updated { chat_id: chat_id.to_string() });
    // Sibling questions are answered without inference until the last one.
    let still_open = messages::unanswered_tool_calls(record.messages())
        .iter()
        .any(|c| c.get("name").and_then(Value::as_str).is_some_and(lh_agent::is_question_tool));
    if still_open {
        return Ok(());
    }
    claim(app, chat_id)?;
    if let Err(e) = resolve_model(app, Some(&record)) {
        release(app, chat_id, None);
        return Err(e);
    }
    spawn_turn(app.clone(), chat_id.to_string(), TurnInput::Continue);
    Ok(())
}

pub(crate) async fn retry(app: &App, chat_id: &str) -> Result<(), AppError> {
    let lock = app.chat_lock(chat_id);
    let _g = lock.lock().await;
    claim(app, chat_id)?;
    let record = app.load_chat(chat_id)?;
    if let Err(e) = resolve_model(app, Some(&record)) {
        release(app, chat_id, None);
        return Err(e);
    }
    spawn_turn(app.clone(), chat_id.to_string(), TurnInput::Continue);
    Ok(())
}

// ─── liveness ─────────────────────────────────────────────────────────────

fn claim(app: &App, chat_id: &str) -> Result<(), AppError> {
    let mut rt = app.inner.runtime.lock().unwrap();
    let state = rt.entry(chat_id.to_string()).or_insert(ChatRuntime { running: false, streaming: None, error: None, run_id: None });
    if state.running {
        return Err(AppError::Busy);
    }
    state.running = true;
    state.error = None;
    state.streaming = None;
    state.run_id = Some(new_id("run"));
    Ok(())
}

fn release(app: &App, chat_id: &str, error: Option<String>) {
    let mut rt = app.inner.runtime.lock().unwrap();
    if let Some(s) = rt.get_mut(chat_id) {
        s.running = false;
        s.streaming = None;
        s.run_id = None;
        s.error = error;
    }
}

fn save(app: &App, record: &ChatRecord) -> Result<(), AppError> {
    app.inner.chats.save(record).map_err(|e| AppError::Store(e.to_string()))
}

fn stamp_id(m: &mut Value) {
    if let Some(o) = m.as_object_mut() {
        if !o.contains_key("id") {
            o.insert("id".into(), json!(new_id("msg")));
        }
    }
}

fn dismiss_open_questions(record: &mut ChatRecord) {
    let open: Vec<Value> = messages::unanswered_tool_calls(record.messages())
        .into_iter()
        .filter(|c| c.get("name").and_then(Value::as_str).is_some_and(lh_agent::is_question_tool))
        .collect();
    for call in open {
        let mut r = lh_agent::answer_tool_result(&call, &QuestionAnswer { dismissed: true, ..Default::default() }, &now_iso(), now_ms());
        stamp_id(&mut r);
        record.messages_mut().push(r);
    }
}

// ─── model resolution ─────────────────────────────────────────────────────

/// Session override → Strong slot → refusal. Test seam: queued faux scripts.
fn resolve_model(app: &App, record: Option<&ChatRecord>) -> Result<ModelSpec, AppError> {
    if let Some(q) = &app.inner.config.faux_scripts {
        let script = q.lock().unwrap().front().cloned().unwrap_or_default();
        return Ok(ModelSpec { provider: "faux".into(), id: "faux".into(), thinking_level: None, faux: Some(script) });
    }
    let settings = app.inner.settings.load().unwrap_or_default();
    let slot = settings.model_slot("strong");
    let (provider, id) = match record.and_then(|r| r.model_override()) {
        Some(m) => m,
        None => match &slot {
            Some(s) => (s.provider.clone(), s.id.clone()),
            None => return Err(AppError::ModelsNotConfigured),
        },
    };
    let thinking = record.and_then(|r| r.thinking_override()).or_else(|| slot.and_then(|s| s.thinking_level));
    Ok(ModelSpec { provider, id, thinking_level: thinking, faux: None })
}

fn next_model(app: &App, record: &ChatRecord) -> Result<ModelSpec, AppError> {
    if let Some(q) = &app.inner.config.faux_scripts {
        let script = q.lock().unwrap().pop_front().unwrap_or_default();
        return Ok(ModelSpec { provider: "faux".into(), id: "faux".into(), thinking_level: None, faux: Some(script) });
    }
    resolve_model(app, Some(record))
}

// ─── the run ──────────────────────────────────────────────────────────────

struct TurnHandler {
    app: App,
    chat_id: String,
    kind: AgentKind,
    ctx: Mutex<ToolContext>,
    /// Tool call ids of questions posed in this run (their placeholders are dropped).
    posed: Mutex<Vec<String>>,
}

#[async_trait]
impl RunHandler for TurnHandler {
    async fn execute_tool(&self, p: ToolExecuteParams) -> ToolResult {
        let result = {
            let mut ctx = self.ctx.lock().unwrap();
            let r = lh_agent::execute_tool(&p.tool_name, &p.tool_call_id, &p.args, &mut ctx);
            if lh_agent::is_question_tool(&p.tool_name) && !r.is_error {
                self.posed.lock().unwrap().push(p.tool_call_id.clone());
            }
            r
        };
        self.app.emit(AppEvent::Updated { chat_id: self.chat_id.clone() });
        result
    }

    async fn finish_turn(&self, p: FinishTurnParams) -> FinishTurnResult {
        FinishTurnResult { action: lh_agent::finish_turn_action(self.kind, &p.message, &p.tool_results).map(str::to_string) }
    }

    async fn convert_to_llm(&self, messages: Vec<Value>) -> Vec<Value> {
        lh_agent::to_llm_messages(&messages)
    }

    fn on_event(&self, event: Value) {
        match event.get("type").and_then(Value::as_str) {
            Some("message_update") => {
                let msg = &event["message"];
                if messages::role(msg) == "assistant" {
                    let text = messages::text_of(msg);
                    if let Some(s) = self.app.inner.runtime.lock().unwrap().get_mut(&self.chat_id) {
                        s.streaming = Some(text.clone());
                    }
                    self.app.emit(AppEvent::Streaming { chat_id: self.chat_id.clone(), text });
                }
            }
            Some("message_end") | Some("tool_execution_end") => {
                self.app.emit(AppEvent::Updated { chat_id: self.chat_id.clone() });
            }
            _ => {}
        }
    }
}

pub(crate) fn spawn_turn(app: App, chat_id: String, input: TurnInput) {
    tokio::spawn(async move {
        app.emit(AppEvent::TurnStarted { chat_id: chat_id.clone() });
        let outcome = run_turn(&app, &chat_id, input).await;
        let (error, handoff) = match outcome {
            Ok(handoff) => (None, handoff),
            Err(e) => (Some(e.to_string()), false),
        };
        release(&app, &chat_id, error.clone());
        app.emit(AppEvent::TurnSettled { chat_id: chat_id.clone(), error });
        app.emit(AppEvent::ChatsChanged);
        // A successful probe_done hands off to the teacher in a fresh turn.
        if handoff {
            if let Err(e) = start_handoff(&app, &chat_id).await {
                tracing::warn!(%chat_id, "probe handoff failed: {e}");
            }
        }
    });
}

async fn start_handoff(app: &App, chat_id: &str) -> Result<(), AppError> {
    let lock = app.chat_lock(chat_id);
    let _g = lock.lock().await;
    claim(app, chat_id)?;
    let mut record = app.load_chat(chat_id)?;
    let marker = lh_agent::probe_handoff_message(format!("steer_probe_{chat_id}"), now_ms());
    record.messages_mut().push(marker.clone());
    record.touch(now_iso());
    if let Err(e) = save(app, &record) {
        release(app, chat_id, None);
        return Err(e);
    }
    spawn_turn(app.clone(), chat_id.to_string(), TurnInput::Prompt(vec![marker]));
    Ok(())
}

/// Returns `Ok(true)` when the run concluded the probe (teacher handoff owed).
async fn run_turn(app: &App, chat_id: &str, input: TurnInput) -> Result<bool, AppError> {
    let record = app.load_chat(chat_id)?;
    let model = next_model(app, &record)?;
    let practice = record.kind() == ChatKind::Practice;
    let all = record.messages().to_vec();

    // History handed to Pi, and the input messages (already saved write-ahead).
    let (mut history, prompt) = match input {
        TurnInput::Prompt(msgs) => {
            let n = all.len().saturating_sub(msgs.len());
            (all[..n].to_vec(), Some(msgs))
        }
        TurnInput::Continue => (all.clone(), None),
    };
    // Retry: omit a failed assistant tail from the model context (it stays on disk).
    if prompt.is_none() {
        while history.last().is_some_and(|m| {
            messages::role(m) == "assistant" && m.get("stopReason").and_then(Value::as_str) == Some("error")
        }) {
            history.pop();
        }
    }
    let kind = lh_agent::agent_kind_for(practice, &all);
    let settings = app.inner.settings.load().unwrap_or_default();
    let tool_settings = ToolSettings {
        explain: settings.explain_mode(),
        claude_family: model.provider == "claude-code" || model.id.to_lowercase().contains("claude"),
    };
    let ctx = ToolContext {
        plan: record.tree(),
        home: dirs_home(),
        sensitive_extra: vec![app.inner.config.auth_file.clone()],
        question_posed: false,
        probe_done: false,
        plan_changed: false,
        active_problem: false,
    };
    let run_id = app
        .inner
        .runtime
        .lock()
        .unwrap()
        .get(chat_id)
        .and_then(|s| s.run_id.clone())
        .unwrap_or_else(|| new_id("run"));
    let handler = Arc::new(TurnHandler {
        app: app.clone(),
        chat_id: chat_id.to_string(),
        kind,
        ctx: Mutex::new(ctx),
        posed: Mutex::new(vec![]),
    });
    let passed_len = history.len() + prompt.as_ref().map(Vec::len).unwrap_or(0);
    let params = AgentRunParams {
        run_id,
        model,
        system_prompt: lh_agent::system_prompt(kind),
        tools: lh_agent::tool_decls(kind, &tool_settings),
        messages: history,
        prompt,
        hooks: Hooks { finish_turn: true },
        tool_execution: Some("parallel".into()),
        session_id: Some(chat_id.to_string()),
    };
    let result = app.inner.pi.run_agent(params, handler.clone()).await;

    // ── settlement ──
    let lock = app.chat_lock(chat_id);
    let _g = lock.lock().await;
    let mut record = app.load_chat(chat_id)?;
    let (new_messages, error) = match result {
        Ok(r) => {
            let new: Vec<Value> = r.messages.into_iter().skip(passed_len).collect();
            let failed = new.iter().rev().find(|m| messages::role(m) == "assistant").and_then(|m| {
                match m.get("stopReason").and_then(Value::as_str) {
                    Some("error") => Some(m.get("errorMessage").and_then(Value::as_str).unwrap_or("The model request failed").to_string()),
                    _ => None,
                }
            });
            (new, failed.or(r.error_message.filter(|e| !e.is_empty() && e != "aborted")))
        }
        Err(e) => (vec![], Some(e.to_string())),
    };
    let posed = handler.posed.lock().unwrap().clone();
    for mut m in new_messages {
        // Question placeholders are not persisted; the learner's answer becomes the result later.
        if messages::role(&m) == "toolResult" {
            let call_id = m.get("toolCallId").and_then(Value::as_str).unwrap_or_default();
            let is_err = m.get("isError").and_then(Value::as_bool).unwrap_or(false);
            if !is_err && posed.iter().any(|p| p == call_id) {
                continue;
            }
        }
        stamp_id(&mut m);
        record.messages_mut().push(m);
    }
    let (plan, plan_changed, probe_done) = {
        let ctx = handler.ctx.lock().unwrap();
        (ctx.plan.clone(), ctx.plan_changed, ctx.probe_done)
    };
    if plan_changed {
        if let Some(tree) = plan {
            record.set_tree(&tree);
        }
    }
    record.touch(now_iso());
    save(app, &record)?;
    if let Some(e) = error {
        return Err(AppError::Pi(e));
    }
    Ok(probe_done && kind == AgentKind::Prober)
}

fn dirs_home() -> std::path::PathBuf {
    std::env::var_os("HOME").map(Into::into).unwrap_or_else(|| std::path::PathBuf::from("/"))
}
