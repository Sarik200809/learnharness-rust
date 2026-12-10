//! H5c `App` wrappers: the silent dismissal (turn-less write-ahead or
//! parked mid-turn) and the composer's mid-turn user steer.
//! parity: `app/api/chats/[id]/dismiss/route.ts` +
//! `app/api/chats/[id]/steer/route.ts` over `parseDismissInput` /
//! `dismissAppends` / `parseUserSteerInput`
//! (`src/core/input-events.ts:97-178`), `parkDismissal` /
//! `applyParkedDismissal` (`src/server/dismissal-park.ts`),
//! `preparePluginQuestionDismissal` (`src/server/plugin-questions.ts:
//! 189-200`), `prepareAndSteerChat` / `steerLiveChat`
//! (`src/server/jobs.ts:333-364`) — spec 03 §1.3, §4.5, Appendix A.
//!
//! The park registry is process-global keyed by (data dir, chat id) —
//! the Rust analogue of TS's `globalThis.__lhParkedDismissals`
//! (dismissal-park.ts:38-45): one parked dismissal per chat,
//! last-write-wins, ephemeral. Settlement drains it in
//! `crate::turn::spawn_turn`'s tail (after persist, before release /
//! `turn-settled`), the TS `onFinish` ordering law.
//!
//! The live steer rides the EXISTING wake seam, no new Pi protocol:
//! `live_agents` (chat → run id) + the memory-only `user_steers`
//! registry + `PiClient::steer`, reconciled at settlement by
//! `reconcile_user_steers` (jobs.ts `steerLiveChat` /
//! `reconcileUserSteers`).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use lh_core::chat::ChatRecord;
use lh_core::ids::{new_id, now_iso, now_ms};
use lh_core::messages as lh_messages;
use lh_core::plugin_questions::{same_occurrence, PluginQuestionOccurrence};
use lh_core::question::tool_question_kind;
use lh_core::submission_images::{
    native_answer_content, user_message_with_images, validate_submission_image_array, ImageContent,
    SubmissionImageChannels,
};
use serde_json::{json, Map, Value};

use crate::app::{App, AppError, AppEvent};

/// TS `DismissInput` (`input-events.ts:97-103`): the silent dismissal
/// event. The builtin `dismiss` answer rides as raw JSON (its
/// `details` are persisted verbatim by `newAnswerResult`).
#[derive(Debug, Clone, PartialEq)]
pub enum DismissInput {
    Dismiss {
        tool_call_id: String,
        answer: Value,
    },
    DismissProblem {
        problem_call_id: String,
    },
    DismissPluginQuestion {
        question_id: Option<String>,
        occurrence: PluginQuestionOccurrence,
    },
}

impl DismissInput {
    fn is_plugin(&self) -> bool {
        matches!(self, DismissInput::DismissPluginQuestion { .. })
    }
}

/// Outcome of [`App::dismiss_chat`]: `Done` → HTTP 200 `{ok:true}`;
/// `Parked` → HTTP 202 `{ok:true, parked:true}` (the turn's settle
/// path applies it, dismissal-park.ts).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DismissOutcome {
    Done,
    Parked,
}

/// TS `UserSteerInput` (`input-events.ts:140`): one mid-turn composer
/// message with a client-minted id.
#[derive(Debug, Clone, PartialEq)]
pub struct UserSteerInput {
    pub id: String,
    pub text: String,
    pub images: Vec<ImageContent>,
}

/// Outcome of [`App::steer_chat_live`]: TS `prepareAndSteerChat`'s
/// `"accepted" | "settled" | "stale"` (jobs.ts:333).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteerOutcome {
    Accepted,
    Settled,
    Stale,
}

/// The TS stale-dismissal refusal (`plugin-questions.ts:198`).
const ERR_PLUGIN_QUESTION_STALE: &str =
    "This question is no longer pending. Sync the saved session before trying again.";

// ─── parsing (TS parseDismissInput / parseUserSteerInput) ─────────────────────

/// JS `String(value)` for the `unknown input type` message
/// (`input-events.ts:119,146`, `:286`).
fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_string(),
        Some(Value::Null) => "null".to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|i| js_string(Some(i)))
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".to_string(),
    }
}

/// The `typeof input === "object"` gate (arrays pass, as in JS).
fn object_like(value: &Value) -> bool {
    matches!(value, Value::Object(_) | Value::Array(_))
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key)
}

fn non_empty_string<'a>(value: Option<&'a Value>) -> Option<&'a str> {
    value.and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// TS `parsePluginQuestionOccurrence` (`input-events.ts:194-199`).
fn parse_occurrence(value: Option<&Value>) -> Result<PluginQuestionOccurrence, String> {
    let err = || "Plugin question input requires an exact occurrence".to_string();
    let value = value.filter(|v| object_like(v)).ok_or_else(err)?;
    let message_id = non_empty_string(field(value, "messageId")).ok_or_else(err)?;
    let tool_call_id = non_empty_string(field(value, "toolCallId")).ok_or_else(err)?;
    let tool_name = non_empty_string(field(value, "toolName")).ok_or_else(err)?;
    let content_index = field(value, "contentIndex")
        .and_then(Value::as_f64)
        .filter(|n| {
            n.is_finite()
                && n.fract() == 0.0
                && (0.0..=9_007_199_254_740_991.0).contains(n)
                && *n >= 0.0
        })
        .ok_or_else(err)?;
    Ok(PluginQuestionOccurrence {
        message_id: message_id.to_string(),
        content_index: content_index as usize,
        tool_call_id: tool_call_id.to_string(),
        tool_name: tool_name.to_string(),
    })
}

/// TS `parseDismissInput` (`input-events.ts:106-131`); errors are the
/// `ChatInputError` messages verbatim (the route answers 400).
pub fn parse_dismiss_input(raw: &Value) -> Result<DismissInput, String> {
    if !object_like(raw) {
        return Err("input must be an object".to_string());
    }
    let type_value = field(raw, "type");
    match type_value.and_then(Value::as_str) {
        Some("dismiss-plugin-question") => {
            let question_id = match field(raw, "questionId") {
                None => None,
                Some(v) => Some(
                    non_empty_string(Some(v))
                        .ok_or_else(|| {
                            "dismiss-plugin-question requires a valid questionId".to_string()
                        })?
                        .to_string(),
                ),
            };
            let occurrence = parse_occurrence(field(raw, "occurrence"))?;
            Ok(DismissInput::DismissPluginQuestion {
                question_id,
                occurrence,
            })
        }
        Some("dismiss-problem") => {
            let problem_call_id = non_empty_string(field(raw, "problemCallId"))
                .ok_or_else(|| "dismiss-problem input requires problemCallId".to_string())?;
            Ok(DismissInput::DismissProblem {
                problem_call_id: problem_call_id.to_string(),
            })
        }
        Some("dismiss") => {
            let tool_call_id = non_empty_string(field(raw, "toolCallId"))
                .ok_or_else(|| "dismiss input requires toolCallId".to_string())?
                .to_string();
            let answer = field(raw, "answer").filter(|v| object_like(v));
            let Some(answer) = answer else {
                return Err("dismiss input requires the dismissal answer object".to_string());
            };
            if field(answer, "dismissed") != Some(&Value::Bool(true)) {
                return Err(
                    "dismiss input's answer must be a dismissal (dismissed: true)".to_string(),
                );
            }
            Ok(DismissInput::Dismiss {
                tool_call_id,
                answer: answer.clone(),
            })
        }
        _ => Err(format!("unknown input type: {}", js_string(type_value))),
    }
}

/// TS `parseUserSteerInput` (`input-events.ts:142-155`).
pub fn parse_user_steer_input(raw: &Value) -> Result<UserSteerInput, String> {
    if !object_like(raw) {
        return Err("input must be an object".to_string());
    }
    let type_value = field(raw, "type");
    if type_value.and_then(Value::as_str) != Some("steer") {
        return Err(format!("unknown input type: {}", js_string(type_value)));
    }
    let id = non_empty_string(field(raw, "id"))
        .ok_or_else(|| "steer input requires a client-minted id".to_string())?
        .to_string();
    // TS parses images before the text law (input-events.ts:150-153).
    let images = match field(raw, "images") {
        None => Vec::new(),
        Some(value) => validate_submission_image_array(value)?,
    };
    let text = field(raw, "text").and_then(Value::as_str);
    match text {
        Some(text) if !text.trim().is_empty() || !images.is_empty() => Ok(UserSteerInput {
            id,
            text: text.to_string(),
            images,
        }),
        _ => Err("steer input requires non-empty text or images".to_string()),
    }
}

// ─── dismissal appends (pure over the record) ─────────────────────────────────

/// TS `assertPluginQuestionInputAllowed` (`input-events.ts:186-192`):
/// a pending answerable/unreadable plugin question refuses every
/// non-plugin dismissal.
fn assert_plugin_gate(record: &ChatRecord, input: &DismissInput) -> Result<(), AppError> {
    if input.is_plugin() {
        return Ok(());
    }
    let blocked = lh_messages::plugin_question_calls_of(record.messages())
        .iter()
        .any(|c| {
            matches!(
                c.status,
                lh_messages::PluginQuestionCallStatus::Answerable
                    | lh_messages::PluginQuestionCallStatus::Unreadable
            )
        });
    if blocked {
        Err(AppError::Invalid(
            "Answer or dismiss the pending plugin question first".to_string(),
        ))
    } else {
        Ok(())
    }
}

fn occurrence_value(occurrence: &PluginQuestionOccurrence) -> Value {
    json!({
        "messageId": occurrence.message_id,
        "contentIndex": occurrence.content_index,
        "toolCallId": occurrence.tool_call_id,
        "toolName": occurrence.tool_name,
    })
}

/// TS `cancellation` + `nativeResult` (`plugin-questions.ts:166-172`,
/// `:35-41`): the `plugin-question-cancelled` toolResult, reason
/// `dismissed`. Mirrors `crate::turn::plugin_cancellation_result`.
fn plugin_cancellation_result(
    occurrence: &PluginQuestionOccurrence,
    question_id: Option<&str>,
) -> Value {
    let mut details = Map::new();
    details.insert("kind".into(), json!("plugin-question-cancelled"));
    if let Some(question_id) = question_id {
        details.insert("questionId".into(), json!(question_id));
    }
    details.insert("occurrence".into(), occurrence_value(occurrence));
    details.insert("reason".into(), json!("dismissed"));
    let mut m = Map::new();
    m.insert("id".into(), json!(new_id("msg")));
    m.insert("role".into(), json!("toolResult"));
    m.insert("toolCallId".into(), json!(occurrence.tool_call_id));
    m.insert("toolName".into(), json!(occurrence.tool_name));
    m.insert("lhQuestionOccurrence".into(), occurrence_value(occurrence));
    m.insert("details".into(), Value::Object(details));
    m.insert(
        "content".into(),
        native_answer_content(
            "The learner dismissed this question without submitting an answer.",
            None,
        ),
    );
    m.insert("isError".into(), json!(false));
    m.insert("timestamp".into(), json!(now_ms()));
    Value::Object(m)
}

/// TS `preparePluginQuestionDismissal` (`plugin-questions.ts:189-200`):
/// exact saved-occurrence authority for a posed (answerable) snapshot,
/// or the unreadable-pending identity. Any mismatch is the one stale
/// refusal string.
fn prepare_plugin_dismissal(
    record: &ChatRecord,
    input: &DismissInput,
) -> Result<Vec<Value>, AppError> {
    let DismissInput::DismissPluginQuestion {
        question_id,
        occurrence,
    } = input
    else {
        return Err(AppError::Invalid(
            "Plugin question dismissal requires canonical server validation".to_string(),
        ));
    };
    let stale = || AppError::Invalid(ERR_PLUGIN_QUESTION_STALE.to_string());
    let calls = lh_messages::plugin_question_calls_of(record.messages());
    // `pendingPluginQuestionOf`: first answerable call's snapshot.
    if let Some(call) = calls
        .iter()
        .find(|c| c.status == lh_messages::PluginQuestionCallStatus::Answerable)
    {
        if let Some(snapshot) = &call.snapshot {
            // `requireCurrent`: questionId exact + occurrence exact.
            if question_id.as_deref() != Some(snapshot.question_id.as_str())
                || !same_occurrence(occurrence, &snapshot.occurrence)
            {
                return Err(stale());
            }
            return Ok(vec![plugin_cancellation_result(
                &snapshot.occurrence,
                Some(&snapshot.question_id),
            )]);
        }
        // No readable snapshot: TS falls through to the unreadable arm.
    }
    if let Some(call) = calls
        .iter()
        .find(|c| c.status == lh_messages::PluginQuestionCallStatus::Unreadable)
    {
        let found_id = match &call.annotation {
            lh_core::plugin_questions::PluginQuestionAnnotationRead::Unreadable { identity } => {
                identity.as_ref().map(|i| i.question_id.clone())
            }
            _ => None,
        };
        let question_matches = match (&question_id, &found_id) {
            (None, _) => true,
            (Some(given), Some(found)) => given == found,
            (Some(_), None) => false,
        };
        if !same_occurrence(occurrence, &call.occurrence) || !question_matches {
            return Err(stale());
        }
        return Ok(vec![plugin_cancellation_result(
            &call.occurrence,
            found_id.as_deref(),
        )]);
    }
    Err(stale())
}

/// TS `newProblemDismissedMarker` (`native-messages.ts:396-406`).
fn problem_dismissed_marker(problem_call_id: &str) -> Value {
    let mut m = Map::new();
    m.insert("id".into(), json!(new_id("msg")));
    m.insert("role".into(), json!("custom"));
    m.insert("customType".into(), json!("problem-dismissed"));
    m.insert("content".into(), json!(""));
    m.insert("display".into(), json!(true));
    m.insert(
        "details".into(),
        json!({ "problemCallId": problem_call_id }),
    );
    m.insert("timestamp".into(), json!(now_ms()));
    Value::Object(m)
}

/// TS `newAnswerResult` (`native-messages.ts:250-267`) for a dismissal
/// answer: `details` is the raw answer verbatim; the model-facing
/// content text is `compactAnswerForModel` — the dismissed branch is
/// exactly `{kind, dismissed: true}` (`question-core.ts:818-819`,
/// guaranteed here by `parseDismissInput`).
fn dismissal_answer_result(tool: &str, tool_call_id: &str, answer: &Value) -> Value {
    let kind = field(answer, "kind").cloned().unwrap_or(Value::Null);
    let compact = json!({ "kind": kind, "dismissed": true });
    let text = serde_json::to_string(&compact).unwrap_or_default();
    let channels = answer_images_channels(answer);
    let mut m = Map::new();
    m.insert("id".into(), json!(new_id("msg")));
    m.insert("role".into(), json!("toolResult"));
    m.insert("toolCallId".into(), json!(tool_call_id));
    m.insert("toolName".into(), json!(tool));
    m.insert(
        "content".into(),
        native_answer_content(&text, channels.as_ref()),
    );
    m.insert("details".into(), answer.clone());
    m.insert("isError".into(), json!(false));
    m.insert("timestamp".into(), json!(now_ms()));
    Value::Object(m)
}

/// The answer's image channels, structurally validated when present
/// (TS `newAnswerResult` passes `answer.images` through to
/// `nativeAnswerContent`; a malformed channel set reads as no images
/// here — the parse layer owns honest refusals for live answers).
fn answer_images_channels(answer: &Value) -> Option<SubmissionImageChannels> {
    let images = field(answer, "images")?;
    let obj = images.as_object()?;
    let mut channels = SubmissionImageChannels::default();
    for (key, target) in [
        ("answer", &mut channels.answer),
        ("thinking", &mut channels.thinking),
        ("readingThinking", &mut channels.reading_thinking),
    ] {
        if let Some(value) = obj.get(key) {
            *target = validate_submission_image_array(value).ok()?;
        }
    }
    Some(channels)
}

/// TS `dismissAppends` (`input-events.ts:160-178`) for the builtin
/// targets. Validation failures are `AppError::Invalid` carrying the
/// `ChatInputError` strings verbatim (HTTP 400).
fn dismiss_appends(record: &ChatRecord, input: &DismissInput) -> Result<Vec<Value>, AppError> {
    assert_plugin_gate(record, input)?;
    match input {
        DismissInput::DismissPluginQuestion { .. } => Err(AppError::Invalid(
            "Plugin question dismissal requires canonical server validation".to_string(),
        )),
        DismissInput::DismissProblem { problem_call_id } => {
            let active = lh_messages::active_problem_of(record.messages());
            match active {
                Some(problem) if problem.tool_call_id == *problem_call_id => {
                    Ok(vec![problem_dismissed_marker(problem_call_id)])
                }
                _ => Err(AppError::Invalid(
                    "dismiss-problem input targets no active problem".to_string(),
                )),
            }
        }
        DismissInput::Dismiss {
            tool_call_id,
            answer,
        } => {
            // `danglingQuestionOf`: the FIRST answerable question call.
            let pending = lh_messages::question_calls_of(record.messages())
                .into_iter()
                .find(|c| c.status == lh_messages::QuestionCallStatus::Answerable);
            let Some(pending) = pending.filter(|p| &p.tool_call_id == tool_call_id) else {
                return Err(AppError::Invalid(
                    "dismiss input targets no pending question call".to_string(),
                ));
            };
            if field(answer, "kind").and_then(Value::as_str)
                != Some(tool_question_kind(&pending.tool))
            {
                return Err(AppError::Invalid(
                    "dismiss input's answer kind does not match the question".to_string(),
                ));
            }
            Ok(vec![dismissal_answer_result(
                &pending.tool,
                tool_call_id,
                answer,
            )])
        }
    }
}

// ─── the park registry (dismissal-park.ts) ────────────────────────────────────

fn parked_registry() -> &'static Mutex<HashMap<String, DismissInput>> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, DismissInput>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn park_key(app: &App, chat_id: &str) -> String {
    format!("{}\u{0}{chat_id}", app.config().data_dir.display())
}

/// Park (or overwrite) the chat's dismissal intent. TS
/// `parkDismissal` (dismissal-park.ts:49-51).
pub(crate) fn park_dismissal(app: &App, chat_id: &str, input: DismissInput) {
    parked_registry()
        .lock()
        .unwrap()
        .insert(park_key(app, chat_id), input);
}

/// Take the chat's parked dismissal (removes it). TS
/// `takeParkedDismissal` (dismissal-park.ts:55-60).
pub(crate) fn take_parked_dismissal(app: &App, chat_id: &str) -> Option<DismissInput> {
    parked_registry()
        .lock()
        .unwrap()
        .remove(&park_key(app, chat_id))
}

/// Apply the chat's parked dismissal against the CURRENT record (TS
/// `applyParkedDismissal`, dismissal-park.ts:69-87): validation at
/// apply time; a refusal means the dismissed thing never materialized
/// — the park drops silently. Emits `Updated` +
/// [`AppEvent::RecordChanged`] exactly when something was written.
/// Drains from
/// `crate::turn::spawn_turn`'s settlement tail.
pub(crate) async fn apply_parked_dismissal(app: &App, chat_id: &str) {
    let Some(input) = take_parked_dismissal(app, chat_id) else {
        return;
    };
    let lock = app.chat_lock(chat_id);
    let _g = lock.lock().await;
    let Ok(mut record) = app.load_chat(chat_id) else {
        return;
    };
    let appends = if input.is_plugin() {
        prepare_plugin_dismissal(&record, &input)
    } else {
        dismiss_appends(&record, &input)
    };
    let Ok(appends) = appends else {
        return; // never materialized — drop the park silently
    };
    record.messages_mut().extend(appends);
    record.touch(now_iso());
    if app
        .inner
        .chats
        .save(&record)
        .map_err(|e| AppError::Store(e.to_string()))
        .is_err()
    {
        return;
    }
    app.emit(AppEvent::Updated {
        chat_id: chat_id.to_string(),
    });
    // parity: dismissal-park.ts:82 — `record-changed` exactly when
    // something was written (the save above), before turn-settled.
    app.emit(AppEvent::RecordChanged {
        chat_id: chat_id.to_string(),
    });
}

// ─── App entry points ─────────────────────────────────────────────────────────

impl App {
    /// The silent dismissal (TS dismiss route): validates against
    /// current truth under the chat lock; parks while a turn runs
    /// (plugin targets also abort the owner turn, route :63-67);
    /// otherwise write-ahead appends + `record-changed`, no turn.
    /// Refusals are `AppError::Invalid` with the TS `ChatInputError`
    /// strings (HTTP 400); unknown chat is `AppError::NotFound`.
    pub async fn dismiss_chat(
        &self,
        chat_id: &str,
        input: DismissInput,
    ) -> Result<DismissOutcome, AppError> {
        let lock = self.chat_lock(chat_id);
        let _g = lock.lock().await;
        let mut record = self.load_chat(chat_id)?;
        assert_plugin_gate(&record, &input)?;
        // Plugin targets validate their exact saved occurrence BEFORE
        // the park decision (route :49-56); the appends are recomputed
        // at apply time when parked.
        let plugin_prep = if input.is_plugin() {
            Some(prepare_plugin_dismissal(&record, &input)?)
        } else {
            None
        };
        if self.is_running(chat_id) {
            park_dismissal(self, chat_id, input.clone());
            if input.is_plugin() {
                // `abortTurn(id)` — the outcome is the route's to
                // ignore (fire-and-forget bookkeeping).
                let _ = self.abort(chat_id).await;
            }
            return Ok(DismissOutcome::Parked);
        }
        let appends = match plugin_prep {
            Some(appends) => appends,
            None => dismiss_appends(&record, &input)?,
        };
        record.messages_mut().extend(appends);
        record.touch(now_iso());
        self.inner
            .chats
            .save(&record)
            .map_err(|e| AppError::Store(e.to_string()))?;
        self.emit(AppEvent::Updated {
            chat_id: chat_id.to_string(),
        });
        // parity: app/api/chats/[id]/dismiss/route.ts:80 — the
        // turn-less write-ahead emits `record-changed` post-save.
        self.emit(AppEvent::RecordChanged {
            chat_id: chat_id.to_string(),
        });
        Ok(DismissOutcome::Done)
    }

    /// Hand one user steer to the chat's LIVE run (TS
    /// `prepareAndSteerChat` + `steerLiveChat`, jobs.ts:333-364):
    /// captures the live run + session identity, rechecks both with
    /// no await in between (image channels are structurally parsed
    /// route-side; TS's byte-size prep has no Rust analogue yet —
    /// suggested deviation), registers the memory-only copy, and
    /// hands the message to Pi's steering queue. No live run is
    /// `Settled` (the client's plain-send fallback); an identity
    /// change is `Stale`.
    pub async fn steer_chat_live(
        &self,
        chat_id: &str,
        input: UserSteerInput,
    ) -> Result<SteerOutcome, AppError> {
        let captured_run = {
            let wake = self.inner.wake.lock().unwrap();
            wake.live_agents.get(chat_id).cloned()
        };
        let Some(run_id) = captured_run else {
            return Ok(SteerOutcome::Settled);
        };
        let Ok(session) = self.load_chat(chat_id) else {
            return Ok(SteerOutcome::Stale);
        };
        let identity = (session.created_at().to_string(), session.kind());
        // TS `newUserSteer` (native-messages.ts:240-242): a plain user
        // message carrying the client-minted id.
        let message =
            user_message_with_images(input.id.clone(), &input.text, &input.images, now_ms());
        // Rechecks — no await separates these from the registry
        // handoff below (jobs.ts:342-348).
        let current_identity = self
            .load_chat(chat_id)
            .ok()
            .map(|r| (r.created_at().to_string(), r.kind()));
        if current_identity.as_ref() != Some(&identity) {
            return Ok(SteerOutcome::Stale);
        }
        let current_run = {
            let wake = self.inner.wake.lock().unwrap();
            wake.live_agents.get(chat_id).cloned()
        };
        match current_run {
            None => return Ok(SteerOutcome::Settled),
            Some(current) if current != run_id => return Ok(SteerOutcome::Stale),
            _ => {}
        }
        {
            let mut wake = self.inner.wake.lock().unwrap();
            wake.user_steers
                .entry(chat_id.to_string())
                .or_default()
                .push(message.clone());
        }
        // TS `agent.steer(message)` is synchronous in-process; the
        // sidecar RPC is its await — `prepareAndSteerChat` is async
        // for the same reason. `ok:false` (the run ended between the
        // capture and the handoff) is the settled race: the registry
        // copy above still rides the next run (stranding safety).
        match self.inner.pi.steer(&run_id, message).await {
            Ok(true) => Ok(SteerOutcome::Accepted),
            Ok(false) | Err(_) => Ok(SteerOutcome::Settled),
        }
    }
}
