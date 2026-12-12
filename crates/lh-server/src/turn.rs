//! Turn lifecycle. TS: `src/server/chat-handler.ts`, `turn-service.ts`,
//! `turn-runs.ts` (first slice: admission → write-ahead input → Pi run →
//! settlement; compaction gate/kick wired per spec 03 §1.3/§1.6; no jobs
//! or side chats yet).
//!
//! Order (TS admission order, simplified):
//! 1. refuse a competing turn (`Busy`, TS 409),
//! 2. resolve the model (`ModelsNotConfigured`, TS 503),
//! 3. save the learner input BEFORE inference (write-ahead),
//! 4. run a fresh Pi agent from saved history in the sidecar,
//! 5. settle: persist new messages (question placeholders dropped, ids
//!    stamped, partial output kept on abort/failure) plus the turn's
//!    plan-block marker when it carried a successful `plan_init`
//!    (TS `planBlocksFor`), plan tree, then release liveness and emit
//!    `TurnSettled`.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use lh_agent::plugin_contributions::{
    PluginToolContribution, QuestionVariant, SynthesizedProblemTool, SynthesizedQuestionTool,
};
use lh_agent::{AgentKind, ToolContext, ToolSettings};
use lh_core::chat::{CallUsage, ChatKind, ChatRecord, TurnUsage};
use lh_core::ids::{new_id, now_iso, now_ms, uuid_v4};
use lh_core::messages;
use lh_core::question::QuestionAnswer;
use lh_core::submission_images::{
    native_answer_content, user_message_with_images, validate_submission_image, ImageContent,
    SubmissionImageChannels, SubmissionImagePolicy,
};
use lh_pi_client::RunHandler;
use lh_pi_protocol::*;
use serde_json::{json, Value};

use crate::app::{App, AppError, AppEvent, ChatRuntime};

/// What starts a turn.
pub(crate) enum TurnInput {
    /// New messages (already saved write-ahead) to prompt with.
    Prompt(Vec<Value>),
    /// Wake-pipeline steer markers (already saved write-ahead by
    /// `start_wake_turn`). TS `SteerInput` (`input-events.ts`):
    /// `steers {steers}` is the server-originated composition.
    Steers(Vec<Value>),
    /// Continue from saved history. `retry` marks the
    /// failed-tail-omission path (TS `retry` input), which the
    /// side-budget law treats specially (side_chat::side_budget_retry_drops).
    Continue { retry: bool },
}

pub(crate) async fn create_chat(
    app: &App,
    practice: bool,
    first_message: String,
) -> Result<String, AppError> {
    let text = first_message.trim().to_string();
    if text.is_empty() {
        return Err(AppError::Invalid(
            "write what you want to learn first".into(),
        ));
    }
    // Refuse before creating anything when no model is configured.
    resolve_model(app, None)?;
    let id = new_id("chat");
    let title = lh_core::title::title_from_prompt(&text);
    let mut record = ChatRecord::new(
        id.clone(),
        if title.is_empty() {
            "Untitled session".into()
        } else {
            title
        },
        now_iso(),
    );
    if practice {
        record.0.insert("kind".into(), json!("practice"));
    }
    save(app, &record)?;
    app.emit(AppEvent::ChatsChanged);
    send_message(app, &id, text).await?;
    Ok(id)
}

pub(crate) async fn send_message(app: &App, chat_id: &str, text: String) -> Result<(), AppError> {
    send_message_with_images(app, chat_id, text, Vec::new()).await
}

/// Text input with explicit byte images. TS: the `text` input event
/// (`input-events.ts:63,242-248`) prepared at admission step 10
/// (`chat-handler.ts:364-366`, spec 03 §1.3): images are structurally
/// validated, sniff-checked against their declaration, and resized to
/// the conversation model's envelope BEFORE anything is appended —
/// any refusal keeps the input (the chat record is unchanged).
/// Empty text is allowed iff images are present (TS parse law).
pub(crate) async fn send_message_with_images(
    app: &App,
    chat_id: &str,
    text: String,
    images: Vec<ImageContent>,
) -> Result<(), AppError> {
    let text = text.trim().to_string();
    if text.is_empty() && images.is_empty() {
        return Err(AppError::Invalid("empty message".into()));
    }
    // parity: chat-handler.ts:237 — reconcile compatibility before
    // any learner input is evaluated (plugin-questions.ts:228-241).
    reconcile_plugin_question_compatibility(app, chat_id).await;
    // Admission prelude (TS chat-handler.ts steps 6+8, spec 03 §1.3):
    // peek-load (no lock) → BYOK/model refusal → THE COMPACTION GATE,
    // all BEFORE chat_lock/claim and any durable write. The peek
    // resolve refuses only; the locked section below re-resolves as
    // before (faux peek never pops a script). Projection: saved +
    // the about-to-append user message (side chats not ported yet).
    // Image preparation (step 10) rides the peek phase after the model
    // resolve, so the projection/save/spawn below all carry the exact
    // processed blocks; the locked section re-checks the captured
    // policy key before appending (step 12 stale seam).
    let peek = app.load_chat(chat_id)?;
    assert_plugin_question_input_allowed(&peek)?;
    let spec = resolve_model(app, Some(&peek))?;
    let policy = submission_policy_for_spec(app, &spec);
    let prepared_images = prepare_submission_images(&images, &policy)?;
    let captured_key = policy.policy_key();
    let msg = if prepared_images.is_empty() {
        messages::user_text(new_id("msg"), &text, now_ms())
    } else {
        user_message_with_images(new_id("msg"), &text, &prepared_images, now_ms())
    };
    // Prospective side delivery rides the compaction projection (TS
    // chat-handler.ts:598-601: non-answer inputs order entries BEFORE
    // the appends). Delivery itself joins the SDK request at its
    // preparation boundary in `run_turn`, never here.
    let mut after_input = peek.messages().to_vec();
    after_input.push(msg.clone());
    let side_entries = crate::side_chat::prospective_side_entries(app, &peek, &after_input);
    let mut projected: Vec<Value> = peek.messages().to_vec();
    projected.extend(side_entries);
    projected.push(msg.clone());
    if let Some(deps) = crate::compaction::build_compaction_deps(app, chat_id, Some(projected)) {
        app.ensure_compacted(deps, chat_id).await;
    }
    let lock = app.chat_lock(chat_id);
    let _g = lock.lock().await;
    claim(app, chat_id)?;
    let prepared = (|| {
        let mut record = app.load_chat(chat_id)?;
        let spec = resolve_model(app, Some(&record))?;
        if !prepared_images.is_empty() {
            let current = submission_policy_for_spec(app, &spec);
            if current.policy_key() != captured_key {
                return Err(AppError::Invalid(ERR_SUBMISSION_STALE.to_string()));
            }
        }
        // Typing past an open question dismisses it (keeps the transcript valid
        // for the provider: every tool call needs a result).
        dismiss_open_questions(&mut record);
        record.messages_mut().push(msg.clone());
        record.touch(now_iso());
        save(app, &record)?;
        Ok::<_, AppError>(msg.clone())
    })();
    match prepared {
        Ok(msg) => {
            spawn_turn(
                app.clone(),
                chat_id.to_string(),
                TurnInput::Prompt(vec![msg]),
            );
            Ok(())
        }
        Err(e) => {
            release(app, chat_id, None);
            Err(e)
        }
    }
}

pub(crate) async fn answer_question(
    app: &App,
    chat_id: &str,
    tool_call_id: &str,
    answer: QuestionAnswer,
) -> Result<(), AppError> {
    answer_question_with_images(
        app,
        chat_id,
        tool_call_id,
        answer,
        SubmissionImageChannels::default(),
    )
    .await
}

/// Answer a pending question with explicit answer/thinking/
/// reading-thinking image channels. TS: the `answer` input event's
/// `answer.images` (`input-events.ts:64,256-260`), prepared as
/// channels at admission (`chat-handler.ts:367-369`) and persisted as
/// labelled toolResult content blocks (`native-messages.ts:217-224`).
/// Refusals append nothing (input kept). Occurrence binding is the
/// direct-API open-call check below; the input-events occurrence law
/// belongs to the future lh-http parser.
pub(crate) async fn answer_question_with_images(
    app: &App,
    chat_id: &str,
    tool_call_id: &str,
    answer: QuestionAnswer,
    images: SubmissionImageChannels,
) -> Result<(), AppError> {
    // parity: chat-handler.ts:237 — reconcile before input evaluation.
    reconcile_plugin_question_compatibility(app, chat_id).await;
    let has_images = !images.is_empty();
    let mut prepared_channels = SubmissionImageChannels::default();
    let mut captured_key: Option<String> = None;
    // Admission prelude (TS steps 2/6/8): peek-load → answer-target
    // check → model refusal → COMPACTION GATE, before the chat_lock.
    // The synthesized answer result is computed pre-gate for the
    // PROJECTION only (saved + result); the locked section below
    // rebuilds and inserts it post-gate exactly as before.
    {
        let peek = app.load_chat(chat_id)?;
        assert_plugin_question_input_allowed(&peek)?;
        let peek_call = messages::unanswered_tool_calls(peek.messages())
            .into_iter()
            .find(|c| c.get("id").and_then(Value::as_str) == Some(tool_call_id));
        let Some(peek_call) = peek_call else {
            return Err(AppError::Invalid("that question is no longer open".into()));
        };
        let spec = resolve_model(app, Some(&peek))?;
        if has_images {
            let policy = submission_policy_for_spec(app, &spec);
            prepared_channels = prepare_submission_image_channels(&images, &policy)?;
            captured_key = Some(policy.policy_key());
        }
        let mut result = lh_agent::answer_tool_result(&peek_call, &answer, &now_iso(), now_ms());
        stamp_id(&mut result);
        apply_answer_images(&mut result, &prepared_channels);
        let mut projected = peek.messages().to_vec();
        projected.push(result);
        // Answer-family inputs order prospective side entries AFTER
        // the native appends (chat-handler.ts:601).
        let entries = crate::side_chat::prospective_side_entries(app, &peek, &projected);
        projected.extend(entries);
        if let Some(deps) = crate::compaction::build_compaction_deps(app, chat_id, Some(projected))
        {
            app.ensure_compacted(deps, chat_id).await;
        }
    }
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
    if let Some(key) = &captured_key {
        let spec = resolve_model(app, Some(&record))?;
        let current = submission_policy_for_spec(app, &spec);
        if &current.policy_key() != key {
            return Err(AppError::Invalid(ERR_SUBMISSION_STALE.to_string()));
        }
    }
    let mut result = lh_agent::answer_tool_result(&call, &answer, &now_iso(), now_ms());
    stamp_id(&mut result);
    apply_answer_images(&mut result, &prepared_channels);
    record.messages_mut().push(result);
    record.touch(now_iso());
    save(app, &record)?;
    app.emit(AppEvent::Updated {
        chat_id: chat_id.to_string(),
    });
    // Sibling questions are answered without inference until the last one.
    let still_open = messages::unanswered_tool_calls(record.messages())
        .iter()
        .any(|c| {
            c.get("name")
                .and_then(Value::as_str)
                .is_some_and(lh_agent::is_question_tool)
        });
    if still_open {
        // parity: chat-handler.ts:572 — the parallel-question gate
        // emits `record-changed` post-save when a sibling question
        // defers the wake (the last answer spawns the turn instead).
        app.emit(AppEvent::RecordChanged {
            chat_id: chat_id.to_string(),
        });
        return Ok(());
    }
    claim(app, chat_id)?;
    if let Err(e) = resolve_model(app, Some(&record)) {
        release(app, chat_id, None);
        return Err(e);
    }
    spawn_turn(
        app.clone(),
        chat_id.to_string(),
        TurnInput::Continue { retry: false },
    );
    Ok(())
}

// ─── plugin question answer / dismissal (P2b) ─────────────────────────────
// parity: learnharness/src/server/plugin-questions.ts
// (`preparePluginQuestionSubmission` :78-157, `preparePluginQuestionDismissal`
// :189-200, `nativeResult` :35-41, cancellation texts :166-172) — the
// TS `plugin-question-answer` / `dismiss-plugin-question` input events.
// Rust binds by toolCallId (the direct-API precedent of
// `answer_question`); the occurrence-exact input parse belongs to the
// future lh-http input parser. Image channels are not carried yet.

const ERR_PLUGIN_QUESTION_STALE: &str =
    "This question is no longer pending. Sync the saved session before trying again.";
const ERR_PLUGIN_QUESTION_CHANGED: &str =
    "This question changed. Sync the saved session before trying again.";

/// The raw saved annotation for one occurrence (`lhQuestions[index]`
/// on its assistant message), for schema reads and the
/// saved-contract equality check (`JSON.stringify(pending)` compare,
/// plugin-questions.ts:148).
fn raw_plugin_annotation(
    record: &ChatRecord,
    occurrence: &lh_core::plugin_questions::PluginQuestionOccurrence,
) -> Option<Value> {
    record.messages().iter().find_map(|m| {
        if messages::id(m) != Some(&occurrence.message_id) {
            return None;
        }
        m.pointer(&format!("/lhQuestions/{}", occurrence.content_index))
            .cloned()
    })
}

fn plugin_occurrence_value(
    occurrence: &lh_core::plugin_questions::PluginQuestionOccurrence,
) -> Value {
    json!({
        "messageId": occurrence.message_id,
        "contentIndex": occurrence.content_index,
        "toolCallId": occurrence.tool_call_id,
        "toolName": occurrence.tool_name,
    })
}

/// TS `nativeResult` (plugin-questions.ts:35-41): the toolResult
/// carrying the plugin answer/cancellation envelope, with the
/// occurrence stamped (the model-facing `lhQuestionOccurrence` is
/// stripped by toLlmMessages).
fn plugin_native_result(
    occurrence: &lh_core::plugin_questions::PluginQuestionOccurrence,
    details: Value,
    text: String,
) -> Value {
    let mut m = serde_json::Map::new();
    m.insert("id".into(), json!(new_id("msg")));
    m.insert("role".into(), json!("toolResult"));
    m.insert("toolCallId".into(), json!(occurrence.tool_call_id));
    m.insert("toolName".into(), json!(occurrence.tool_name));
    m.insert(
        "lhQuestionOccurrence".into(),
        plugin_occurrence_value(occurrence),
    );
    m.insert("details".into(), details);
    m.insert("content".into(), native_answer_content(&text, None));
    m.insert("isError".into(), json!(false));
    m.insert("timestamp".into(), json!(now_ms()));
    Value::Object(m)
}

/// TS `cancellation` (plugin-questions.ts:166-172).
fn plugin_cancellation_result(
    occurrence: &lh_core::plugin_questions::PluginQuestionOccurrence,
    question_id: Option<&str>,
    reason: &str,
) -> Value {
    let mut details = serde_json::Map::new();
    details.insert("kind".into(), json!("plugin-question-cancelled"));
    if let Some(question_id) = question_id {
        details.insert("questionId".into(), json!(question_id));
    }
    details.insert("occurrence".into(), plugin_occurrence_value(occurrence));
    details.insert("reason".into(), json!(reason));
    let text = match reason {
        "dismissed" => "The learner dismissed this question without submitting an answer.",
        "incompatible" => {
            "The host cancelled this question because its plugin explicitly declared the saved contract incompatible."
        }
        _ => "The host cancelled this question because its saved host protocol is unreadable.",
    };
    plugin_native_result(occurrence, Value::Object(details), text.to_string())
}

/// Answer the pending synthesized question: validate the answer
/// against the saved answer schema (+ the live `validateAnswer`
/// refinement when the snapshot froze one in), run `gradeAnswer`
/// when the pose froze grading in (protocol v2), then append the
/// `plugin-question` answer record write-ahead and continue the
/// turn unless a sibling question stays open. Placement of
/// compaction gates: the TS gate projection for this input counts
/// saved history + raw side cargo only (chat-handler.ts:415-429);
/// this direct-API path (like the native answer sibling path) runs
/// the grading under the chat lock and skips the gate projection —
/// suggested deviation, see the batch report.
pub(crate) async fn answer_plugin_question(
    app: &App,
    chat_id: &str,
    tool_call_id: &str,
    answer: Value,
    thinking: Option<String>,
    reading_thinking: Option<String>,
) -> Result<(), AppError> {
    // parity: chat-handler.ts:237 + :260-261 — reconcile first (it
    // self-guards the running turn), then the running refusal.
    reconcile_plugin_question_compatibility(app, chat_id).await;
    if app.is_running(chat_id) {
        return Err(AppError::Busy);
    }
    let host = app.plugin_host();
    let peek = app.load_chat(chat_id)?;
    let call = messages::plugin_question_calls_of(peek.messages())
        .into_iter()
        .find(|c| {
            c.occurrence.tool_call_id == tool_call_id
                && c.status == messages::PluginQuestionCallStatus::Answerable
        })
        .ok_or_else(|| AppError::Invalid(ERR_PLUGIN_QUESTION_STALE.to_string()))?;
    let snapshot = call
        .snapshot
        .clone()
        .expect("answerable carries a snapshot");
    let occurrence = call.occurrence.clone();
    let saved_annotation = raw_plugin_annotation(&peek, &occurrence)
        .ok_or_else(|| AppError::Invalid(ERR_PLUGIN_QUESTION_STALE.to_string()))?;

    // Resolution + authority (plugin-questions.ts:81-91): anything
    // less than the exact live registration refuses as unavailable.
    let (def, generation, token) = match host.resolve_question_type(
        &snapshot.plugin_id,
        &snapshot.type_id,
        snapshot.contract_version,
    ) {
        crate::plugin_host::QuestionResolution::Available {
            def,
            generation,
            token,
        } => (def, generation, token),
        _ => return Err(AppError::Invalid("Question unavailable".to_string())),
    };
    let requires_grading = snapshot.protocol_version == 2 && snapshot.requires_grading;
    if requires_grading && def.grade_answer.is_none() {
        return Err(AppError::Invalid("Question unavailable".to_string()));
    }
    let require_authority = |host: &crate::plugin_host::PluginHost| {
        host.question_registration_current(
            &snapshot.plugin_id,
            &snapshot.type_id,
            token,
            generation,
        )
    };
    if !require_authority(&host) {
        return Err(AppError::Invalid("Question unavailable".to_string()));
    }

    // Thinking applicability (plugin-questions.ts:92-103).
    let reading_applicable = snapshot.variant == "teach"
        && snapshot.input.get("type").and_then(Value::as_str) == Some("check");
    if thinking.is_some() && !snapshot.show_thinking {
        return Err(AppError::Invalid(
            "Thinking is not applicable to this question".to_string(),
        ));
    }
    if reading_thinking.is_some() && !reading_applicable {
        return Err(AppError::Invalid(
            "Reading thinking is not applicable to this question".to_string(),
        ));
    }

    // Answer validation (plugin-questions.ts:104-105 +
    // validatePluginQuestionAnswer, core/plugin-questions.ts:409-420).
    let mut problems: Vec<String> = Vec::new();
    let answer_schema = saved_annotation.get("answerSchema").cloned();
    let schema_ok = match &answer_schema {
        // The saved schema was prepared at pose time; validate
        // against it verbatim.
        Some(schema) => lh_core::plugin_questions::validate_against_schema(schema, &answer).is_ok(),
        None => false,
    };
    if !schema_ok {
        problems.push("Answer does not satisfy the saved answer contract.".to_string());
    } else if snapshot.requires_answer_refinement {
        match &def.validate_answer {
            None => problems.push(
                "The required question validation implementation is unavailable.".to_string(),
            ),
            Some(hook) => {
                let context = json!({
                    "chatId": chat_id,
                    "questionId": snapshot.question_id,
                    "variant": snapshot.variant,
                    "contractVersion": snapshot.contract_version,
                    "input": snapshot.input,
                    "answer": answer,
                });
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hook(&context))) {
                    Ok(Ok(())) => {}
                    Ok(Err(problem)) => problems.push(problem),
                    Err(_) => problems.push("Plugin question validation failed.".to_string()),
                }
            }
        }
    }
    if !problems.is_empty() {
        return Err(AppError::Invalid(problems.join("\n")));
    }
    if !require_authority(&host) {
        return Err(AppError::Invalid("Question unavailable".to_string()));
    }

    // Grading (plugin-questions.ts:122-144): runs to completion
    // under the reply's ownership; a grader throw records
    // `{error}` (the message, or the generic text for non-Error
    // throws — Rust hooks fail only with String messages). The TS
    // context carries the combined AbortSignal; the Rust hook
    // receives the JSON context without it (P2a hook shape).
    let grading: Option<Value> = if requires_grading {
        let hook = def.grade_answer.clone().expect("checked above");
        let context = json!({
            "chatId": chat_id,
            "questionId": snapshot.question_id,
            "variant": snapshot.variant,
            "contractVersion": snapshot.contract_version,
            "input": snapshot.input,
            "answer": answer,
        });
        let outcome = hook(&context).await;
        if !require_authority(&host) {
            return Err(AppError::Invalid("Question unavailable".to_string()));
        }
        Some(match outcome {
            Ok(result) => json!({ "result": result }),
            Err(error) => json!({ "error": error }),
        })
    } else {
        None
    };

    // finish (plugin-questions.ts:145-155): re-verify the pending
    // snapshot is byte-identical under the lock, then append.
    let lock = app.chat_lock(chat_id);
    let _g = lock.lock().await;
    if app.is_running(chat_id) {
        return Err(AppError::Busy);
    }
    let mut record = app.load_chat(chat_id)?;
    let current = messages::plugin_question_calls_of(record.messages())
        .into_iter()
        .find(|c| {
            c.occurrence.tool_call_id == tool_call_id
                && c.status == messages::PluginQuestionCallStatus::Answerable
        })
        .ok_or_else(|| AppError::Invalid(ERR_PLUGIN_QUESTION_STALE.to_string()))?;
    let current_annotation = raw_plugin_annotation(&record, &current.occurrence)
        .ok_or_else(|| AppError::Invalid(ERR_PLUGIN_QUESTION_STALE.to_string()))?;
    if current_annotation != saved_annotation {
        return Err(AppError::Invalid(ERR_PLUGIN_QUESTION_CHANGED.to_string()));
    }
    if !require_authority(&host) {
        return Err(AppError::Invalid("Question unavailable".to_string()));
    }
    // Accepted envelope (plugin-questions.ts:107-117), key order as TS.
    let mut envelope = serde_json::Map::new();
    envelope.insert("kind".into(), json!("plugin-question"));
    envelope.insert("questionId".into(), json!(snapshot.question_id));
    envelope.insert("pluginId".into(), json!(snapshot.plugin_id));
    envelope.insert("typeId".into(), json!(snapshot.type_id));
    envelope.insert("contractVersion".into(), json!(snapshot.contract_version));
    envelope.insert("answer".into(), answer);
    if snapshot.show_thinking {
        envelope.insert("thinking".into(), json!(thinking.unwrap_or_default()));
    }
    if reading_applicable {
        envelope.insert(
            "readingThinking".into(),
            json!(reading_thinking.unwrap_or_default()),
        );
    }
    if let Some(grading) = grading {
        envelope.insert("grading".into(), grading);
    }
    envelope.insert("answeredAt".into(), json!(now_iso()));
    let envelope = Value::Object(envelope);
    let text = envelope.to_string();
    let result = plugin_native_result(&occurrence, envelope, text);
    record.messages_mut().push(result);
    record.touch(now_iso());
    save(app, &record)?;
    app.emit(AppEvent::Updated {
        chat_id: chat_id.to_string(),
    });
    // Parallel-question gate (chat-handler.ts:565-574): siblings
    // defer the wake.
    if crate::side_chat::has_unresolved_question(record.messages()) {
        // parity: chat-handler.ts:572 — `record-changed` post-save
        // on the deferred-wake path.
        app.emit(AppEvent::RecordChanged {
            chat_id: chat_id.to_string(),
        });
        return Ok(());
    }
    claim(app, chat_id)?;
    if let Err(e) = resolve_model(app, Some(&record)) {
        release(app, chat_id, None);
        return Err(e);
    }
    spawn_turn(
        app.clone(),
        chat_id.to_string(),
        TurnInput::Continue { retry: false },
    );
    Ok(())
}

/// Dismiss the pending synthesized question (TS
/// `preparePluginQuestionDismissal`, plugin-questions.ts:189-200):
/// a posed question or an unreadable one with a recoverable identity
/// cancels with reason `dismissed`; the turn continues unless a
/// sibling stays open.
pub(crate) async fn dismiss_plugin_question(
    app: &App,
    chat_id: &str,
    tool_call_id: &str,
) -> Result<(), AppError> {
    // parity: app/api/chats/[id]/dismiss/route.ts:28 — reconcile
    // before the dismissal target is evaluated.
    reconcile_plugin_question_compatibility(app, chat_id).await;
    let find_target = |messages: &[Value]| -> Option<(
        lh_core::plugin_questions::PluginQuestionOccurrence,
        Option<String>,
    )> {
        let calls = messages::plugin_question_calls_of(messages);
        for c in &calls {
            if c.occurrence.tool_call_id != tool_call_id {
                continue;
            }
            match c.status {
                messages::PluginQuestionCallStatus::Answerable => {
                    let question_id = c.snapshot.as_ref().map(|s| s.question_id.clone());
                    return Some((c.occurrence.clone(), question_id));
                }
                messages::PluginQuestionCallStatus::Unreadable => {
                    let question_id = match &c.annotation {
                        lh_core::plugin_questions::PluginQuestionAnnotationRead::Unreadable {
                            identity,
                        } => identity.as_ref().map(|i| i.question_id.clone()),
                        _ => None,
                    };
                    return Some((c.occurrence.clone(), question_id));
                }
                _ => return None,
            }
        }
        None
    };
    {
        let peek = app.load_chat(chat_id)?;
        find_target(peek.messages())
            .ok_or_else(|| AppError::Invalid(ERR_PLUGIN_QUESTION_STALE.to_string()))?;
    }
    let lock = app.chat_lock(chat_id);
    let _g = lock.lock().await;
    if app.is_running(chat_id) {
        return Err(AppError::Busy);
    }
    let mut record = app.load_chat(chat_id)?;
    let (occurrence, question_id) = find_target(record.messages())
        .ok_or_else(|| AppError::Invalid(ERR_PLUGIN_QUESTION_STALE.to_string()))?;
    let result = plugin_cancellation_result(&occurrence, question_id.as_deref(), "dismissed");
    record.messages_mut().push(result);
    record.touch(now_iso());
    save(app, &record)?;
    app.emit(AppEvent::Updated {
        chat_id: chat_id.to_string(),
    });
    if crate::side_chat::has_unresolved_question(record.messages()) {
        // parity: chat-handler.ts:565-574 parallel-question gate —
        // `record-changed` post-save when a sibling defers the wake
        // (direct-API dismissal door; the route door is app_h5c).
        app.emit(AppEvent::RecordChanged {
            chat_id: chat_id.to_string(),
        });
        return Ok(());
    }
    claim(app, chat_id)?;
    if let Err(e) = resolve_model(app, Some(&record)) {
        release(app, chat_id, None);
        return Err(e);
    }
    spawn_turn(
        app.clone(),
        chat_id.to_string(),
        TurnInput::Continue { retry: false },
    );
    Ok(())
}

// ─── reconcile (REC) ────────────────────────────────────────────────────────
// parity: learnharness/src/server/plugin-questions.ts:217-241
// (`pluginQuestionCompatibilityAppends` +
// `reconcilePluginQuestionCompatibility`) — spec 03 §3.3. TS callers:
// `handleChatInput` entry (chat-handler.ts:237, every learner input),
// the chat-record GET (app/api/chats/[id]/route.ts:12) and the dismiss
// route (app/api/chats/[id]/dismiss/route.ts:28). Rust wires the
// learner-input doors in this module (send/answer/retry heads below);
// the GET/dismiss route doors ride the lh-http adapter via the pub
// `App::reconcile_plugin_question_compatibility` wrapper below. Laws
// mirrored: running-turn checked on entry and
// again after the gate (:229, :234), the pending/unreadable entry
// gate (:231), host failure keeps the saved question pending (:233 —
// no Rust analogue: the in-process host resolves a missing package
// as Unavailable, which also keeps it pending; only the
// unreadable-quiet append proceeds without a live host), re-read
// before planning (:235), write only when the plan is non-empty
// (:238), and `record-changed` emitted only post-write (:239-240 —
// AppEvent::RecordChanged per the EVENTS wave). No chat lock, as TS:
// the running check plus the gate re-read are the guard, and every
// caller here reconciles before taking the lock.
pub(crate) async fn reconcile_plugin_question_compatibility(app: &App, chat_id: &str) {
    if app.is_running(chat_id) {
        return;
    }
    let initial = match app.load_chat(chat_id) {
        Ok(record) => record,
        Err(_) => return,
    };
    if !lh_core::plugin_questions::plugin_question_compatibility_pending(initial.messages()) {
        return;
    }
    if app.is_running(chat_id) {
        return;
    }
    let mut record = match app.load_chat(chat_id) {
        Ok(record) => record,
        Err(_) => return,
    };
    let host = app.plugin_host();
    let plan = lh_core::plugin_questions::plugin_question_compatibility_appends(
        record.messages(),
        |plugin_id, type_id, version| {
            match host.resolve_question_type(plugin_id, type_id, version) {
                crate::plugin_host::QuestionResolution::Incompatible => {
                    lh_core::plugin_questions::PluginQuestionTypeStatus::Incompatible
                }
                crate::plugin_host::QuestionResolution::Available { .. } => {
                    lh_core::plugin_questions::PluginQuestionTypeStatus::Available
                }
                crate::plugin_host::QuestionResolution::Unavailable => {
                    lh_core::plugin_questions::PluginQuestionTypeStatus::Unavailable
                }
            }
        },
    );
    if plan.is_empty() {
        return;
    }
    for append in &plan {
        let result = plugin_cancellation_result(
            &append.occurrence,
            append.question_id.as_deref(),
            append.reason,
        );
        record.messages_mut().push(result);
    }
    record.touch(now_iso());
    // TS `saveMessages` throws on a vanished chat; at these door heads
    // each caller's own load surfaces a store failure, so a failed
    // reconcile write applies (and emits) nothing.
    if save(app, &record).is_ok() {
        app.emit(AppEvent::RecordChanged {
            chat_id: chat_id.to_string(),
        });
    }
}

impl App {
    /// Route-door surface for [`reconcile_plugin_question_compatibility`]:
    /// TS `reconcilePluginQuestionCompatibility(stores.chatStore, id)` at
    /// the GET chat route (`app/api/chats/[id]/route.ts:12`, skipped for
    /// `?view=stats`) and the dismiss route
    /// (`app/api/chats/[id]/dismiss/route.ts:28`). No-ops on a missing or
    /// running chat by the fn's own guard law.
    pub async fn reconcile_plugin_question_compatibility(&self, chat_id: &str) {
        reconcile_plugin_question_compatibility(self, chat_id).await;
    }
}

pub(crate) async fn retry(app: &App, chat_id: &str) -> Result<(), AppError> {
    // parity: chat-handler.ts:237 — reconcile before input evaluation.
    reconcile_plugin_question_compatibility(app, chat_id).await;
    // Admission prelude (TS steps 5-8): peek-load → model refusal →
    // COMPACTION GATE before claim. Projection: saved minus the
    // failed error tail — the same walk `run_turn` applies to the
    // model context (trailing `stopReason==="error"` assistants pop;
    // they stay on disk either way).
    let peek = app.load_chat(chat_id)?;
    assert_plugin_question_input_allowed(&peek)?;
    resolve_model(app, Some(&peek))?;
    let before_compaction = peek.messages().to_vec();
    let mut projected = peek.messages().to_vec();
    while projected.last().is_some_and(|m| {
        messages::role(m) == "assistant"
            && m.get("stopReason").and_then(Value::as_str) == Some("error")
    }) {
        projected.pop();
    }
    // Prospective side entries ride the gate projection over the
    // retry-filtered history (chat-handler.ts:436-438).
    let side_entries = crate::side_chat::prospective_side_entries(app, &peek, &projected);
    projected.extend(side_entries);
    if let Some(deps) = crate::compaction::build_compaction_deps(app, chat_id, Some(projected)) {
        app.ensure_compacted(deps, chat_id).await;
    }
    // Revalidation (TS steps 5/12): ordinary `retryDrops` recomputed
    // on post-gate truth — unless this is a local side-budget failure
    // crossing ONLY compaction this gate just performed
    // (`sideBudgetRetryDrops`, side-context-budget.ts:33-41).
    {
        let current = app.load_chat(chat_id)?;
        if crate::side_chat::side_budget_retry_drops(&before_compaction, current.messages())
            .is_none()
        {
            if let Err(message) = crate::side_chat::retry_drops(current.messages()) {
                return Err(AppError::Invalid(message));
            }
        }
    }
    let lock = app.chat_lock(chat_id);
    let _g = lock.lock().await;
    claim(app, chat_id)?;
    let record = app.load_chat(chat_id)?;
    if let Err(e) = resolve_model(app, Some(&record)) {
        release(app, chat_id, None);
        return Err(e);
    }
    spawn_turn(
        app.clone(),
        chat_id.to_string(),
        TurnInput::Continue { retry: true },
    );
    Ok(())
}

// ─── liveness ─────────────────────────────────────────────────────────────

fn claim(app: &App, chat_id: &str) -> Result<(), AppError> {
    let mut rt = app.inner.runtime.lock().unwrap();
    let state = rt.entry(chat_id.to_string()).or_insert(ChatRuntime {
        running: false,
        streaming: None,
        error: None,
        run_id: None,
        turn_log: None,
        started_seq: 0,
    });
    if state.running {
        return Err(AppError::Busy);
    }
    state.running = true;
    state.error = None;
    state.streaming = None;
    state.run_id = Some(new_id("run"));
    // Register the turn log at claim (TS `registerTurn` right after
    // the 409 guard, turn-runs.ts:65-67): views attach from here.
    state.turn_log = Some(crate::turnlog::TurnLog::new());
    state.started_seq = state.started_seq.wrapping_add(1);
    Ok(())
}

fn release(app: &App, chat_id: &str, error: Option<String>) {
    let log = {
        let mut rt = app.inner.runtime.lock().unwrap();
        let mut taken = None;
        if let Some(s) = rt.get_mut(chat_id) {
            s.running = false;
            s.streaming = None;
            s.run_id = None;
            s.error = error;
            // Unregister (TS `unregisterTurn` last, turn-runs.ts:71-74):
            // every release site runs only after the settlement
            // persist (or a pre-spawn admission refusal with no run).
            taken = s.turn_log.take();
        }
        taken
    };
    // Close after unregistering: pending flushes, then subscribers
    // drain and see [DONE] (TS closeAll, ui-stream.ts:216-223).
    if let Some(log) = log {
        log.close();
    }
}

fn save(app: &App, record: &ChatRecord) -> Result<(), AppError> {
    app.inner
        .chats
        .save(record)
        .map_err(|e| AppError::Store(e.to_string()))
}

fn stamp_id(m: &mut Value) {
    if let Some(o) = m.as_object_mut() {
        if !o.contains_key("id") {
            o.insert("id".into(), json!(new_id("msg")));
        }
    }
}

/// The frozen snapshot payload at emission time. TS `snapshot`
/// (`src/core/plan-blocks.ts:37-50`): statuses derive from the
/// transcript (`derivePlanStatusesLh` over quiz/explain CALLS) and
/// never re-derive at render; `kind` is always `"full"`.
fn plan_block_snapshot(tree: &lh_core::plan::PlanTree, transcript: &[Value]) -> Value {
    let statuses = lh_core::plan::derive_plan_statuses_lh(tree, transcript);
    json!({
        "kind": "full",
        "at": now_iso(),
        "current": statuses.current,
        "nodes": tree.nodes.iter().map(|n| json!({
            "id": n.id,
            "title": n.title,
            "status": lh_core::plan::derived_node_status(&statuses, &n.id).as_str(),
        })).collect::<Vec<_>>(),
        "edges": tree.edges.iter().map(|e| json!({"from": e.from, "to": e.to})).collect::<Vec<_>>(),
    })
}

/// ONE plan-block marker per turn, for the turn's LAST successful
/// `plan_init` call not already emitted in the record. TS
/// `planBlocksFor` (`src/core/plan-blocks.ts:75-95`) + the marker
/// builder `newPlanBlockMessage` (`src/core/native-messages.ts:
/// 286-299`): role `custom`, `customType: "plan-block"`, empty
/// content, `display: true`, details `{planCallId, block}`. The
/// derivation transcript is the pre-turn record plus this turn's
/// stamped messages (TS `turn-service.ts:83-87`).
fn plan_blocks_for(
    record: &[Value],
    new_messages: &[Value],
    tree: Option<&lh_core::plan::PlanTree>,
) -> Vec<Value> {
    let Some(tree) = tree.filter(|t| !t.nodes.is_empty()) else {
        return vec![];
    };
    // Idempotency set: planCallIds the record already carries a
    // marker for (TS `emittedPlanBlockCalls`, plan-blocks.ts:54-64).
    let emitted: HashSet<&str> = record
        .iter()
        .filter(|m| {
            messages::role(m) == "custom"
                && m.get("customType").and_then(Value::as_str) == Some("plan-block")
        })
        .filter_map(|m| m.pointer("/details/planCallId").and_then(Value::as_str))
        .collect();
    let mut last: Option<String> = None;
    for m in new_messages {
        if messages::role(m) != "toolResult" {
            continue;
        }
        if m.get("toolName").and_then(Value::as_str) != Some("plan_init") {
            continue;
        }
        if m.pointer("/details/ok") != Some(&Value::Bool(true)) {
            continue;
        }
        let Some(call_id) = m.get("toolCallId").and_then(Value::as_str) else {
            continue;
        };
        if emitted.contains(call_id) {
            continue;
        }
        last = Some(call_id.to_string());
    }
    let Some(plan_call_id) = last else {
        return vec![];
    };
    let transcript: Vec<Value> = record
        .iter()
        .cloned()
        .chain(new_messages.iter().cloned())
        .collect();
    vec![json!({
        "id": new_id("msg"),
        "role": "custom",
        "customType": "plan-block",
        "content": "",
        "display": true,
        "details": {
            "planCallId": plan_call_id,
            "block": plan_block_snapshot(tree, &transcript),
        },
        "timestamp": now_ms(),
    })]
}

/// TS `assertPluginQuestionInputAllowed` (`input-events.ts:186-192`):
/// every non-plugin-answer/dismiss input refuses while a plugin
/// question is answerable or unreadable-pending. Native inputs (text,
/// native answer, retry) route here at their peek phase.
fn assert_plugin_question_input_allowed(record: &ChatRecord) -> Result<(), AppError> {
    let blocked = messages::plugin_question_calls_of(record.messages())
        .iter()
        .any(|c| {
            matches!(
                c.status,
                messages::PluginQuestionCallStatus::Answerable
                    | messages::PluginQuestionCallStatus::Unreadable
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

fn dismiss_open_questions(record: &mut ChatRecord) {
    let open: Vec<Value> = messages::unanswered_tool_calls(record.messages())
        .into_iter()
        .filter(|c| {
            c.get("name")
                .and_then(Value::as_str)
                .is_some_and(lh_agent::is_question_tool)
        })
        .collect();
    for call in open {
        let mut r = lh_agent::answer_tool_result(
            &call,
            &QuestionAnswer {
                dismissed: true,
                ..Default::default()
            },
            &now_iso(),
            now_ms(),
        );
        stamp_id(&mut r);
        record.messages_mut().push(r);
    }
}

// ─── submission image admission ───────────────────────────────────────────
// parity: learnharness/src/server/submission-images.ts:20-55
// (`prepareSubmissionImages`), spec 03 §1.3 step 10. Every refusal is
// an `AppError::Invalid` carrying the TS `ChatInputError` message
// verbatim (Rust's 400 analogue) and appends nothing — the caller's
// input is kept exactly as TS keeps it.

const ERR_MODEL_NO_IMAGES: &str =
    "The selected model does not support images. Your input has been kept.";
const ERR_IMAGE_BYTES_MISMATCH: &str = "Submitted image bytes do not match their declared format";
const ERR_IMAGE_PREPARE: &str = "Could not prepare the submitted image. Your input has been kept.";
/// TS step-12 stale seam (`submission-stale`, spec 03 §1.3): the
/// captured policy no longer matches the resolved model at append time.
const ERR_SUBMISSION_STALE: &str =
    "The submission target or selected model changed. Your input has been kept.";

const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

/// The admission policy for one resolved conversation spec. TS captures
/// it from the dispatched engine (`submissionImagePolicyKey`,
/// submission-images.ts:12-16); Rust reads the same fields from the
/// startup catalog cache (`PriceCatalog::model_info`, the retained
/// `ModelInfo` map) keyed `provider:id`.
///
/// Supports-image derivation mirrors the engine sidecar-side resolves:
/// - faux: pi-ai's faux model input is `["text", "image"]` by default.
/// - custom endpoint: owners authorize image attempts independently of
///   discovery metadata (TS `permitImages`, agent/models.ts:223-226).
/// - catalog hit: `input` contains `"image"`, resize envelope from
///   `inputLimits.images.resize`.
/// - catalog miss (non-faux/non-custom): fail open with TS resize
///   defaults. DEVIATION (to log): TS resolves the engine synchronously
///   from the live Pi catalog and would 503 an unknown model before
///   image prep; the Rust catalog is an async startup fetch, so a miss
///   here usually means "not landed yet", not "unknown model". The
///   provider still rejects genuinely unsupported image content at run
///   time, and the input is already persisted (kept) either way.
fn submission_policy_for_spec(app: &App, spec: &ModelSpec) -> SubmissionImagePolicy {
    let key = format!("{}:{}", spec.provider, spec.id);
    let info = app.price_catalog().model_info(&key).cloned();
    submission_policy_from(spec, info.as_ref())
}

fn submission_policy_from(spec: &ModelSpec, info: Option<&ModelInfo>) -> SubmissionImagePolicy {
    let resize = info
        .and_then(|m| m.input_limits.as_ref())
        .and_then(|l| l.images.as_ref())
        .and_then(|i| i.resize.as_ref());
    let supports_image =
        if spec.provider == "faux" || spec.provider == "custom" || spec.custom_provider.is_some() {
            true
        } else {
            match info {
                Some(m) => m.input.iter().any(|i| i == "image"),
                None => true,
            }
        };
    SubmissionImagePolicy {
        provider: spec.provider.clone(),
        id: spec.id.clone(),
        supports_image,
        max_width: resize.and_then(|r| r.max_width),
        max_height: resize.and_then(|r| r.max_height),
        max_bytes: resize.and_then(|r| r.max_bytes),
        jpeg_quality: resize.and_then(|r| r.jpeg_quality),
    }
}

/// TS `prepareSubmissionImages` (submission-images.ts:20-55), sync form
/// (lh-media's process envelope is synchronous): structural validation
/// → model-image support → byte capture with declared-format sniff →
/// process to the model envelope. Processor hints are dropped (TS:
/// only normalized image blocks become accepted content, :47-49).
pub(crate) fn prepare_submission_images(
    images: &[ImageContent],
    policy: &SubmissionImagePolicy,
) -> Result<Vec<ImageContent>, AppError> {
    if images.is_empty() {
        return Ok(Vec::new());
    }
    // Structural law first (TS validates before the support check):
    // typed Rust values re-run the plugin-submissions validation so a
    // hand-built block cannot bypass it.
    let mut validated: Vec<ImageContent> = Vec::with_capacity(images.len());
    for image in images {
        validated
            .push(validate_submission_image(&image.to_value()).map_err(|e| AppError::Invalid(e))?);
    }
    if !policy.supports_image {
        return Err(AppError::Invalid(ERR_MODEL_NO_IMAGES.to_string()));
    }
    // Capture bytes + sniff before processing (TS :32-41). The file-tool
    // sniffer excludes animated PNG; submission PNGs may still decode,
    // so a bare PNG signature is accepted as png when sniffing declines
    // (:37 — the APNG exception).
    let mut captured: Vec<(Vec<u8>, String)> = Vec::with_capacity(validated.len());
    for image in &validated {
        let bytes = lh_media::b64_decode(&image.data);
        let detected = bytes.as_deref().and_then(|b| {
            lh_media::sniff_mime(b).map(str::to_string).or_else(|| {
                b.starts_with(&PNG_SIGNATURE)
                    .then(|| "image/png".to_string())
            })
        });
        let mismatch = match (&bytes, &detected) {
            (Some(b), Some(d)) => {
                b.is_empty() || lh_media::b64_encode(b) != image.data || d != &image.mime_type
            }
            _ => true,
        };
        if mismatch {
            return Err(AppError::Invalid(ERR_IMAGE_BYTES_MISMATCH.to_string()));
        }
        captured.push((bytes.expect("checked above"), image.mime_type.clone()));
    }
    let envelope = lh_media::ResizeEnvelope {
        max_width: policy.effective_max_width(),
        max_height: policy.effective_max_height(),
        max_bytes_base64: usize::try_from(policy.effective_max_bytes_base64())
            .unwrap_or(usize::MAX),
        jpeg_quality: policy.effective_jpeg_quality(),
    };
    let mut prepared: Vec<ImageContent> = Vec::with_capacity(captured.len());
    for (bytes, mime_type) in &captured {
        match lh_media::process_image(bytes, mime_type, &envelope) {
            lh_media::ProcessedImage::Processed { mime, bytes, .. } => {
                prepared.push(ImageContent::new(lh_media::b64_encode(&bytes), mime));
            }
            lh_media::ProcessedImage::Omitted { .. } => {
                return Err(AppError::Invalid(ERR_IMAGE_PREPARE.to_string()));
            }
        }
    }
    Ok(prepared)
}

/// TS `prepareSubmissionImageChannels` (submission-images.ts:65-81):
/// every channel is prepared (any refusal aborts all — nothing is
/// appended by the caller on error).
pub(crate) fn prepare_submission_image_channels(
    channels: &SubmissionImageChannels,
    policy: &SubmissionImagePolicy,
) -> Result<SubmissionImageChannels, AppError> {
    Ok(SubmissionImageChannels {
        answer: prepare_submission_images(&channels.answer, policy)?,
        thinking: prepare_submission_images(&channels.thinking, policy)?,
        reading_thinking: prepare_submission_images(&channels.reading_thinking, policy)?,
    })
}

/// Shape one answer toolResult with its prepared image channels:
/// `content` becomes `nativeAnswerContent` (compact text first, then
/// labelled channel blocks) and `details.images` carries the non-empty
/// prepared channels (TS `newAnswerResult`, native-messages.ts:260-263
/// over the prepared input).
fn apply_answer_images(result: &mut Value, channels: &SubmissionImageChannels) {
    if channels.is_empty() {
        return;
    }
    let answer_text = result
        .pointer("/content/0/text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    result["content"] = native_answer_content(&answer_text, Some(channels));
    if let Some(details) = result.get_mut("details").and_then(Value::as_object_mut) {
        let mut obj = serde_json::Map::new();
        for (key, channel) in [
            ("answer", &channels.answer),
            ("thinking", &channels.thinking),
            ("readingThinking", &channels.reading_thinking),
        ] {
            if !channel.is_empty() {
                obj.insert(
                    key.to_string(),
                    Value::Array(channel.iter().map(ImageContent::to_value).collect()),
                );
            }
        }
        details.insert("images".to_string(), Value::Object(obj));
    }
}

// ─── model resolution ─────────────────────────────────────────────────────

/// Session override → Strong slot → refusal. Test seam: queued faux scripts.
/// `pub(crate)`: the compaction deps builder peeks through this same
/// path (front script cloned, never popped — only `next_model` spends
/// a faux script).
pub(crate) fn resolve_model(app: &App, record: Option<&ChatRecord>) -> Result<ModelSpec, AppError> {
    if let Some(q) = &app.inner.config.faux_scripts {
        let script = q.lock().unwrap().front().cloned().unwrap_or_default();
        return Ok(ModelSpec {
            provider: "faux".into(),
            id: "faux".into(),
            thinking_level: None,
            faux: Some(script),
            custom_provider: None,
        });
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
    let thinking = record
        .and_then(|r| r.thinking_override())
        .or_else(|| slot.and_then(|s| s.thinking_level));
    let mut spec = ModelSpec {
        provider,
        id,
        thinking_level: thinking,
        faux: None,
        custom_provider: None,
    };
    // Custom slot: attach the ready spec the sidecar syncs before resolving.
    // A custom slot whose provider is not ready (unusable, binding mismatch,
    // or no authorized key) refuses here as unconfigured — the admission
    // refusal TS surfaces for unconfigured slots — rather than sending a
    // run the sidecar can only fail with a catalog miss.
    // parity: learnharness/src/server/custom-provider.ts:40-50 sync readiness
    if spec.provider == "custom" {
        match custom_provider_spec(app) {
            Some(custom) => spec.custom_provider = Some(custom),
            None => return Err(AppError::ModelsNotConfigured),
        }
    }
    Ok(spec)
}

fn next_model(app: &App, record: &ChatRecord) -> Result<ModelSpec, AppError> {
    if let Some(q) = &app.inner.config.faux_scripts {
        let script = q.lock().unwrap().pop_front().unwrap_or_default();
        return Ok(ModelSpec {
            provider: "faux".into(),
            id: "faux".into(),
            thinking_level: None,
            faux: Some(script),
            custom_provider: None,
        });
    }
    resolve_model(app, Some(record))
}

// ─── custom provider wiring ───────────────────────────────────────────────
// TS: `installCustomProviderSource` sync (`server/custom-provider.ts:36-54`)
// over `customAuthState`/`customKeyAuthorized`
// (`server/custom-provider-auth.ts:18-33`). The host computes readiness from
// settings + the auth record + the real environment; the ready spec (without
// any key value) rides the model pin for the sidecar to sync.

/// Where the effective custom key comes from. TS `CustomAuthState.source`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CustomKeySource {
    Env,
    File,
    None,
}

/// TS `CustomAuthState` (`server/custom-provider-auth.ts:9-15`).
struct CustomAuthState {
    readable: bool,
    binding: Option<lh_core::custom_provider_auth::CustomAuthBinding>,
    key: Option<String>,
    source: CustomKeySource,
}

/// The real-environment custom key, honoring the fresh-user switch (TS:
/// `LH_IGNORE_ENV_KEYS !== "1" && record.realEnv.has(...)` — the live env read
/// is this process's snapshot: nothing mutates our own env).
fn custom_env_key() -> Option<String> {
    if std::env::var_os("LH_IGNORE_ENV_KEYS").is_some_and(|v| v == "1") {
        return None;
    }
    std::env::var(lh_store::auth_keys::CUSTOM_PROVIDER_ENV_VAR).ok()
}

/// TS `customAuthState(inspectKey, requiredConfig)`
/// (`server/custom-provider-auth.ts:18-30`): one atomic auth snapshot; the
/// key is resolved only for an explicit apiKey inspection whose required
/// config still matches the stored binding, so a keyless/mismatched config
/// never touches a credential.
fn custom_auth_state(
    app: &App,
    inspect_key: bool,
    required: Option<&lh_core::settings::CustomProviderSettings>,
) -> CustomAuthState {
    let (binding, file_key) = match app.inner.auth.read_custom_auth() {
        Ok(pair) => pair,
        Err(_) => {
            return CustomAuthState {
                readable: false,
                binding: None,
                key: None,
                source: CustomKeySource::None,
            }
        }
    };
    let mut state = CustomAuthState {
        readable: true,
        binding,
        key: None,
        source: CustomKeySource::None,
    };
    if !inspect_key
        || required.is_some_and(|cp| {
            !lh_core::custom_provider_auth::custom_binding_matches(Some(cp), state.binding.as_ref())
        })
    {
        return state;
    }
    let env_key = custom_env_key();
    state.source = if env_key.is_some() {
        CustomKeySource::Env
    } else if file_key.is_some() {
        CustomKeySource::File
    } else {
        CustomKeySource::None
    };
    state.key = (env_key.or(file_key))
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty());
    state
}

/// TS `customKeyAuthorized` (`server/custom-provider-auth.ts:31-33`): apiKey
/// mode, readable, binding matches, a key exists, and either it came from
/// the environment or the file key is bound to this very base URL.
fn custom_key_authorized(
    cp: &lh_core::settings::CustomProviderSettings,
    state: &CustomAuthState,
) -> bool {
    cp.auth_mode.as_deref() == Some("apiKey")
        && state.readable
        && lh_core::custom_provider_auth::custom_binding_matches(Some(cp), state.binding.as_ref())
        && state.key.is_some()
        && (state.source == CustomKeySource::Env
            || state
                .binding
                .as_ref()
                .and_then(|b| b.file_key_base_url.as_deref())
                == Some(cp.base_url.as_str()))
}

/// The ready custom spec, or `None` when the endpoint is not usable/
/// authorized (TS sync readiness, `custom-provider.ts:46`): usable base URL,
/// readable auth record, matching binding, and (keyless mode or an
/// authorized key). A ready-but-empty model list also yields `None` — the
/// sidecar installs nothing for it (its usable rule), so the outcome is the
/// same absent provider TS would list.
pub(crate) fn custom_provider_spec(app: &App) -> Option<CustomProviderSpec> {
    let settings = app.inner.settings.load().unwrap_or_default();
    let cp = settings.custom_provider()?;
    let inspect_key = cp.auth_mode.as_deref() == Some("apiKey");
    let auth = custom_auth_state(app, inspect_key, Some(&cp));
    let ready = lh_core::custom_provider_auth::custom_provider_usable(Some(&cp))
        && auth.readable
        && lh_core::custom_provider_auth::custom_binding_matches(Some(&cp), auth.binding.as_ref())
        && (cp.auth_mode.as_deref() == Some("keyless") || custom_key_authorized(&cp, &auth));
    if !ready || cp.models.is_empty() {
        return None;
    }
    Some(CustomProviderSpec {
        base_url: cp.base_url.clone(),
        models: cp
            .models
            .iter()
            .map(|m| CustomModelWire {
                id: m.id.clone(),
                image: m.image.then_some(true),
                reasoning: m.reasoning.then_some(true),
                context: m.context,
                max_tokens: m.max_tokens,
            })
            .collect(),
        overrides: cp
            .overrides
            .iter()
            .map(|(id, pin)| {
                (
                    id.clone(),
                    CustomOverrideWire {
                        reasoning: pin.reasoning,
                        context: pin.context,
                        max_tokens: pin.max_tokens,
                    },
                )
            })
            .collect(),
        api_key_env: lh_store::auth_keys::CUSTOM_PROVIDER_ENV_VAR.to_string(),
        keyless: cp.auth_mode.as_deref() == Some("keyless"),
    })
}

/// Attach the ready custom spec to a resolved pin whose provider is
/// `custom` (jobs share this with turns). A not-ready endpoint leaves the
/// spec absent; the sidecar then deletes its provider and the engine
/// resolution fails with the catalog-miss error, as in TS.
pub(crate) fn attach_custom(app: &App, spec: &mut ModelSpec) {
    if spec.provider == "custom" {
        spec.custom_provider = custom_provider_spec(app);
    }
}

/// The effective custom key for the sidecar's environment (TS fill-gap +
/// env precedence): the real env key wins unless `LH_IGNORE_ENV_KEYS=1`;
/// under the switch only the file key counts. Trimmed; empty = absent. The
/// spec installed sidecar-side is what authorizes use — this value is only
/// ever read when a ready apiKey spec is installed.
pub(crate) fn custom_effective_key(app: &App) -> Option<String> {
    if let Some(env_key) = custom_env_key() {
        // Env shadows the file even when it trims to nothing (TS `??`).
        let trimmed = env_key.trim().to_string();
        return (!trimmed.is_empty()).then_some(trimmed);
    }
    match app.inner.auth.read_custom_auth() {
        Ok((_, file_key)) => file_key
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty()),
        Err(_) => None,
    }
}

// ─── the run ──────────────────────────────────────────────────────────────

/// One successful synthesized-question pose this run: the descriptor
/// plus the accepted input and the minted question id. Settlement
/// stamps it onto the assistant message as the `lhQuestions`
/// annotation (TS `PluginQuestionLedger.decorate`, agent/
/// plugin-question-tools.ts:102-125, applied at settle via
/// ui-stream.ts:238).
struct PluginPose {
    question_id: String,
    input: Value,
}

/// TS `CONVERSATION_TOOL_NAMES` (`teacher-agent.ts:69-72`): the
/// reserved builtins = QUESTION_TOOLS (pending.ts:53-59) +
/// TOGGLEABLE_TOOLS (pending.ts:87) + probe_done/read/ls/find/grep/
/// plan_init/list_sessions/list_propositions/problem/conclude/
/// send_to_user. Actual static decls for the kind join these at
/// snapshot time (teacher-agent.ts:344).
const RESERVED_CONVERSATION_TOOL_NAMES: &[&str] = &[
    "quiz",
    "probe",
    "ask_user_question",
    "explain",
    "recall",
    "research",
    "demo",
    "visual",
    "pdf",
    "probe_done",
    "read",
    "ls",
    "find",
    "grep",
    "plan_init",
    "list_sessions",
    "list_propositions",
    "problem",
    "conclude",
    "send_to_user",
];

/// TS `questionResult` text (tool-execute.ts:227): the synthesized
/// question pose acknowledgment (details `{}`, terminate).
const PLUGIN_QUESTION_POSE_TEXT: &str =
    "Question posed — the turn ends here; the learner's graded answer arrives as this call's result.";
/// TS `problemResult` text (tool-execute.ts:245).
const PLUGIN_PROBLEM_POSE_TEXT: &str =
    "Problem posed — the turn ends here; the learner's thinking traces and answer commits arrive as labeled messages.";

/// TS `invalidInputResult` (tool-execute.ts:117-131): the shared
/// authoring-failure shape (mirrors lh-agent's private `invalid`).
fn plugin_invalid(name: &str, problems: Vec<String>) -> ToolResult {
    ToolResult::error(
        format!(
            "Invalid tool input for tool \"{name}\":\n{}",
            problems
                .iter()
                .map(|p| format!("- {p}"))
                .collect::<Vec<_>>()
                .join("\n")
        ),
        json!({"tool": name, "problems": problems}),
    )
}

struct TurnHandler {
    app: App,
    chat_id: String,
    kind: AgentKind,
    /// Generic plugin tools admitted for this run (snapshot-wrapped
    /// executors from the host).
    plugin_tools: HashMap<String, PluginToolContribution>,
    /// Synthesized question tools admitted for this run, by tool name.
    synth_questions: HashMap<String, SynthesizedQuestionTool>,
    /// Synthesized problem tools admitted for this run (practice).
    synth_problems: HashMap<String, SynthesizedProblemTool>,
    /// Tool name → (plugin_id, activation generation) snapshot tokens.
    generations: HashMap<String, (String, u64)>,
    /// Successful synthesized poses this run, by toolCallId.
    plugin_poses: Mutex<HashMap<String, PluginPose>>,
    /// Bound run model (TS `createReadTool(model)`, read.ts:119,135):
    /// the read-image intercept derives its submission policy (vision
    /// support + resize envelope) from this exact spec.
    model: ModelSpec,
    ctx: Mutex<ToolContext>,
    /// Tool call ids of questions posed in this run (their placeholders are dropped).
    posed: Mutex<Vec<String>>,
    /// Per-call usage collected from `message_end` events this run
    /// (TS `collectUsage`, chat-handler.ts:642-652).
    steps: Mutex<Vec<CallUsage>>,
    /// Whether a subscription cycle has dispatched at least one request
    /// this run (TS `requestCycle.dispatched`, cycle :57): set by a
    /// `commitStaged` callback or an admitted (`lhUsageAdmitted: true`)
    /// `message_end`. Gates the extraction trigger + settle kick for
    /// subscription runs only (chat-handler.ts:904,942).
    subscription_dispatched: Mutex<bool>,
    /// Side-delivery ledger for this run (TS `tentativeSideIds` /
    /// `admittedSideIds` / `pendingSideBudgetError`, chat-handler.ts:
    /// 344-347,691): entries returned by `context_updates` are
    /// tentative until a `validate_context` pass admits the prepared
    /// set; settlement persists only admitted ids.
    tentative_side: Mutex<HashSet<String>>,
    admitted_side: Mutex<HashSet<String>>,
    pending_side_budget_error: Mutex<bool>,
    /// Entries injected transiently before the first request (the
    /// TS `beforeCycle` steering analogue — see `run_turn`); the
    /// admitted subset is inserted at settlement in run order.
    initial_side_entries: Vec<Value>,
    /// Whether this run is a `retry` input (the fits law's CLI-window
    /// filtering keys on it, chat-handler.ts:398).
    retry: bool,
    /// The claim-registered turn log: `on_event` records here FIRST
    /// (TS `send`, ui-stream.ts:169-194), before view filtering.
    turn_log: Option<Arc<crate::turnlog::TurnLog>>,
}

impl TurnHandler {
    /// TS `requireActive` (plugin-host.ts:647,674,685): the plugin's
    /// currently loaded generation must still equal the snapshot's.
    /// Refusal is the exact 409-shaped text as an error tool result
    /// (TS throws `PluginHostError(409, ...)`; Pi surfaces the
    /// message as the tool error).
    fn require_plugin_active(&self, tool_name: &str) -> Option<ToolResult> {
        let (plugin_id, generation) = self.generations.get(tool_name)?;
        if self
            .app
            .plugin_host()
            .generation_current(plugin_id, *generation)
        {
            None
        } else {
            Some(ToolResult::error(
                format!("Plugin {plugin_id} is disabled or unavailable"),
                Value::Null,
            ))
        }
    }

    /// Synthesized question pose. TS: the ledger tool execute
    /// (`plugin-question-tools.ts:54-69`): requireActive → input
    /// contract + `validateQuestion` refinement → teach nodeId law →
    /// record the pose → acknowledgment (`questionResult` with
    /// details `{}`). The snapshot annotation itself is stamped at
    /// settlement (`decorate`, :102-125).
    async fn execute_question_pose(&self, p: &ToolExecuteParams) -> ToolResult {
        let desc = self.synth_questions[&p.tool_name].clone();
        if let Some(error) = self.require_plugin_active(&p.tool_name) {
            return error;
        }
        if lh_core::plugin_questions::validate_against_schema(&desc.decl.parameters, &p.args)
            .is_err()
        {
            return plugin_invalid(
                &p.tool_name,
                vec!["Question does not satisfy its saved input contract.".to_string()],
            );
        }
        if let Some(hook) = &desc.validate_question {
            let context = json!({
                "chatId": self.chat_id,
                "variant": desc.variant.word(),
                "contractVersion": desc.contract_version,
                "input": p.args,
            });
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hook(&context))) {
                Ok(Ok(())) => {}
                Ok(Err(problem)) => return plugin_invalid(&p.tool_name, vec![problem]),
                Err(_) => {
                    return plugin_invalid(
                        &p.tool_name,
                        vec!["Plugin question validation failed.".to_string()],
                    )
                }
            }
        }
        if desc.variant == QuestionVariant::Teach {
            let node_id = p.args.get("nodeId").and_then(Value::as_str).unwrap_or("");
            let live = {
                let ctx = self.ctx.lock().unwrap();
                ctx.plan.as_ref().is_some_and(|tree| tree.has_node(node_id))
            };
            if !live {
                return plugin_invalid(
                    &p.tool_name,
                    vec![
                        "nodeId must identify a live node in this session's plan map.".to_string(),
                    ],
                );
            }
        }
        if let Some(error) = self.require_plugin_active(&p.tool_name) {
            return error;
        }
        self.plugin_poses.lock().unwrap().insert(
            p.tool_call_id.clone(),
            PluginPose {
                question_id: uuid_v4(),
                input: p.args.clone(),
            },
        );
        self.posed.lock().unwrap().push(p.tool_call_id.clone());
        self.ctx.lock().unwrap().question_posed = true;
        let mut ack = ToolResult::text(PLUGIN_QUESTION_POSE_TEXT);
        ack.details = json!({});
        ack.terminate = Some(true);
        ack
    }

    /// Synthesized problem pose (practice). TS:
    /// `pluginProblemTools` execute (`plugin-problem-tools.ts:32-46`):
    /// requireActive → `validatePluginProblemInput` (parameters
    /// schema + `validateProblem`) → snapshot into
    /// `details.pluginProblem` → practice gate admission. The
    /// prepareArguments heal/target-resolve seam has no Rust
    /// counterpart yet: targets validate as exact graph node ids
    /// (name resolution deferred with that seam).
    async fn execute_problem_pose(&self, p: &ToolExecuteParams) -> ToolResult {
        let desc = self.synth_problems[&p.tool_name].clone();
        if let Some(error) = self.require_plugin_active(&p.tool_name) {
            return error;
        }
        if lh_core::plugin_questions::validate_against_schema(&desc.decl.parameters, &p.args)
            .is_err()
        {
            return plugin_invalid(
                &p.tool_name,
                vec!["Problem does not satisfy its input contract.".to_string()],
            );
        }
        if let Some(hook) = &desc.validate_problem {
            let context = json!({
                "chatId": self.chat_id,
                "contractVersion": desc.contract_version,
                "input": p.args,
            });
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hook(&context))) {
                Ok(Ok(())) => {}
                Ok(Err(problem)) => return plugin_invalid(&p.tool_name, vec![problem]),
                Err(_) => {
                    return plugin_invalid(
                        &p.tool_name,
                        vec!["Problem validation failed.".to_string()],
                    )
                }
            }
        }
        // Snapshot (plugin-problem-tools.ts:37-42) — built before the
        // gate, exactly as TS positions requireActive after it.
        let snapshot = {
            let mut m = serde_json::Map::new();
            m.insert("protocolVersion".into(), json!(1));
            m.insert("problemId".into(), json!(uuid_v4()));
            m.insert("pluginId".into(), json!(desc.plugin_id));
            m.insert("typeId".into(), json!(desc.type_id));
            m.insert("label".into(), json!(desc.decl.label));
            m.insert("contractVersion".into(), json!(desc.contract_version));
            m.insert("input".into(), p.args.clone());
            m.insert("problemSchema".into(), desc.problem_schema.clone());
            m.insert("submissionSchema".into(), desc.submission_schema.clone());
            m.insert(
                "requiresSubmissionRefinement".into(),
                json!(desc.validate_submission.is_some()),
            );
            m.insert(
                "requiresProcessing".into(),
                json!(desc.process_submission.is_some()),
            );
            Value::Object(m)
        };
        if let Some(error) = self.require_plugin_active(&p.tool_name) {
            return error;
        }
        // admitPracticeProblem (practice.ts:125-134): one active
        // problem at a time; targets must be known proposition ids.
        {
            let ctx = self.ctx.lock().unwrap();
            if ctx.active_problem {
                return plugin_invalid(
                    &p.tool_name,
                    vec!["a problem is already active — call conclude on it before posing the next one".to_string()],
                );
            }
        }
        if let Some(targets) = p.args.get("target").and_then(Value::as_array) {
            if !targets.is_empty() {
                let known: HashSet<String> = self
                    .app
                    .inner
                    .graph
                    .read_nodes()
                    .map(|nodes| nodes.into_iter().map(|n| n.id).collect())
                    .unwrap_or_default();
                let unknown: Vec<Value> = targets
                    .iter()
                    .filter(|t| !t.as_str().is_some_and(|s| known.contains(s)))
                    .cloned()
                    .collect();
                if !unknown.is_empty() {
                    return plugin_invalid(
                        &p.tool_name,
                        vec![format!(
                            "target {} is not a known proposition — targets must be proposition ids from the session context; if the material is not in the map, omit target entirely",
                            Value::Array(unknown)
                        )],
                    );
                }
            }
        }
        self.ctx.lock().unwrap().active_problem = true;
        let mut result = ToolResult::text(PLUGIN_PROBLEM_POSE_TEXT);
        result.details = json!({ "pluginProblem": snapshot });
        result.terminate = Some(true);
        result
    }
}

#[async_trait]
impl RunHandler for TurnHandler {
    async fn execute_tool(&self, p: ToolExecuteParams) -> ToolResult {
        // Job dispatch intercept (D2): research/pdf/demo/visual create
        // a job and spawn its runner instead of executing inline.
        // TS: `jobTools` registered in every phase registry
        // (tools.ts / practice.ts) over the same execute seam.
        if matches!(p.tool_name.as_str(), "research" | "pdf" | "demo" | "visual") {
            let result = crate::jobs::dispatch_job_tool(
                &self.app,
                &self.chat_id,
                &p.tool_call_id,
                &p.tool_name,
                &p.args,
            );
            self.app.emit(AppEvent::Updated {
                chat_id: self.chat_id.clone(),
            });
            return result;
        }
        // read image intercept (E3b): TS binds the active model into
        // the read tool (`createReadTool(model)`, read.ts:119-142) —
        // sniff=image files are processed to the bound model's
        // envelope and returned as native image content; everything
        // else falls through to lh_agent's read unchanged.
        if p.tool_name == "read" {
            if let Some(result) = execute_read_image(&self.app, &self.model, &p.args).await {
                self.app.emit(AppEvent::Updated {
                    chat_id: self.chat_id.clone(),
                });
                return result;
            }
        }
        // show_image intercept (E1): the TS tool executes server-side
        // over the snapshot port (show-image.ts:37-50) — resolve under
        // the shared file-access policy, normalize, persist the
        // snapshot, and answer with the one-line confirmation.
        if p.tool_name == "show_image" {
            let result = execute_show_image(&self.app, &self.chat_id, &p.args).await;
            self.app.emit(AppEvent::Updated {
                chat_id: self.chat_id.clone(),
            });
            return result;
        }
        // Plugin execution routing (P2b): after the jobs/show_image/
        // read intercepts, before lh_agent's static registry. Order
        // is unreachable-collision-free (the snapshot reserved set
        // excludes every static name).
        if self.synth_questions.contains_key(&p.tool_name) {
            let result = self.execute_question_pose(&p).await;
            self.app.emit(AppEvent::Updated {
                chat_id: self.chat_id.clone(),
            });
            return result;
        }
        if self.synth_problems.contains_key(&p.tool_name) {
            let result = self.execute_problem_pose(&p).await;
            self.app.emit(AppEvent::Updated {
                chat_id: self.chat_id.clone(),
            });
            return result;
        }
        if let Some(tool) = self.plugin_tools.get(&p.tool_name).cloned() {
            let result = match self.require_plugin_active(&p.tool_name) {
                Some(error) => error,
                None => (tool.execute)(p.tool_call_id.clone(), p.args.clone()).await,
            };
            self.app.emit(AppEvent::Updated {
                chat_id: self.chat_id.clone(),
            });
            return result;
        }
        let result = {
            let mut ctx = self.ctx.lock().unwrap();
            let r = lh_agent::execute_tool(&p.tool_name, &p.tool_call_id, &p.args, &mut ctx);
            if lh_agent::is_question_tool(&p.tool_name) && !r.is_error {
                self.posed.lock().unwrap().push(p.tool_call_id.clone());
            }
            r
        };
        self.app.emit(AppEvent::Updated {
            chat_id: self.chat_id.clone(),
        });
        result
    }

    async fn finish_turn(&self, p: FinishTurnParams) -> FinishTurnResult {
        if let Some(action) = lh_agent::finish_turn_action(self.kind, &p.message, &p.tool_results) {
            return FinishTurnResult {
                action: Some(action.to_string()),
            };
        }
        // TS finishTurn (teacher-agent.ts:387): a successful
        // synthesized question pose acknowledgment or problem pose
        // acknowledgment ends the turn (including mixed batches the
        // terminate flag alone would let run on).
        let poses = self.plugin_poses.lock().unwrap();
        let end = p.tool_results.iter().any(|r| {
            if r.get("isError") == Some(&Value::Bool(true)) {
                return false;
            }
            let posed = r
                .get("toolCallId")
                .and_then(Value::as_str)
                .is_some_and(|id| poses.contains_key(id));
            let problem_ack = r
                .pointer("/details/pluginProblem")
                .is_some_and(|v| !v.is_null());
            posed || problem_ack
        });
        FinishTurnResult {
            action: end.then(|| "end".to_string()),
        }
    }

    async fn convert_to_llm(&self, messages: Vec<Value>) -> Vec<Value> {
        lh_agent::to_llm_messages(&messages)
    }

    /// TS `contextUpdates` (chat-handler.ts:714-735): recompute
    /// delivery from the FRESH record + live snapshots, defer while a
    /// question is unresolved, budget-check the combined live list,
    /// and return only new entries (marked tentative). Oversized
    /// updates return `[]` and arm the pending budget error — the
    /// following `validate_context` refuses the request.
    async fn context_updates(&self, messages: Vec<Value>) -> Vec<Value> {
        *self.pending_side_budget_error.lock().unwrap() = false;
        let Ok(record) = self.app.load_chat(&self.chat_id) else {
            return Vec::new();
        };
        let saved_ids: HashSet<String> = record
            .messages()
            .iter()
            .filter_map(|m| messages::id(m))
            .map(str::to_string)
            .collect();
        // Only unsaved null-detail SDK acknowledgements are placeholders.
        let live: Vec<Value> = messages
            .into_iter()
            .filter(|m| {
                if messages::role(m) != "toolResult" {
                    return true;
                }
                if m.get("isError").and_then(Value::as_bool) == Some(true) {
                    return true;
                }
                if m.get("details").is_some_and(|d| !d.is_null()) {
                    return true;
                }
                if messages::id(m).is_some_and(|id| saved_ids.contains(id)) {
                    return true;
                }
                !m.get("toolName")
                    .and_then(Value::as_str)
                    .is_some_and(lh_agent::is_question_tool)
            })
            .collect();
        if crate::side_chat::has_unresolved_question(&live) {
            return Vec::new();
        }
        // Include already-injected pending entries in the ledger
        // history, but never fold saved suffixes twice.
        let mut history = record.messages().to_vec();
        history.extend(
            live.iter()
                .filter(|m| {
                    messages::role(m) == "custom"
                        && m.get("customType").and_then(Value::as_str) == Some("side-question")
                        && !messages::id(m).is_some_and(|id| saved_ids.contains(id))
                })
                .cloned(),
        );
        let threads = crate::side_chat::snapshot_side_chats(&self.app, &self.chat_id);
        let updates =
            lh_core::side_chat::side_conversation_entries(&history, &threads, &history, &now_iso());
        if !updates.is_empty() {
            let mut combined = live.clone();
            combined.extend(updates.iter().cloned());
            if !crate::side_chat::fits_side_context(
                &self.app,
                &record,
                &self.model,
                &combined,
                self.retry,
            ) {
                *self.pending_side_budget_error.lock().unwrap() = true;
                return Vec::new();
            }
            let mut tentative = self.tentative_side.lock().unwrap();
            for update in &updates {
                if let Some(id) = messages::id(update) {
                    tentative.insert(id.to_string());
                }
            }
        }
        updates
    }

    /// TS `validateContext` (chat-handler.ts:698-713): the SDK's
    /// actual assembled request, after prepared references joined.
    /// Refusal throws `SIDE_CONTEXT_BUDGET_ERROR` (the sidecar turns
    /// our `Err` into Pi's synthesized failed assistant); a pass
    /// admits the prepared tentative set (BYOK branch — Rust has no
    /// subscription request cycle yet).
    async fn validate_context(&self, messages: Vec<Value>) -> Result<(), String> {
        let tentative = self.tentative_side.lock().unwrap().clone();
        let prepared: HashSet<String> = messages
            .iter()
            .filter_map(|m| messages::id(m))
            .filter(|id| tentative.contains(*id))
            .map(str::to_string)
            .collect();
        let pending = *self.pending_side_budget_error.lock().unwrap();
        let refuse = pending
            || (!prepared.is_empty()
                && self.app.load_chat(&self.chat_id).is_ok_and(|record| {
                    !crate::side_chat::fits_side_context(
                        &self.app,
                        &record,
                        &self.model,
                        &messages,
                        self.retry,
                    )
                }));
        if refuse {
            *self.pending_side_budget_error.lock().unwrap() = true;
            return Err(crate::side_chat::SIDE_CONTEXT_BUDGET_ERROR.to_string());
        }
        self.admitted_side.lock().unwrap().extend(prepared);
        Ok(())
    }

    /// TS `commitStaged` (chat-handler.ts:684-688): durably save the
    /// merged prefix + note steers durable before the sidecar's gated
    /// fetch proceeds. `Err` refuses dispatch (cycle beforeDispatch
    /// throws → noDispatch). A commit is also dispatch evidence for
    /// the extraction/kick gates (cycle `dispatched`, :57).
    /// parity: learnharness/src/server/chat-handler.ts:684-688 —
    /// spec/spikes/subscription-cycle.md §1.2 step 5
    async fn commit_staged(&self, params: CommitStagedParams) -> Result<(), String> {
        *self.subscription_dispatched.lock().unwrap() = true;
        commit_staged_durable(&self.app, &self.chat_id, &params.messages).await
    }

    /// TS `restoreAutomatic` (chat-handler.ts:689): automatic ids go
    /// back to the wake registry (un-handed, run marked deferred,
    /// steering queue cleared, only unconsumed learner input
    /// re-steered) before the cycle's admission promise resolves —
    /// the full `restoreUncommittedAutomatic` law (jobs.ts:389-399,
    /// S3a clear wire).
    /// parity: learnharness/src/server/jobs.ts:389-399 —
    /// spec/spikes/subscription-cycle.md §1.2 step 7
    async fn restore_automatic(&self, params: RestoreAutomaticParams) -> Result<(), String> {
        crate::jobs::restore_uncommitted_automatic(
            &self.app,
            &self.chat_id,
            &params.run_id,
            &params.automatic_ids,
            &params.retained_ids,
        )
        .await;
        Ok(())
    }

    fn on_event(&self, event: Value) {
        let mut event = event;
        // DD-2 collector seam (S2c): read admission + collect usage and
        // note dispatch BEFORE stripping the transient annotation, so
        // it never reaches the turn log or any persisted shape.
        // parity: learnharness/src/agent/teacher-agent.ts:437 —
        // spec/spikes/subscription-cycle.md §5 DD-2
        if event.get("type").and_then(Value::as_str) == Some("message_end") {
            if let Some(message) = event.get("message") {
                if message.get(LH_USAGE_ADMITTED_ANNOTATION) == Some(&Value::Bool(true)) {
                    *self.subscription_dispatched.lock().unwrap() = true;
                }
            }
            if let Some(step) = call_usage_from_message_end(&event) {
                self.steps.lock().unwrap().push(step);
            }
        }
        strip_usage_annotation_event(&mut event);
        // FIRST: capture into the turn log (TS `send` before any
        // view-side filtering, ui-stream.ts:169-194). The slimming
        // of `message_update` happens in `TurnLog::record`.
        if let Some(log) = &self.turn_log {
            log.record(event.clone());
        }
        match event.get("type").and_then(Value::as_str) {
            Some("message_update") => {
                let msg = &event["message"];
                if messages::role(msg) == "assistant" {
                    let text = messages::text_of(msg);
                    if let Some(s) = self
                        .app
                        .inner
                        .runtime
                        .lock()
                        .unwrap()
                        .get_mut(&self.chat_id)
                    {
                        s.streaming = Some(text.clone());
                    }
                    self.app.emit(AppEvent::Streaming {
                        chat_id: self.chat_id.clone(),
                        text,
                    });
                }
            }
            Some("message_end") => {
                // Usage was collected at the DD-2 seam above.
                self.app.emit(AppEvent::Updated {
                    chat_id: self.chat_id.clone(),
                });
            }
            Some("tool_execution_end") => {
                self.app.emit(AppEvent::Updated {
                    chat_id: self.chat_id.clone(),
                });
            }
            _ => {}
        }
    }
}

/// TS `checkLearnerImage` (`learner-image.ts:16-29`): stat the resolved
/// path (regular file, ≤25 MiB) and magic-byte sniff its prefix; every
/// failure rides the `Cannot open image {path}: {reason}` envelope.
/// (Path resolution/policy errors from `resolve_source_path` propagate
/// unwrapped, as in TS where the resolve sits outside the try.)
fn check_show_image_file(absolute: &std::path::Path) -> Result<(), String> {
    let reason: Option<String> = match std::fs::metadata(absolute) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some("no such file".to_string()),
        Err(e) => Some(e.to_string()),
        Ok(meta) if !meta.is_file() => Some("it is not a regular file".to_string()),
        Ok(meta) if meta.len() > lh_media::MAX_LEARNER_IMAGE_BYTES => {
            Some("image exceeds 25 MiB; provide a smaller image".to_string())
        }
        Ok(_) => match lh_media::sniff_file_prefix(absolute) {
            Ok(Some(_)) => None,
            Ok(None) => Some("not a supported image (jpg, png, gif, webp, or bmp)".to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some("no such file".to_string()),
            Err(e) => Some(e.to_string()),
        },
    };
    match reason {
        Some(reason) => Err(format!(
            "Cannot open image {}: {reason}",
            absolute.display()
        )),
        None => Ok(()),
    }
}

/// TS `readBounded` (`learner-image.ts:31-48`): re-stat the opened
/// handle, then read in 64 KiB chunks with a hard 25 MiB stop. Errors
/// here are NOT wrapped in the `Cannot open image` envelope.
fn read_bounded_image(absolute: &std::path::Path) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(absolute).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("Image is not a regular file".to_string());
    }
    let max = lh_media::MAX_LEARNER_IMAGE_BYTES as usize;
    let mut out: Vec<u8> = Vec::new();
    loop {
        let want = (64 * 1024).min(max + 1 - out.len());
        let mut chunk = vec![0u8; want];
        let n = file.read(&mut chunk).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        out.extend_from_slice(&chunk[..n]);
        if out.len() > max {
            return Err("Image exceeds 25 MiB; provide a smaller image".to_string());
        }
    }
    Ok(out)
}

/// TS non-vision note (`read.ts:136`), appended after the
/// `Read image file [...]` line and any processor hints/omission.
const READ_NONVISION_NOTE: &str =
    "[Current model does not support images. The image will be omitted from this request.]";

/// Shape one sniffed-image `read` result. parity:
/// `learnharness/src/agent/tools/read.ts:129-141` (note lines:
/// `Read image file [{processed.mimeType}]` + processor hints on
/// success, `Read image file [{sniffed}]` + omission message on
/// failure, non-vision note appended last) mapped by
/// `src/agent/tool-execute.ts:162-175` (`ImageFileResult` → text
/// block first, then image blocks; `details` defaults to null —
/// the read tool sets no details). The resize envelope is the bound
/// model's (`model.inputLimits.images.resize`, read.ts:130), via
/// the E2 submission policy's effective limits (TS resize-core
/// defaults fill absent fields).
///
/// Deviation (suggested parity-deviations line): TS returns the
/// image block even for a non-vision model (read.ts:140), relying
/// on downstream provider omission, while the note already says
/// the image "will be omitted from this request" — Rust omits the
/// block at this boundary when the policy denies image support.
/// Provider-visible content is the same either way; the persisted
/// record carries no base64 the model never saw.
fn read_image_tool_result(
    bytes: &[u8],
    sniffed_mime: &str,
    policy: &SubmissionImagePolicy,
) -> ToolResult {
    let envelope = lh_media::ResizeEnvelope {
        max_width: policy.effective_max_width(),
        max_height: policy.effective_max_height(),
        max_bytes_base64: usize::try_from(policy.effective_max_bytes_base64())
            .unwrap_or(usize::MAX),
        jpeg_quality: policy.effective_jpeg_quality(),
    };
    match lh_media::process_image(bytes, sniffed_mime, &envelope) {
        lh_media::ProcessedImage::Processed {
            mime,
            bytes: processed,
            notes,
            ..
        } => {
            let mut lines = vec![format!("Read image file [{mime}]")];
            lines.extend(notes);
            if !policy.supports_image {
                lines.push(READ_NONVISION_NOTE.to_string());
            }
            let mut result = ToolResult::text(lines.join("\n"));
            if policy.supports_image {
                result.content.push(json!({
                    "type": "image",
                    "data": lh_media::b64_encode(&processed),
                    "mimeType": mime,
                }));
            }
            result
        }
        lh_media::ProcessedImage::Omitted { message } => {
            let mut lines = vec![format!("Read image file [{sniffed_mime}]"), message];
            if !policy.supports_image {
                lines.push(READ_NONVISION_NOTE.to_string());
            }
            ToolResult::text(lines.join("\n"))
        }
    }
}

/// The `read` image intercept. `None` = fall through to
/// `lh_agent::execute_tool`'s read unchanged (missing/invalid
/// `path` arg, resolution/policy denial including sensitive
/// locations, missing/non-regular file, non-image sniff) — TS
/// validates inside its read tool, and lh_agent's read owns the
/// text path and its errors. Only an existing regular file whose
/// prefix sniffs as a supported image intercepts.
/// parity: `read.ts:125-142` — `resolveSourcePath` (the shared
/// jobs/show_image policy resolver), `detectSupportedImageMimeTypeFromFile`
/// (4100-byte prefix, `mime.mjs:23-33`), then a whole-file
/// `fs.readFile` — TS imposes NO size cap on this path (the 25 MiB
/// learner-image cap belongs to show_image/`loadLearnerImage`
/// only), so none is imposed here either. Decode/resize runs
/// off-blocking, like the show_image normalize.
async fn execute_read_image(app: &App, model: &ModelSpec, args: &Value) -> Option<ToolResult> {
    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let absolute = crate::jobs::resolve_source_path(app, raw_path).ok()?;
    if !std::fs::metadata(&absolute).ok()?.is_file() {
        return None;
    }
    let sniffed = lh_media::sniff_file_prefix(&absolute).ok()??.to_string();
    let policy = submission_policy_for_spec(app, model);
    let joined = tokio::task::spawn_blocking(move || -> Result<ToolResult, String> {
        let bytes = std::fs::read(&absolute).map_err(|e| e.to_string())?;
        Ok(read_image_tool_result(&bytes, &sniffed, &policy))
    })
    .await;
    Some(match joined {
        Ok(Ok(result)) => result,
        Ok(Err(e)) => ToolResult::error(e, Value::Null),
        Err(e) => ToolResult::error(e.to_string(), Value::Null),
    })
}

/// The `show_image` tool execution. TS: `createShowImageTool` execute
/// (`show-image.ts:37-50`) over `loadLearnerImage`
/// (`learner-image.ts:71-89`): resolve → check → bounded read →
/// dimension caps → normalize (off-blocking) → snapshot save →
/// one-line text result with ordered `ShowImageDetails`. Failures are
/// error tool results with empty-object details (the jobs admission
/// pattern, `tool-execute.ts` serverExecute).
async fn execute_show_image(app: &App, chat_id: &str, args: &Value) -> ToolResult {
    let error = |message: String| ToolResult::error(message, json!({}));
    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let absolute = match crate::jobs::resolve_source_path(app, &raw_path) {
        Ok(p) => p,
        Err(e) => return error(e),
    };
    if let Err(e) = check_show_image_file(&absolute) {
        return error(e);
    }
    let bytes = match read_bounded_image(&absolute) {
        Ok(b) => b,
        Err(e) => return error(e),
    };
    let mime = match lh_media::sniff_mime(&bytes) {
        Some(m) => m,
        None => return error(format!("Not a supported image: {}", absolute.display())),
    };
    if let Err(e) = lh_media::check_image_dimensions(&bytes, mime) {
        return error(e);
    }
    let normalized =
        tokio::task::spawn_blocking(move || lh_media::normalize_snapshot(&bytes, mime)).await;
    let snapshot = match normalized {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => return error(e),
        Err(e) => return error(e.to_string()),
    };
    let snapshot_id = lh_media::sha256_hex(&snapshot.bytes);
    let image = lh_core::chat::ImageSnapshot {
        mime_type: snapshot.mime.clone(),
        data: snapshot.data_base64.clone(),
        width: snapshot.width,
        height: snapshot.height,
    };
    if let Err(e) = app
        .inner
        .chats
        .save_image_snapshot(chat_id, &snapshot_id, &image)
    {
        return error(e.to_string());
    }
    // parity: show-image.ts:41-49 — details key order path,caption?,
    // mimeType,snapshotId,width,height; caption trimmed, omitted empty.
    let mut details = serde_json::Map::new();
    details.insert("path".into(), json!(absolute.display().to_string()));
    if let Some(caption) = args
        .get("caption")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        details.insert("caption".into(), json!(caption));
    }
    details.insert("mimeType".into(), json!(snapshot.mime));
    details.insert("snapshotId".into(), json!(snapshot_id));
    details.insert("width".into(), json!(snapshot.width));
    details.insert("height".into(), json!(snapshot.height));
    let text = format!(
        "Shown to the learner: {} ({}×{}).",
        absolute.display(),
        snapshot.width,
        snapshot.height
    );
    let mut result = ToolResult::text(text);
    result.details = Value::Object(details);
    result
}

/// DD-2 usage-admission read (S2c): the sidecar stamps the transient
/// `lhUsageAdmitted` annotation on `message_end` notification copies for
/// subscription runs; TS's `usageWasAdmitted` admits unless positively
/// marked, so absent (BYOK) or non-boolean reads admitted and only an
/// explicit `false` refuses.
/// parity: learnharness/src/agent/subscription-request-cycle.ts:7-12,
/// learnharness/src/agent/teacher-agent.ts:437 —
/// spec/spikes/subscription-cycle.md §5 DD-2
pub(crate) fn message_usage_admitted(message: &Value) -> bool {
    match message.get(LH_USAGE_ADMITTED_ANNOTATION) {
        Some(Value::Bool(admitted)) => *admitted,
        _ => true,
    }
}

/// Strip the DD-2 annotation from one message copy at Rust ingestion so
/// it can never persist (the `lhQuestions` strip pattern, DD-2). No-op
/// when absent (the BYOK bytes are untouched).
pub(crate) fn strip_usage_annotation_message(message: &mut Value) {
    if let Some(obj) = message.as_object_mut() {
        obj.shift_remove(LH_USAGE_ADMITTED_ANNOTATION);
    }
}

/// Strip the DD-2 annotation from an event's `message`, if any.
pub(crate) fn strip_usage_annotation_event(event: &mut Value) {
    if let Some(message) = event.get_mut("message") {
        strip_usage_annotation_message(message);
    }
}

/// Map one Pi `message_end` event to a persisted usage step, or
/// `None` when TS would not collect it: not an assistant end, no
/// `usage`, `stopReason == "aborted"` (a cancelled call is not a
/// billed step), or unadmitted subscription usage (DD-2 annotation
/// `false`; absent ⇒ admitted, so BYOK paths never consult it).
/// Field mapping mirrors the TS collector exactly
/// (chat-handler.ts:642-652): `cacheWrite1h ?? 0` and
/// `reasoning ?? 0` persist as explicit 0.
/// parity: learnharness/src/agent/teacher-agent.ts:432-441,
/// learnharness/src/server/chat-handler.ts:642-652 — spec 03 §6.2
pub(crate) fn call_usage_from_message_end(event: &Value) -> Option<CallUsage> {
    if event.get("type").and_then(Value::as_str) != Some("message_end") {
        return None;
    }
    let message = event.get("message")?;
    if messages::role(message) != "assistant" {
        return None;
    }
    let usage = message.get("usage")?;
    if message.get("stopReason").and_then(Value::as_str) == Some("aborted") {
        return None;
    }
    if !message_usage_admitted(message) {
        return None;
    }
    let num = |key: &str| usage.get(key).and_then(Value::as_f64);
    Some(CallUsage {
        input_tokens: num("input"),
        output_tokens: num("output"),
        cache_read_tokens: num("cacheRead"),
        cache_write_tokens: num("cacheWrite"),
        cache_write_1h_tokens: Some(num("cacheWrite1h").unwrap_or(0.0)),
        reasoning_tokens: Some(num("reasoning").unwrap_or(0.0)),
        extra: Default::default(),
    })
}

/// Durable half of the subscription cycle's `commitStaged` (S2c): the
/// merged prefix (prior history + this run's prompt appends) becomes
/// the record's messages and the steers are noted durable, all before
/// the callback returns — the sidecar awaits this before the gated
/// fetch dispatches, so durability precedes visibility and fetch.
/// TS: `commitStaged` wired to `saveMessages` + `noteSteersDurable`
/// (chat-handler.ts:684-688), invoked synchronously-before-visibility
/// at `beforeDispatch` (subscription-request-cycle.ts:102-108).
/// parity: learnharness/src/server/chat-handler.ts:684-688 —
/// spec/spikes/subscription-cycle.md §1.2 step 5, §3.1
pub(crate) async fn commit_staged_durable(
    app: &App,
    chat_id: &str,
    messages: &[Value],
) -> Result<(), String> {
    let lock = app.chat_lock(chat_id);
    let _g = lock.lock().await;
    let mut record = app.load_chat(chat_id).map_err(|e| e.to_string())?;
    let cleaned: Vec<Value> = messages
        .iter()
        .map(|m| {
            let mut m = m.clone();
            strip_usage_annotation_message(&mut m);
            m
        })
        .collect();
    *record.messages_mut() = cleaned;
    record.touch(now_iso());
    save(app, &record).map_err(|e| e.to_string())?;
    crate::jobs::note_steers_durable(app, chat_id, record.messages());
    Ok(())
}

/// The entry to append at settlement, or `None` when TS would not
/// append: no steps collected, or the turn produced no (persisted)
/// assistant message. TS: chat-handler.ts:889-898 — `messageId` is
/// the turn's first new assistant message, `model` is
/// `"provider:id"`, `at` is the settlement instant.
fn turn_usage_entry(
    turn_id: &str,
    model: &str,
    steps: Vec<CallUsage>,
    first_assistant_id: Option<&str>,
    at: String,
) -> Option<TurnUsage> {
    let message_id = first_assistant_id?;
    if steps.is_empty() {
        return None;
    }
    Some(TurnUsage {
        id: turn_id.to_string(),
        message_id: message_id.to_string(),
        at,
        model: model.to_string(),
        steps,
        extra: Default::default(),
    })
}

/// Append one usage entry through the store (idempotent per turn
/// id). Failure mirrors TS: `appendTurnUsage` throwing inside
/// `onFinish` fails settlement (`ui-stream.ts:234-247`) after the
/// messages were already persisted — so warn and propagate `Err`,
/// never swallow. Returns whether the entry was appended.
fn append_turn_usage_entry(
    store: &lh_store::ChatStore,
    chat_id: &str,
    entry: TurnUsage,
) -> Result<bool, AppError> {
    match store.append_turn_usage(chat_id, entry) {
        Ok(appended) => Ok(appended),
        Err(e) => {
            tracing::warn!(chat_id = %chat_id, error = %e, "turn usage append failed");
            Err(AppError::Store(e.to_string()))
        }
    }
}

/// `agent.prompts` bool entries from the settings record (absent
/// key = off). TS: `promptSwitches: effective.agent.prompts`
/// (chat-handler.ts:744), consumed by `composePromptSegments`.
pub(crate) fn prompt_switches_of(settings: &lh_core::settings::Settings) -> HashMap<String, bool> {
    let mut switches = HashMap::new();
    if let Some(prompts) = settings
        .0
        .get("agent")
        .and_then(|agent| agent.get("prompts"))
        .and_then(Value::as_object)
    {
        for (path, value) in prompts {
            if let Some(enabled) = value.as_bool() {
                switches.insert(path.clone(), enabled);
            }
        }
    }
    switches
}

pub(crate) fn spawn_turn(app: App, chat_id: String, input: TurnInput) {
    tokio::spawn(async move {
        app.emit(AppEvent::TurnStarted {
            chat_id: chat_id.clone(),
        });
        let outcome = match run_turn(&app, &chat_id, input).await {
            Ok(outcome) => outcome,
            Err(e) => RunOutcome {
                // Pre-run failure (no agent registered): reconcile
                // against actual durability, TS `onSettleFailure`.
                persisted: app
                    .load_chat(&chat_id)
                    .map(|r| r.messages().to_vec())
                    .unwrap_or_default(),
                probe_done: false,
                run_error: Some(e.to_string()),
                settle_failed: true,
                pending_side_budget_error: false,
                // Pre-run failure: no cycle was constructed; preserve
                // the existing kick law (`dispatched` gate passes).
                dispatched: true,
            },
        };
        // TS `onFinish` tail order (chat-handler.ts:921-965, spec 03
        // §1.6): releaseOwnership -> unregisterLiveAgent -> settleSteers
        // -> reconcileUserSteers -> kickCompaction. The run id is
        // captured before release clears it (settle identity law).
        let run_id = app
            .inner
            .runtime
            .lock()
            .unwrap()
            .get(&chat_id)
            .and_then(|s| s.run_id.clone());
        let error = outcome.run_error.clone();
        // PARKED DISMISSAL (H5c; TS `applyParkedDismissal`,
        // dismissal-park.ts:69-87, chat-handler onFinish ordering:
        // after persistTurn, before endTurn): a dismissal parked
        // mid-run lands against the persisted record before release
        // and before `turn-settled` can be observed. Runs on the
        // settle-failure outcome too (TS `onSettleFailure` parity).
        crate::app_h5c::apply_parked_dismissal(&app, &chat_id).await;
        release(&app, &chat_id, error.clone());
        if let Some(run_id) = &run_id {
            crate::jobs::unregister_live_agent(&app, &chat_id, run_id);
        }
        crate::jobs::settle_steers(
            &app,
            &chat_id,
            &outcome.persisted,
            outcome.settle_failed,
            run_id.as_deref(),
        );
        crate::jobs::reconcile_user_steers(&app, &chat_id, &outcome.persisted);
        // THE SETTLE KICK (TS chat-handler.ts:942-965, spec 03 §1.6):
        // after release + steer settlement, before TurnSettled — if
        // the projection is over threshold the summary starts NOW in
        // the background. Never awaited; deps are built fresh
        // (record + settings re-read) inside the builder.
        // The kick is skipped on a local side-budget refusal (TS
        // `!pendingSideBudgetError`, chat-handler.ts:942) — Retry may
        // cross only compaction its own preflight gate performs. It is
        // also gated on cycle dispatch for subscription runs (TS
        // `!requestCycle || requestCycle.dispatched`, :942).
        if !outcome.pending_side_budget_error && outcome.dispatched {
            app.kick_compaction(&chat_id, |app, chat_id| {
                crate::compaction::build_compaction_deps(app, chat_id, None)
            });
        }
        app.emit(AppEvent::TurnSettled {
            chat_id: chat_id.clone(),
            error,
        });
        app.emit(AppEvent::ChatsChanged);
        // A successful probe_done hands off through the wake pipeline
        // (TS: `deliverJobResult(buildProbeHandoffSteer(...))` — the
        // pump's idle wake starts the teacher's run; probe markers
        // never ride a live run).
        if outcome.probe_done {
            crate::jobs::deliver(&app, lh_core::jobs::build_probe_handoff_steer(&chat_id));
        }
    });
}

/// The prospective oversized-wake refusal decision, scoped exactly
/// as TS scopes it: only subscription steers refuse pre-claim.
///
/// parity: learnharness/src/server/chat-handler.ts:602-608 —
/// `sideContextBlocked && isSubscriptionProvider(provider) &&
/// input.type === "steers"` answers 400 before any persist; BYOK
/// oversized batches instead flow into the turn's local
/// `validateContext` rejection (brief §3.3, D57 scope half).
fn prospective_wake_refused(provider: &str, side_context_blocked: bool) -> bool {
    side_context_blocked && crate::jobs::is_subscription_provider(provider)
}

/// Wake-turn admission (the pump's idle vehicle). TS: the `steers`
/// composition in `handleChatInput` (chat-handler.ts admission steps
/// 6-8, 15-18): peek-load -> filter delivered -> model/key/background
/// gates -> compaction ensure -> chat_lock claim -> append+save
/// write-ahead -> noteSteersDurable -> spawn. Returns the HTTP-ish
/// wake status the pump maps: busy = Conflict (409), background off =
/// Forbidden (403), model/key/save failure = Failed (503/500).
pub(crate) async fn start_wake_turn(
    app: &App,
    chat_id: &str,
    steers: Vec<Value>,
) -> crate::jobs::WakeStatus {
    use crate::jobs::WakeStatus;
    let peek = match app.load_chat(chat_id) {
        Ok(record) => record,
        Err(_) => return WakeStatus::Failed,
    };
    let undelivered = |messages: &[Value], candidates: &[Value]| -> Vec<Value> {
        candidates
            .iter()
            .filter(|s| {
                s.get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| !lh_core::jobs::steer_delivered(messages, id))
            })
            .cloned()
            .collect()
    };
    let pending = undelivered(peek.messages(), &steers);
    if pending.is_empty() {
        return WakeStatus::Accepted;
    }
    if !crate::jobs::background_allowed(app, chat_id) {
        return WakeStatus::Forbidden;
    }
    let spec = match resolve_model(app, Some(&peek)) {
        Ok(spec) => spec,
        Err(_) => return WakeStatus::Failed,
    };
    if !crate::jobs::provider_key_present(app, &spec.provider) {
        return WakeStatus::Failed;
    }
    // Compaction gate over the prospective list (saved + prospective
    // side entries + steers; chat-handler.ts:598-601,412-438).
    let mut after_input = peek.messages().to_vec();
    after_input.extend(pending.iter().cloned());
    let side_entries = crate::side_chat::prospective_side_entries(app, &peek, &after_input);
    let mut projected = peek.messages().to_vec();
    projected.extend(side_entries.iter().cloned());
    projected.extend(pending.iter().cloned());
    if let Some(deps) = crate::compaction::build_compaction_deps(app, chat_id, Some(projected)) {
        app.ensure_compacted(deps, chat_id).await;
    }
    // Hard side-context admission for the automatic batch (TS step 11,
    // chat-handler.ts:602-609): oversized prospective exchanges refuse
    // BEFORE claim/append — nothing is persisted, the pump keeps the
    // steers pending. S1 scopes the refusal to subscription steers
    // only (brief §3.3, D57 scope half): a BYOK oversized batch is NOT
    // refused here and flows on to the turn, where the local
    // side-context budget rejection applies (the TS shape). The
    // failure otherwise keeps its existing shape (`Failed` →
    // defer/reject, as TS's 400 path).
    let side_context_blocked = {
        let fresh = match app.load_chat(chat_id) {
            Ok(record) => record,
            Err(_) => return WakeStatus::Failed,
        };
        let pending_now = undelivered(fresh.messages(), &pending);
        let mut after_now = fresh.messages().to_vec();
        after_now.extend(pending_now.iter().cloned());
        let entries_now = crate::side_chat::prospective_side_entries(app, &fresh, &after_now);
        if entries_now.is_empty() {
            false
        } else {
            let mut live = fresh.messages().to_vec();
            live.extend(entries_now.iter().cloned());
            live.extend(pending_now.iter().cloned());
            !crate::side_chat::fits_side_context(app, &fresh, &spec, &live, false)
        }
    };
    if prospective_wake_refused(&spec.provider, side_context_blocked) {
        return WakeStatus::Failed;
    }
    let lock = app.chat_lock(chat_id);
    let _g = lock.lock().await;
    if let Err(e) = claim(app, chat_id) {
        return if matches!(e, AppError::Busy) {
            WakeStatus::Conflict
        } else {
            WakeStatus::Failed
        };
    }
    let prepared = (|| {
        let mut record = app.load_chat(chat_id)?;
        resolve_model(app, Some(&record))?;
        let pending = undelivered(record.messages(), &pending);
        if pending.is_empty() {
            return Ok::<Option<Vec<Value>>, AppError>(None);
        }
        record.messages_mut().extend(pending.iter().cloned());
        record.touch(now_iso());
        save(app, &record)?;
        // Write-ahead durability for the wake cargo (jobs.ts pump
        // completion law; also called at settlement).
        crate::jobs::note_steers_durable(app, chat_id, record.messages());
        Ok(Some(pending))
    })();
    match prepared {
        Ok(Some(pending)) => {
            spawn_turn(app.clone(), chat_id.to_string(), TurnInput::Steers(pending));
            WakeStatus::Accepted
        }
        Ok(None) => {
            release(app, chat_id, None);
            WakeStatus::Accepted
        }
        Err(_) => {
            release(app, chat_id, None);
            WakeStatus::Failed
        }
    }
}

/// Settlement outcome handed to `spawn_turn`'s tail. TS splits this
/// across `onFinish` (persisted) and `onSettleFailure` (chat-handler.ts:
/// 862-876, 877-966): `settle_failed` selects the failed-settlement
/// steer reconciliation; `probe_done` means the run concluded the
/// prober cleanly (handoff owed via the wake pipeline).
struct RunOutcome {
    persisted: Vec<Value>,
    probe_done: bool,
    run_error: Option<String>,
    settle_failed: bool,
    /// The run refused on the side-context budget (TS
    /// `pendingSideBudgetError`): settle-kick compaction is skipped.
    pending_side_budget_error: bool,
    /// The dispatched gate passes for the settle kick (TS
    /// `!requestCycle || requestCycle.dispatched`, chat-handler.ts:942):
    /// always true for non-subscription runs; a subscription run that
    /// never dispatched (denied/locally rejected before commit) skips.
    dispatched: bool,
}

/// Stamp synthesized-question annotations onto one settled
/// assistant message. TS: `PluginQuestionLedger.decorate`
/// (`plugin-question-tools.ts:102-125`) + `settled` (:145-147),
/// applied in ui-stream.ts:238 before persist. A posed call carries
/// the full snapshot (protocol v2 + `requiresGrading` frozen when
/// the type has a grader, :113); a call whose pose validation
/// failed carries the attempt only. Historical calls (tool names
/// the current snapshot did not admit) are never reclassified.
fn stamp_plugin_question_annotations(m: &mut Value, handler: &TurnHandler) {
    if handler.synth_questions.is_empty() || messages::role(m) != "assistant" {
        return;
    }
    let Some(message_id) = m.get("id").and_then(Value::as_str).map(str::to_string) else {
        return;
    };
    let Some(content) = m.get("content").and_then(Value::as_array).cloned() else {
        return;
    };
    let poses = handler.plugin_poses.lock().unwrap();
    let mut annotations = serde_json::Map::new();
    for (index, part) in content.iter().enumerate() {
        if part.get("type").and_then(Value::as_str) != Some("toolCall") {
            continue;
        }
        let Some(name) = part.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(desc) = handler.synth_questions.get(name) else {
            continue;
        };
        let grading = desc.grade_answer.is_some();
        let mut ann = serde_json::Map::new();
        ann.insert("protocolVersion".into(), json!(if grading { 2 } else { 1 }));
        if grading {
            ann.insert("requiresGrading".into(), json!(true));
        }
        ann.insert("pluginId".into(), json!(desc.plugin_id));
        ann.insert("typeId".into(), json!(desc.type_id));
        ann.insert("label".into(), json!(desc.decl.label));
        ann.insert("variant".into(), json!(desc.variant.word()));
        let call_id = part.get("id").and_then(Value::as_str).unwrap_or_default();
        if let Some(pose) = poses.get(call_id) {
            ann.insert("questionId".into(), json!(pose.question_id));
            let mut occurrence = serde_json::Map::new();
            occurrence.insert("messageId".into(), json!(message_id));
            occurrence.insert("contentIndex".into(), json!(index));
            occurrence.insert("toolCallId".into(), json!(call_id));
            occurrence.insert("toolName".into(), json!(name));
            ann.insert("occurrence".into(), Value::Object(occurrence));
            ann.insert("contractVersion".into(), json!(desc.contract_version));
            ann.insert("input".into(), pose.input.clone());
            ann.insert("questionSchema".into(), desc.question_schema.clone());
            ann.insert("answerSchema".into(), desc.answer_schema.clone());
            ann.insert("showThinking".into(), json!(desc.show_thinking));
            ann.insert(
                "requiresAnswerRefinement".into(),
                json!(desc.validate_answer.is_some()),
            );
        }
        annotations.insert(index.to_string(), Value::Object(ann));
    }
    if !annotations.is_empty() {
        if let Some(obj) = m.as_object_mut() {
            obj.insert("lhQuestions".into(), Value::Object(annotations));
        }
    }
}

async fn run_turn(app: &App, chat_id: &str, input: TurnInput) -> Result<RunOutcome, AppError> {
    // Live-registration shape (TS chat-handler.ts:826-827):
    // allowDeferred is false for steers/continue; a steers wake marks
    // its cargo's wake agent by steer id.
    let allow_deferred = !matches!(input, TurnInput::Steers(_) | TurnInput::Continue { .. });
    let wake_steer_ids: Option<HashSet<String>> = match &input {
        TurnInput::Steers(msgs) => Some(
            msgs.iter()
                .filter_map(|m| m.get("id").and_then(Value::as_str))
                .map(str::to_string)
                .collect(),
        ),
        _ => None,
    };
    let record = app.load_chat(chat_id)?;
    let model = next_model(app, &record)?;
    // Money channel: one usage-log id per run, minted pre-run, TS shape
    // `crypto.randomUUID()` (chat-handler.ts:640).
    let turn_usage_id = uuid_v4();
    let model_stamp = format!("{}:{}", model.provider, model.id);
    let practice = record.kind() == ChatKind::Practice;
    let all = record.messages().to_vec();

    let is_retry = matches!(&input, TurnInput::Continue { retry: true });
    // History handed to Pi, and the input messages (already saved write-ahead).
    let (mut history, prompt) = match input {
        TurnInput::Prompt(msgs) | TurnInput::Steers(msgs) => {
            let n = all.len().saturating_sub(msgs.len());
            (all[..n].to_vec(), Some(msgs))
        }
        TurnInput::Continue { .. } => (all.clone(), None),
    };
    // Retry: omit a failed assistant tail from the model context (it stays on disk).
    if prompt.is_none() {
        while history.last().is_some_and(|m| {
            messages::role(m) == "assistant"
                && m.get("stopReason").and_then(Value::as_str) == Some("error")
        }) {
            history.pop();
        }
    }
    // Initial side delivery (TS `beforeCycle` steering analogue,
    // chat-handler.ts:828-834): Pi's `prepareNextTurnWithContext`
    // never fires before the FIRST request, so the host computes the
    // prospective entries here and rides them transiently on the
    // prompt (never in the write-ahead save). Budget law mirrors the
    // TS `contextUpdates` check: oversized -> entries withheld, the
    // pending budget error armed, and the first `validate_context`
    // refuses through Pi's failed-response lifecycle.
    let after_prefix: Vec<Value> = history
        .iter()
        .cloned()
        .chain(prompt.clone().unwrap_or_default())
        .collect();
    let prospective = crate::side_chat::prospective_side_entries(app, &record, &after_prefix);
    let initial_fits = prospective.is_empty() || {
        let mut combined = after_prefix.clone();
        combined.extend(prospective.iter().cloned());
        crate::side_chat::fits_side_context(app, &record, &model, &combined, is_retry)
    };
    let initial_entries: Vec<Value> = if initial_fits {
        prospective.clone()
    } else {
        Vec::new()
    };
    let initial_tentative: HashSet<String> = if initial_fits {
        prospective
            .iter()
            .filter_map(|m| messages::id(m))
            .map(str::to_string)
            .collect()
    } else {
        HashSet::new()
    };
    let initial_pending = !prospective.is_empty() && !initial_fits;
    let prompt: Option<Vec<Value>> = match prompt {
        Some(mut msgs) => {
            msgs.extend(initial_entries.iter().cloned());
            Some(msgs)
        }
        None if !initial_entries.is_empty() => Some(initial_entries.clone()),
        None => None,
    };
    let kind = lh_agent::agent_kind_for(practice, &all);
    let settings = app.inner.settings.load().unwrap_or_default();
    let tool_settings = ToolSettings {
        explain: settings.explain_mode(),
        claude_family: model.provider == "claude-code"
            || model.id.to_lowercase().contains("claude"),
        // Job toggles from settings (absent = enabled). TS:
        // `filterEnabledTools` over `agent.tools` (pending.ts:106-114);
        // `Settings::tool_enabled` is the same law (only explicit
        // `false` disables). Decls for these tools remain hidden this
        // wave (`NOT_YET_EXECUTABLE`), so the dispatch intercept is
        // test/recovery-reached only.
        research: settings.tool_enabled("research"),
        demo: settings.tool_enabled("demo"),
        visual: settings.tool_enabled("visual"),
        pdf: settings.tool_enabled("pdf"),
    };
    // Prompt composition (A4/A5): prompt-override switches from
    // settings, overrides under `<data_dir>/prompts`, and the
    // Claude-family teacher delivery rule. `tools_overridden` is
    // false: lh-server always builds declarations via `tool_decls`.
    // The prompt predicate is `needs_send_to_user` (TS
    // `needsSendToUser`, send-to-user.ts:10-12); it currently equals
    // the inline `claude_family` decl flag above, which stays as-is
    // for declaration gating.
    let prompt_switches = prompt_switches_of(&settings);
    let override_dir = app.config().data_dir.join("prompts");
    let base_prompt = lh_agent::system_prompt_with(
        kind,
        lh_agent::needs_send_to_user(&model.provider, &model.id),
        false,
        &prompt_switches,
        Some(&override_dir),
    );
    // Plugin contributions snapshot (teacher-agent.ts:343-353):
    // reserved = the conversation catalog ∪ this turn's actual
    // static decl names; instructions append after the composed
    // builtin prompt joined by "\n\n---\n\n".
    let static_decls = lh_agent::tool_decls(kind, &tool_settings);
    let mut reserved: HashSet<String> = RESERVED_CONVERSATION_TOOL_NAMES
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    for decl in &static_decls {
        reserved.insert(decl.name.clone());
    }
    let turn_contributions = app.plugin_turn_contributions(kind, &reserved);
    let contributions = turn_contributions.contributions.clone();
    let system_prompt = if contributions.instructions.is_empty() {
        base_prompt
    } else {
        let mut segments = vec![base_prompt];
        segments.extend(contributions.instructions.iter().cloned());
        segments.join("\n\n---\n\n")
    };
    // Tool order (teacher-agent.ts:366): builtin, generic plugin,
    // synthesized question, synthesized problem.
    let mut turn_tools = static_decls;
    turn_tools.extend(contributions.tools.iter().map(|t| t.decl.clone()));
    turn_tools.extend(contributions.questions.iter().map(|t| t.decl.clone()));
    turn_tools.extend(contributions.problems.iter().map(|t| t.decl.clone()));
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
    let turn_log = app
        .inner
        .runtime
        .lock()
        .unwrap()
        .get(chat_id)
        .and_then(|s| s.turn_log.clone());
    let plugin_tools: HashMap<String, PluginToolContribution> = contributions
        .tools
        .iter()
        .map(|t| (t.decl.name.clone(), t.clone()))
        .collect();
    let synth_questions: HashMap<String, SynthesizedQuestionTool> = contributions
        .questions
        .iter()
        .map(|t| (t.tool_name.clone(), t.clone()))
        .collect();
    let synth_problems: HashMap<String, SynthesizedProblemTool> = contributions
        .problems
        .iter()
        .map(|t| (t.tool_name.clone(), t.clone()))
        .collect();
    let handler = Arc::new(TurnHandler {
        app: app.clone(),
        chat_id: chat_id.to_string(),
        kind,
        plugin_tools,
        synth_questions,
        synth_problems,
        generations: turn_contributions.generations.clone(),
        plugin_poses: Mutex::new(HashMap::new()),
        model: model.clone(),
        ctx: Mutex::new(ctx),
        posed: Mutex::new(vec![]),
        steps: Mutex::new(vec![]),
        tentative_side: Mutex::new(initial_tentative),
        admitted_side: Mutex::new(HashSet::new()),
        pending_side_budget_error: Mutex::new(initial_pending),
        subscription_dispatched: Mutex::new(false),
        initial_side_entries: initial_entries.clone(),
        retry: is_retry,
        turn_log,
    });
    let passed_len = history.len() + prompt.as_ref().map(Vec::len).unwrap_or(0);
    let live_run_id = run_id.clone();
    let params = AgentRunParams {
        run_id,
        model,
        system_prompt,
        tools: turn_tools,
        messages: history,
        prompt,
        hooks: Hooks {
            finish_turn: true,
            prepare_arguments: true,
            context_updates: true,
            validate_context: true,
        },
        tool_execution: Some("parallel".into()),
        session_id: Some(chat_id.to_string()),
        // Teacher/prober/practice turns are not worker runs: no
        // admission wrapper (D2a protocol; TS wraps only worker runs).
        worker_concurrency: None,
        bypass_worker_admission: false,
        background: false,
    };
    // Register the live agent BEFORE the run (TS chat-handler.ts:826):
    // pending registry markers steer into this run's first boundary.
    crate::jobs::register_live_agent(
        app,
        chat_id,
        &live_run_id,
        allow_deferred,
        wake_steer_ids.as_ref(),
    );
    // Keep the sidecar's custom-key env in step with the effective key (the
    // spec on the pin authorizes its use; env.set is the fill-gap mirror).
    app.sync_custom_key_env().await;
    let result = app.inner.pi.run_agent(params, handler.clone()).await;

    // ── settlement ──
    let lock = app.chat_lock(chat_id);
    let _g = lock.lock().await;
    let mut record = app.load_chat(chat_id)?;
    let (new_messages, error, pi_threw) = match result {
        Ok(r) => {
            let new: Vec<Value> = r.messages.into_iter().skip(passed_len).collect();
            let failed = new
                .iter()
                .rev()
                .find(|m| messages::role(m) == "assistant")
                .and_then(|m| match m.get("stopReason").and_then(Value::as_str) {
                    Some("error") => Some(
                        m.get("errorMessage")
                            .and_then(Value::as_str)
                            .unwrap_or("The model request failed")
                            .to_string(),
                    ),
                    _ => None,
                });
            (
                new,
                failed.or(r.error_message.filter(|e| !e.is_empty() && e != "aborted")),
                false,
            )
        }
        Err(e) => (vec![], Some(AppError::Pi(e.to_string()).to_string()), true),
    };
    // Loop-level failure (TS ui-stream.ts:302-306): the error frame
    // rides the wire BEFORE settlement persists, with the handler's
    // generic masking (`onError`, chat-handler.ts:855-860 — Rust has
    // no chatgpt/subscription request cycles to special-case).
    if pi_threw {
        if let Some(log) = &handler.turn_log {
            log.record(json!({"type":"error","errorText":"An error occurred."}));
        }
    }
    // Settlement side filter (TS chat-handler.ts:883): only ADMITTED
    // tentative entries publish as delivery watermarks. Initial-call
    // entries rode within `passed_len`, so their admitted subset is
    // inserted explicitly before the new messages (run order); a
    // sidecar-level throw (no transcript) admits none of them.
    let tentative_side_ids = handler.tentative_side.lock().unwrap().clone();
    let admitted_side_ids = handler.admitted_side.lock().unwrap().clone();
    let new_messages: Vec<Value> = new_messages
        .into_iter()
        .filter(|m| match messages::id(m) {
            Some(id) => !tentative_side_ids.contains(id) || admitted_side_ids.contains(id),
            None => true,
        })
        .collect();
    let admitted_initial: Vec<Value> = if pi_threw {
        Vec::new()
    } else {
        handler
            .initial_side_entries
            .iter()
            .filter(|m| messages::id(m).is_some_and(|id| admitted_side_ids.contains(id)))
            .cloned()
            .collect()
    };
    let posed = handler.posed.lock().unwrap().clone();
    let mut first_assistant_id: Option<String> = None;
    let mut stamped: Vec<Value> = Vec::new();
    for mut m in new_messages {
        // Question placeholders are not persisted; the learner's answer becomes the result later.
        if messages::role(&m) == "toolResult" {
            let call_id = m
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let is_err = m.get("isError").and_then(Value::as_bool).unwrap_or(false);
            if !is_err && posed.iter().any(|p| p == call_id) {
                continue;
            }
        }
        // DD-2 belt-and-braces: the transcript never carries the
        // annotation (sidecar stamps copies only), but strip before
        // the canonical save so it can never persist from this seam.
        strip_usage_annotation_message(&mut m);
        stamp_id(&mut m);
        stamp_plugin_question_annotations(&mut m, &handler);
        if first_assistant_id.is_none() && messages::role(&m) == "assistant" {
            first_assistant_id = m.get("id").and_then(Value::as_str).map(str::to_string);
        }
        stamped.push(m);
    }
    let (plan, plan_changed, probe_done) = {
        let ctx = handler.ctx.lock().unwrap();
        (ctx.plan.clone(), ctx.plan_changed, ctx.probe_done)
    };
    // TS `persistMessages` (`src/server/turn-service.ts:82-87`): the
    // plan-block markers for this turn (ONE, for its last successful
    // plan_init) append AFTER the stamped messages, keyed against the
    // pre-turn record, with statuses derived over record + stamped.
    // The tree is the record's current tree — the plan tool already
    // saved it into the tool context during the turn.
    let blocks = {
        let pre = record.messages().to_vec();
        let tree = plan.clone().or_else(|| record.tree());
        plan_blocks_for(&pre, &stamped, tree.as_ref())
    };
    record.messages_mut().extend(admitted_initial);
    record.messages_mut().extend(stamped);
    record.messages_mut().extend(blocks);
    if plan_changed {
        if let Some(tree) = &plan {
            record.set_tree(tree);
        }
    }
    record.touch(now_iso());
    // TS `onFinish` order (chat-handler.ts:884-885, spec 03 §1.6):
    // persistTurn -> noteSteersDurable -> usage append. A save failure
    // is the `onSettleFailure` shape: reconcile steers against actual
    // durability (reloaded record), never replay input.
    let mut settle_failed = pi_threw;
    let mut run_error = error;
    let mut save_ok = true;
    let persisted: Vec<Value> = match save(app, &record) {
        Ok(()) => {
            let persisted = record.messages().to_vec();
            crate::jobs::note_steers_durable(app, chat_id, &persisted);
            persisted
        }
        Err(e) => {
            settle_failed = true;
            save_ok = false;
            if run_error.is_none() {
                run_error = Some(e.to_string());
            }
            app.load_chat(chat_id)
                .map(|r| r.messages().to_vec())
                .unwrap_or_default()
        }
    };
    // Usage-log append (idempotent per turn id), after the canonical
    // save and regardless of run error — TS `onFinish`
    // (chat-handler.ts:884-898): aborted steps were never collected,
    // earlier completed steps still append.
    let mut usage_failed = false;
    if !settle_failed || !pi_threw {
        let steps = std::mem::take(&mut *handler.steps.lock().unwrap());
        if let Some(entry) = turn_usage_entry(
            &turn_usage_id,
            &model_stamp,
            steps,
            first_assistant_id.as_deref(),
            now_iso(),
        ) {
            if let Err(e) = append_turn_usage_entry(&app.inner.chats, chat_id, entry) {
                settle_failed = true;
                usage_failed = true;
                if run_error.is_none() {
                    run_error = Some(e.to_string());
                }
            }
        }
    }
    // Dispatched gate (TS `!requestCycle || requestCycle.dispatched`,
    // chat-handler.ts:904,942): non-subscription runs always pass;
    // a subscription run that never dispatched skips both the
    // extraction trigger here and the settle kick in `spawn_turn`.
    let dispatched = !crate::jobs::is_subscription_provider(&handler.model.provider)
        || *handler.subscription_dispatched.lock().unwrap();
    // THE EXTRACTION TRIGGER (chat-handler.ts:904-909, turn-service.ts:
    // 109-139): after the canonical save + usage append, fire-and-forget
    // — never awaited here; every other gate (switch, practice,
    // threshold) lives inside `trigger_extraction`.
    if save_ok && !usage_failed && dispatched {
        crate::extraction::trigger_extraction(app, chat_id);
    }
    let handoff = run_error.is_none() && !settle_failed && probe_done && kind == AgentKind::Prober;
    let pending_side_budget_error = *handler.pending_side_budget_error.lock().unwrap();
    Ok(RunOutcome {
        persisted,
        probe_done: handoff,
        run_error,
        settle_failed,
        pending_side_budget_error,
        dispatched,
    })
}

fn dirs_home() -> std::path::PathBuf {
    std::env::var_os("HOME")
        .map(Into::into)
        .unwrap_or_else(|| std::path::PathBuf::from("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message_end(message: Value) -> Value {
        json!({"type": "message_end", "message": message})
    }

    // parity: learnharness/src/server/chat-handler.ts:605-608 —
    // spec spikes/subscription-cycle.md §3.3 (D57 scope half): the
    // prospective oversized refusal applies to subscription steers
    // ONLY; a BYOK oversized batch is not refused pre-claim and
    // flows into the turn's local budget rejection instead.
    #[test]
    fn prospective_wake_refusal_is_subscription_scoped() {
        for provider in ["chatgpt", "github-copilot-subscription", "xai-subscription"] {
            assert!(prospective_wake_refused(provider, true), "{provider}");
            assert!(!prospective_wake_refused(provider, false), "{provider}");
        }
        for provider in ["openai", "anthropic", "faux", "custom", "claude-code"] {
            assert!(!prospective_wake_refused(provider, true), "{provider}");
        }
    }

    // ─── submission image admission (E2) ──────────────────────────────
    // parity: learnharness/src/server/submission-images.ts:20-55,
    // tests/native-input-images.test.ts — spec 03 §1.3 step 10.

    fn png_bytes(width: u32, height: u32) -> Vec<u8> {
        use std::io::Cursor;
        let img = image::DynamicImage::ImageRgba8(image::ImageBuffer::from_pixel(
            width,
            height,
            image::Rgba([0x33, 0xaa, 0xdd, 255]),
        ));
        let mut out = Vec::new();
        img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        crc ^ 0xFFFF_FFFF
    }

    /// A valid PNG with an `acTL` chunk inserted after IHDR: sniffing
    /// declines it (animated), exactly the submission-images.ts:37 case.
    fn apng_bytes(width: u32, height: u32) -> Vec<u8> {
        let mut png = png_bytes(width, height);
        let mut chunk: Vec<u8> = Vec::new();
        chunk.extend_from_slice(&8u32.to_be_bytes()); // acTL data length
        chunk.extend_from_slice(b"acTL");
        chunk.extend_from_slice(&1u32.to_be_bytes()); // numFrames
        chunk.extend_from_slice(&0u32.to_be_bytes()); // numPlays
        let crc = crc32(&chunk[4..]);
        chunk.extend_from_slice(&crc.to_be_bytes());
        // 8-byte signature + 25-byte IHDR chunk.
        png.splice(33..33, chunk);
        png
    }

    fn image_of(bytes: &[u8], mime_type: &str) -> ImageContent {
        ImageContent::new(lh_media::b64_encode(bytes), mime_type)
    }

    fn vision_policy() -> SubmissionImagePolicy {
        SubmissionImagePolicy::new("test", "vision", true)
    }

    // parity: submission-images.ts:28 — text-only model refuses, input kept.
    #[test]
    fn prepare_refuses_images_for_text_only_model() {
        let policy = SubmissionImagePolicy::new("test", "text-only", false);
        let err = prepare_submission_images(&[image_of(&png_bytes(4, 4), "image/png")], &policy)
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "The selected model does not support images. Your input has been kept."
        );
        // Structural validation still runs first (TS order, :25-28):
        // a BMP block refuses structurally even for a text-only model.
        let bmp = ImageContent::new("Qk0=", "image/bmp");
        let err = prepare_submission_images(&[bmp], &policy).unwrap_err();
        assert_eq!(
            err.to_string(),
            "Submission images require PNG, JPEG, WebP or GIF native base64 image blocks"
        );
    }

    // parity: submission-images.ts:38-39 — sniffed type must equal the
    // declared type; canonical-padding-bits law (plugin-submissions.ts:104).
    #[test]
    fn prepare_rejects_sniff_mismatch_and_non_canonical_base64() {
        let policy = vision_policy();
        // PNG bytes declared JPEG.
        let err = prepare_submission_images(&[image_of(&png_bytes(4, 4), "image/jpeg")], &policy)
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "Submitted image bytes do not match their declared format"
        );
        // "AB==" has non-zero padding bits (structural phase).
        let bad = ImageContent::new("AB==", "image/png");
        let err = prepare_submission_images(&[bad], &policy).unwrap_err();
        assert_eq!(
            err.to_string(),
            "Submission image data must be canonical base64"
        );
    }

    // parity: submission-images.ts:37 — APNG signature accepted as png
    // even though the sniffer rejects animated PNG.
    #[test]
    fn prepare_accepts_apng_declared_png() {
        let apng = apng_bytes(4, 4);
        assert_eq!(lh_media::sniff_mime(&apng), None, "sniffer declines APNG");
        let prepared = prepare_submission_images(&[image_of(&apng, "image/png")], &vision_policy())
            .expect("APNG exception admits declared png");
        assert_eq!(prepared.len(), 1);
        assert_eq!(prepared[0].mime_type, "image/png");
    }

    // parity: submission-images.ts:44-52 — already-fit images pass through
    // byte-identical; undecodable bytes refuse with the kept-input error.
    #[test]
    fn prepare_passes_already_fit_bytes_through_and_refuses_undecodable() {
        let raw = png_bytes(4, 4);
        let prepared =
            prepare_submission_images(&[image_of(&raw, "image/png")], &vision_policy()).unwrap();
        assert_eq!(prepared[0].data, lh_media::b64_encode(&raw));
        assert_eq!(prepared[0].mime_type, "image/png");

        // Signature-only PNG (the native-input-images fixture data):
        // sniff exception passes, the processor cannot decode it.
        let sig_only = ImageContent::new("iVBORw0KGgo=", "image/png");
        let err = prepare_submission_images(&[sig_only], &vision_policy()).unwrap_err();
        assert_eq!(
            err.to_string(),
            "Could not prepare the submitted image. Your input has been kept."
        );
    }

    // parity: submission-images.ts:31,45 — the model resize envelope
    // shrinks oversize images (TS tests use a 2x2/2048 envelope).
    #[test]
    fn prepare_resizes_to_model_envelope() {
        let mut policy = vision_policy();
        policy.max_width = Some(2);
        policy.max_height = Some(2);
        policy.max_bytes = Some(2048);
        let prepared =
            prepare_submission_images(&[image_of(&png_bytes(24, 16), "image/png")], &policy)
                .unwrap();
        let bytes = lh_media::b64_decode(&prepared[0].data).unwrap();
        let decoded = image::load_from_memory(&bytes).unwrap();
        assert!(decoded.width() <= 2 && decoded.height() <= 2, "{decoded:?}");
    }

    // parity: submission-images.ts:12-16 policy derivation — catalog
    // input/inputLimits, faux + custom engine overrides (models.ts:225).
    #[test]
    fn submission_policy_derives_from_catalog_and_engine_overrides() {
        let spec = |provider: &str, id: &str| ModelSpec {
            provider: provider.to_string(),
            id: id.to_string(),
            thinking_level: None,
            faux: None,
            custom_provider: None,
        };
        let info = |input: &[&str], resize: Option<ModelImageResize>| ModelInfo {
            provider: "openrouter".into(),
            id: "m1".into(),
            name: None,
            api: None,
            reasoning: false,
            input: input.iter().map(|s| s.to_string()).collect(),
            context_window: None,
            max_tokens: None,
            thinking_levels: vec![],
            key_present: false,
            cost: None,
            input_limits: resize.map(|r| ModelInputLimits {
                images: Some(ModelImageLimits { resize: Some(r) }),
            }),
        };
        // Text-only catalog model: refuses.
        let p = submission_policy_from(&spec("openrouter", "m1"), Some(&info(&["text"], None)));
        assert!(!p.supports_image);
        assert_eq!(
            p.policy_key(),
            r#"["openrouter","m1",false,null,null,null,null]"#
        );
        // Vision catalog model with an envelope.
        let p = submission_policy_from(
            &spec("openrouter", "m1"),
            Some(&info(
                &["text", "image"],
                Some(ModelImageResize {
                    max_width: Some(1600),
                    max_height: Some(1700),
                    max_bytes: Some(2_000_000),
                    jpeg_quality: Some(85),
                }),
            )),
        );
        assert!(p.supports_image);
        assert_eq!(p.effective_max_width(), 1600);
        assert_eq!(
            p.policy_key(),
            r#"["openrouter","m1",true,1600,1700,2000000,85]"#
        );
        // Faux engine model: pi-ai faux input includes image.
        let p = submission_policy_from(&spec("faux", "faux"), None);
        assert!(p.supports_image);
        // Custom endpoint: permitImages override (models.ts:225-226).
        let p = submission_policy_from(&spec("custom", "m1"), Some(&info(&["text"], None)));
        assert!(p.supports_image);
        // Catalog miss: fail open with TS defaults (documented deviation).
        let p = submission_policy_from(&spec("openrouter", "m1"), None);
        assert!(p.supports_image);
        assert_eq!(p.effective_max_bytes_base64(), 4_718_592);
    }

    // parity: native-messages.ts:217-224 — labelled channel blocks +
    // details.images with empty channels omitted.
    #[test]
    fn apply_answer_images_shapes_tool_result_content() {
        let mut result = json!({
            "role": "toolResult",
            "content": [{"type": "text", "text": "compact"}],
            "details": {"kind": "ask"}
        });
        let img = image_of(&png_bytes(2, 2), "image/png");
        let channels = SubmissionImageChannels {
            answer: vec![img.clone()],
            thinking: vec![],
            reading_thinking: vec![img.clone()],
        };
        apply_answer_images(&mut result, &channels);
        let content = result["content"].as_array().unwrap();
        let types: Vec<&str> = content
            .iter()
            .map(|b| b["type"].as_str().unwrap())
            .collect();
        assert_eq!(types, ["text", "text", "image", "text", "image"]);
        assert_eq!(content[1]["text"], "Answer images:");
        assert_eq!(content[3]["text"], "Reading thinking images:");
        let details_images = &result["details"]["images"];
        assert!(
            details_images.get("thinking").is_none(),
            "empty channel omitted"
        );
        assert_eq!(details_images["answer"][0]["mimeType"], "image/png");
    }

    // ─── read image intercept shaping (E3b) ─────────────────────────
    // parity: learnharness/src/agent/tools/read.ts:129-141 +
    // src/agent/tool-execute.ts:162-175 — text block first (the
    // `Read image file [...]` line plus processor hints), image
    // block after on success; details null; omission is a text-only
    // success, never an error result.

    #[test]
    fn read_image_vision_result_passes_already_fit_bytes_with_read_line() {
        let raw = png_bytes(24, 16);
        let result = read_image_tool_result(&raw, "image/png", &vision_policy());
        assert!(!result.is_error);
        assert_eq!(result.details, Value::Null);
        assert_eq!(result.content.len(), 2);
        assert_eq!(
            result.content[0],
            json!({"type": "text", "text": "Read image file [image/png]"})
        );
        let keys: Vec<&str> = result.content[1]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, ["type", "data", "mimeType"]);
        assert_eq!(result.content[1]["mimeType"], "image/png");
        // Already-fit: the resize core's fast path is byte-identical.
        assert_eq!(result.content[1]["data"], lh_media::b64_encode(&raw));
    }

    #[test]
    fn read_image_result_carries_dimension_hint_when_resized() {
        let mut policy = vision_policy();
        policy.max_width = Some(96);
        policy.max_height = Some(64);
        let result = read_image_tool_result(&png_bytes(640, 320), "image/png", &policy);
        assert!(!result.is_error);
        let text = result.content[0]["text"].as_str().unwrap();
        assert!(
            text.starts_with(
                "Read image file [image/png]\n[Image: original 640x320, displayed at 96x48."
            ),
            "{text}"
        );
        assert_eq!(result.content[1]["type"], "image");
    }

    // parity: agent-image-paths.test.ts:155-166 — valid signature/IHDR,
    // missing pixel data: sniff succeeds, processing omits.
    #[test]
    fn read_image_corrupt_sniffed_image_omits_without_image_block() {
        let corrupt = png_bytes(24, 16)[..33].to_vec();
        assert_eq!(lh_media::sniff_mime(&corrupt), Some("image/png"));
        let result = read_image_tool_result(&corrupt, "image/png", &vision_policy());
        assert!(!result.is_error);
        assert_eq!(result.details, Value::Null);
        assert_eq!(
            result.content,
            vec![
                json!({"type": "text", "text": "Read image file [image/png]\n[Image omitted: could not be resized below the inline image size limit.]"})
            ]
        );
    }

    // parity: read.ts:135-137 note text (exact); agent-image-paths
    // .test.ts:168-175 non-vision case. The policy here is the E2
    // text-only derivation (submission_policy_from) — faux specs
    // always support images, so this path is unit-tested directly.
    #[test]
    fn read_image_nonvision_policy_appends_note_and_omits_block() {
        let policy = SubmissionImagePolicy::new("test", "text-only", false);
        let result = read_image_tool_result(&png_bytes(24, 16), "image/png", &policy);
        assert!(!result.is_error);
        assert_eq!(
            result.content,
            vec![
                json!({"type": "text", "text": "Read image file [image/png]\n[Current model does not support images. The image will be omitted from this request.]"})
            ]
        );
        // Corrupt + non-vision: omission line first, note appended last
        // (TS pushes the note onto whichever base note was built).
        let corrupt = png_bytes(24, 16)[..33].to_vec();
        let result = read_image_tool_result(&corrupt, "image/png", &policy);
        assert_eq!(
            result.content,
            vec![
                json!({"type": "text", "text": "Read image file [image/png]\n[Image omitted: could not be resized below the inline image size limit.]\n[Current model does not support images. The image will be omitted from this request.]"})
            ]
        );
    }

    // parity: chat-handler.ts:642-652 collector mapping — cacheWrite1h
    // and reasoning default to persisted 0 when Pi omits them.
    #[test]
    fn collector_maps_usage_field_by_field_with_zero_defaults() {
        let event = message_end(json!({
            "role": "assistant", "stopReason": "stop",
            "usage": {"input": 10, "output": 3, "cacheRead": 5, "cacheWrite": 7, "totalTokens": 25}
        }));
        let step = call_usage_from_message_end(&event).expect("step");
        assert_eq!(step.input_tokens, Some(10.0));
        assert_eq!(step.output_tokens, Some(3.0));
        assert_eq!(step.cache_read_tokens, Some(5.0));
        assert_eq!(step.cache_write_tokens, Some(7.0));
        assert_eq!(step.cache_write_1h_tokens, Some(0.0));
        assert_eq!(step.reasoning_tokens, Some(0.0));

        let reported = message_end(json!({
            "role": "assistant", "stopReason": "toolUse",
            "usage": {"input": 1, "output": 2, "cacheRead": 0, "cacheWrite": 9, "cacheWrite1h": 4, "reasoning": 6}
        }));
        let step = call_usage_from_message_end(&reported).expect("step");
        assert_eq!(step.cache_write_1h_tokens, Some(4.0));
        assert_eq!(step.reasoning_tokens, Some(6.0));
    }

    // parity: teacher-agent.ts:434-438 — only assistant message_end
    // events with usage collect; aborted calls never do.
    #[test]
    fn collector_skips_aborted_non_assistant_and_usageless_events() {
        let aborted = message_end(json!({
            "role": "assistant", "stopReason": "aborted",
            "usage": {"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0}
        }));
        assert_eq!(call_usage_from_message_end(&aborted), None);
        let user = message_end(json!({"role": "user", "usage": {"input": 1}}));
        assert_eq!(call_usage_from_message_end(&user), None);
        let no_usage = message_end(json!({"role": "assistant", "stopReason": "stop"}));
        assert_eq!(call_usage_from_message_end(&no_usage), None);
        let other_type = json!({"type": "message_update", "message": {"role": "assistant", "usage": {"input": 1}}});
        assert_eq!(call_usage_from_message_end(&other_type), None);
    }

    // parity: learnharness/src/agent/teacher-agent.ts:437 —
    // spec/spikes/subscription-cycle.md §5 DD-2 (S2c): the transient
    // `lhUsageAdmitted` annotation gates collection — explicit false
    // drops, explicit true admits, absent admits (BYOK never stamps).
    #[test]
    fn collector_gates_on_dd2_annotation() {
        let usage = json!({"input": 10, "output": 3, "cacheRead": 0, "cacheWrite": 0});
        let unadmitted = message_end(json!({
            "role": "assistant", "stopReason": "stop",
            "lhUsageAdmitted": false, "usage": usage.clone()
        }));
        assert_eq!(call_usage_from_message_end(&unadmitted), None);
        let admitted = message_end(json!({
            "role": "assistant", "stopReason": "stop",
            "lhUsageAdmitted": true, "usage": usage.clone()
        }));
        assert!(call_usage_from_message_end(&admitted).is_some());
        let absent = message_end(json!({
            "role": "assistant", "stopReason": "stop", "usage": usage
        }));
        assert!(call_usage_from_message_end(&absent).is_some());
        assert!(message_usage_admitted(&absent["message"]));
        assert!(!message_usage_admitted(&unadmitted["message"]));
        assert!(message_usage_admitted(&admitted["message"]));
    }

    // parity: learnharness/src/agent/subscription-request-cycle.ts:10 —
    // spec/spikes/subscription-cycle.md §5 DD-2: the annotation is
    // transient wire provenance, stripped at ingestion, never
    // persisted; every other field (usage included) is untouched.
    #[test]
    fn dd2_annotation_strips_without_touching_other_fields() {
        let mut event = message_end(json!({
            "role": "assistant", "stopReason": "stop", "id": "m1",
            "lhUsageAdmitted": false,
            "usage": {"input": 10, "output": 3, "cacheRead": 0, "cacheWrite": 0}
        }));
        strip_usage_annotation_event(&mut event);
        let message = &event["message"];
        assert!(message.get(LH_USAGE_ADMITTED_ANNOTATION).is_none());
        assert_eq!(message["usage"]["input"], 10);
        assert_eq!(message["id"], "m1");
        // Absent (BYOK) is a no-op byte-for-byte.
        let mut byok = message_end(json!({"role": "assistant", "usage": {"input": 1}}));
        let before = byok.clone();
        strip_usage_annotation_event(&mut byok);
        assert_eq!(byok, before);
    }

    // parity: learnharness/src/server/chat-handler.ts:684-688 —
    // spec/spikes/subscription-cycle.md §1.2 step 5 (S2c): commitStaged
    // durably saves the merged prefix before the callback returns;
    // a fresh store load (restart-simulated) sees the staged entries
    // and no annotation anywhere.
    #[tokio::test]
    async fn commit_staged_durable_persists_merged_prefix() {
        let (app, dir) = app_with_custom_files("{}", "{}").await;
        let chat_id = "chat_commit";
        let mut record = ChatRecord::new(chat_id.into(), "T".into(), "2026-01-01T00:00:00.000Z".into());
        record.messages_mut().push(json!({"id": "m_hist", "role": "user", "content": "hi"}));
        app.inner.chats.save(&record).unwrap();

        let merged = vec![
            json!({"id": "m_hist", "role": "user", "content": "hi"}),
            json!({"id": "steer_1", "role": "custom", "customType": "subagent-result",
                   "lhUsageAdmitted": false, "content": "done"}),
        ];
        commit_staged_durable(&app, chat_id, &merged).await.unwrap();

        let fresh = lh_store::ChatStore::new(&dir.path().join("data"))
            .load(chat_id)
            .expect("reload after commit")
            .expect("chat exists");
        let ids: Vec<&str> = fresh
            .messages()
            .iter()
            .filter_map(|m| m.get("id").and_then(Value::as_str))
            .collect();
        assert_eq!(ids, ["m_hist", "steer_1"]);
        for m in fresh.messages() {
            assert!(
                m.get(LH_USAGE_ADMITTED_ANNOTATION).is_none(),
                "annotation must never persist: {m}"
            );
        }
    }

    // parity: chat-handler.ts:889-898 append condition.
    #[test]
    fn usage_entry_requires_steps_and_a_first_assistant() {
        let steps = vec![CallUsage {
            input_tokens: Some(1.0),
            ..Default::default()
        }];
        assert_eq!(
            turn_usage_entry("turn_1", "faux:faux", vec![], Some("m1"), "at".into()),
            None
        );
        assert_eq!(
            turn_usage_entry("turn_1", "faux:faux", steps.clone(), None, "at".into()),
            None
        );
        let entry =
            turn_usage_entry("turn_1", "faux:faux", steps, Some("m1"), "at".into()).unwrap();
        assert_eq!(entry.id, "turn_1");
        assert_eq!(entry.message_id, "m1");
        assert_eq!(entry.model, "faux:faux");
        assert_eq!(entry.at, "at");
        assert_eq!(entry.steps.len(), 1);
    }

    // Duplicate settlement appends once: the store's per-id
    // idempotency is the same law TS relies on for replays
    // (chats.ts:160-167; lh-store tests pin the store itself).
    #[test]
    fn duplicate_settlement_does_not_double_append() {
        let dir = tempfile::tempdir().unwrap();
        let store = lh_store::ChatStore::new(dir.path());
        let record = ChatRecord::new("chat_dup".into(), "t".into(), now_iso());
        store.save(&record).unwrap();
        let entry = || TurnUsage {
            id: "turn_dup".into(),
            message_id: "m1".into(),
            at: "x".into(),
            model: "faux:faux".into(),
            steps: vec![CallUsage {
                input_tokens: Some(1.0),
                ..Default::default()
            }],
            extra: Default::default(),
        };
        assert!(append_turn_usage_entry(&store, "chat_dup", entry()).unwrap());
        assert!(!append_turn_usage_entry(&store, "chat_dup", entry()).unwrap());
        let saved = store.load("chat_dup").unwrap().unwrap();
        assert_eq!(saved.0["turns"].as_array().unwrap().len(), 1);
    }

    // parity: learnharness/src/core/plan-blocks.ts:75-95 +
    // native-messages.ts:286-299 + turn-service.ts:83-87 — ONE marker
    // per turn for the LAST successful plan_init not already emitted,
    // statuses derived over record + stamped turn messages.
    #[test]
    fn plan_blocks_for_emits_one_idempotent_marker_with_frozen_snapshot() {
        use lh_core::plan::{PlanEdge, PlanNode, PlanTree};
        let tree = PlanTree {
            nodes: vec![
                PlanNode {
                    id: "a".into(),
                    title: "Alpha".into(),
                    summary: None,
                },
                PlanNode {
                    id: "b".into(),
                    title: "Beta".into(),
                    summary: None,
                },
            ],
            edges: vec![PlanEdge {
                from: "a".into(),
                to: "b".into(),
            }],
            version: 1,
        };
        let result = |call: &str, ok: bool| {
            json!({"role": "toolResult", "toolCallId": call, "toolName": "plan_init",
                   "isError": false, "details": {"ok": ok, "tree": tree_json()}})
        };
        fn tree_json() -> Value {
            json!({"nodes": [{"id": "a", "title": "Alpha"}, {"id": "b", "title": "Beta"}],
                   "edges": [{"from": "a", "to": "b"}], "version": 1})
        }
        let record = vec![json!({
            "id": "pb_old", "role": "custom", "customType": "plan-block",
            "content": "", "display": true, "timestamp": 1,
            "details": {"planCallId": "call_old", "block": {
                "kind": "full", "at": "x", "current": null, "nodes": [], "edges": []}},
        })];
        let stamped = vec![
            result("call_old", true),
            result("call_new", true),
            result("call_bad", false),
            json!({"id": "m9", "role": "assistant", "timestamp": 9, "content": [
                {"type": "toolCall", "id": "call_quiz", "name": "quiz", "arguments": {"nodeId": "b"}},
            ]}),
        ];
        let blocks = plan_blocks_for(&record, &stamped, Some(&tree));
        assert_eq!(
            blocks.len(),
            1,
            "one marker for the turn's last unemitted plan_init"
        );
        let m = &blocks[0];
        assert_eq!(m["role"], "custom");
        assert_eq!(m["customType"], "plan-block");
        assert_eq!(m["content"], "");
        assert_eq!(m["display"], true);
        assert!(m["id"].as_str().unwrap().starts_with("msg_"));
        assert!(m["timestamp"].is_number());
        let details = m["details"].as_object().unwrap();
        let mut detail_keys: Vec<&str> = details.keys().map(String::as_str).collect();
        detail_keys.sort_unstable();
        assert_eq!(
            detail_keys,
            vec!["block", "planCallId"],
            "marker details keys exactly (native-messages.ts:296)"
        );
        assert_eq!(details["planCallId"], "call_new");
        let block = details["block"].as_object().unwrap();
        let mut block_keys: Vec<&str> = block.keys().map(String::as_str).collect();
        block_keys.sort_unstable();
        assert_eq!(
            block_keys,
            vec!["at", "current", "edges", "kind", "nodes"],
            "snapshot keys exactly (plan-blocks.ts:39-49)"
        );
        assert_eq!(block["kind"], "full");
        assert!(block["at"].as_str().unwrap().ends_with('Z'));
        assert_eq!(block["current"], "b", "the turn's later quiz tags position");
        assert_eq!(
            block["nodes"],
            json!([
                {"id": "a", "title": "Alpha", "status": "upcoming"},
                {"id": "b", "title": "Beta", "status": "current"},
            ])
        );
        assert_eq!(block["edges"], json!([{"from": "a", "to": "b"}]));

        // Idempotent: once the marker is in the record, no re-emission.
        let mut record2 = record.clone();
        record2.push(m.clone());
        assert!(plan_blocks_for(&record2, &stamped, Some(&tree)).is_empty());

        // Empty/absent tree emits nothing (plan-blocks.ts:81).
        let empty = PlanTree::default();
        assert!(plan_blocks_for(&record, &stamped, Some(&empty)).is_empty());
        assert!(plan_blocks_for(&record, &stamped, None).is_empty());
    }

    // parity: chat-handler.ts:744 promptSwitches from agent.prompts.
    #[test]
    fn prompt_switches_read_bool_entries_only() {
        let settings: lh_core::settings::Settings = serde_json::from_value(json!({
            "agent": {"prompts": {"teacher/10-voice.md": true, "shared/40-formatting.md": false, "bad": "yes", "num": 1}}
        }))
        .unwrap();
        let switches = prompt_switches_of(&settings);
        assert_eq!(switches.get("teacher/10-voice.md"), Some(&true));
        assert_eq!(switches.get("shared/40-formatting.md"), Some(&false));
        assert!(!switches.contains_key("bad"));
        assert!(!switches.contains_key("num"));
        let empty: lh_core::settings::Settings =
            serde_json::from_value(json!({"version": 1})).unwrap();
        assert!(prompt_switches_of(&empty).is_empty());
    }

    // ─── custom provider resolution (ready / not-ready) ───────────────────
    // parity: learnharness/src/server/custom-provider.ts:40-50 sync readiness,
    // custom-provider-auth.ts:18-33 authorization. Cases are written to be
    // independent of the test process's own CUSTOM_OPENAI_API_KEY env: the
    // ready cases are file-bound or keyless (env can only also-authorize a
    // matching binding), the not-ready cases fail binding match outright.

    const CUSTOM_BINDING_ID: &str = "0123456789abcdef0123456789abcdef";
    const CUSTOM_BASE: &str = "http://127.0.0.1:11434/v1";

    fn custom_settings(auth_mode: &str, binding_id: &str, models: Value) -> String {
        json!({
            "version": 1,
            "models": {"strong": {"model": {"provider": "custom", "id": "m1"}}},
            "customProvider": {
                "credentialBindingId": binding_id,
                "authMode": auth_mode,
                "baseUrl": CUSTOM_BASE,
                "models": models,
                "overrides": {"m1": {"context": 32768, "reasoning": true}},
                "manualModels": ["typed-1"]
            }
        })
        .to_string()
    }

    fn custom_auth(
        auth_mode: &str,
        binding_id: &str,
        file_key_base_url: Option<&str>,
        file_key: Option<&str>,
    ) -> String {
        let mut binding = json!({
            "version": 1, "id": binding_id, "baseUrl": CUSTOM_BASE, "authMode": auth_mode
        });
        if let Some(fkbu) = file_key_base_url {
            binding["fileKeyBaseUrl"] = json!(fkbu);
        }
        let mut auth = json!({
            "__learnharness_custom_provider_binding": binding.to_string()
        });
        if let Some(key) = file_key {
            auth["CUSTOM_OPENAI_API_KEY"] = json!(key);
        }
        auth.to_string()
    }

    async fn app_with_custom_files(
        settings_json: &str,
        auth_json: &str,
    ) -> (App, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("settings.json"), settings_json).unwrap();
        let auth_file = dir.path().join("auth.json");
        std::fs::write(&auth_file, auth_json).unwrap();
        let config = crate::app::AppConfig {
            data_dir: data,
            auth_file,
            sidecar: lh_pi_client::SidecarConfig::discover(),
            faux_scripts: None,
            job_faux_scripts: None,
            enable_compaction: true,
            enable_extraction: true,
            prepare_stages: None,
        };
        (App::start(config).await.expect("start"), dir)
    }

    // parity: custom-provider-auth.ts:31-33 (file source: fileKeyBaseUrl must
    // equal the configured baseUrl) + custom-provider.ts:46 readiness.
    #[tokio::test]
    async fn resolve_model_attaches_ready_custom_spec_file_key() {
        let settings = custom_settings(
            "apiKey",
            CUSTOM_BINDING_ID,
            json!([{"id": "m1", "image": true, "context": 128000}]),
        );
        let auth = custom_auth(
            "apiKey",
            CUSTOM_BINDING_ID,
            Some(CUSTOM_BASE),
            Some("file-key"),
        );
        let (app, _dir) = app_with_custom_files(&settings, &auth).await;
        let spec = resolve_model(&app, None).expect("ready custom slot resolves");
        assert_eq!(spec.provider, "custom");
        assert_eq!(spec.id, "m1");
        let custom = spec.custom_provider.clone().expect("spec attached");
        assert_eq!(custom.base_url, CUSTOM_BASE);
        assert!(!custom.keyless);
        assert_eq!(custom.api_key_env, "CUSTOM_OPENAI_API_KEY");
        assert_eq!(custom.models.len(), 1);
        assert_eq!(custom.models[0].id, "m1");
        assert_eq!(custom.models[0].image, Some(true));
        assert_eq!(custom.models[0].context, Some(128000));
        let pin = &custom.overrides["m1"];
        assert_eq!(pin.context, Some(32768));
        assert_eq!(pin.reasoning, Some(true));
        // The key value itself never rides the pin.
        assert!(!serde_json::to_string(&spec).unwrap().contains("file-key"));
    }

    #[tokio::test]
    async fn resolve_model_attaches_ready_custom_spec_keyless() {
        let settings = custom_settings("keyless", CUSTOM_BINDING_ID, json!([{"id": "m1"}]));
        let auth = custom_auth("keyless", CUSTOM_BINDING_ID, None, None);
        let (app, _dir) = app_with_custom_files(&settings, &auth).await;
        let spec = resolve_model(&app, None).expect("ready keyless slot resolves");
        let custom = spec.custom_provider.expect("spec attached");
        assert!(custom.keyless);
    }

    #[tokio::test]
    async fn resolve_model_refuses_custom_slot_when_not_ready() {
        let cases: Vec<(String, String, &str)> = vec![
            // Binding nonce mismatch.
            (
                custom_settings("apiKey", CUSTOM_BINDING_ID, json!([{"id": "m1"}])),
                custom_auth(
                    "apiKey",
                    "ffffffffffffffffffffffffffffffff",
                    Some(CUSTOM_BASE),
                    Some("file-key"),
                ),
                "binding id mismatch",
            ),
            // No binding record at all.
            (
                custom_settings("keyless", CUSTOM_BINDING_ID, json!([{"id": "m1"}])),
                json!({"OPENROUTER_API_KEY": "or"}).to_string(),
                "missing binding",
            ),
            // Ready config but an empty model list installs no provider.
            (
                custom_settings("keyless", CUSTOM_BINDING_ID, json!([])),
                custom_auth("keyless", CUSTOM_BINDING_ID, None, None),
                "empty models",
            ),
            // Mode in settings disagrees with the binding's mode.
            (
                custom_settings("keyless", CUSTOM_BINDING_ID, json!([{"id": "m1"}])),
                custom_auth(
                    "apiKey",
                    CUSTOM_BINDING_ID,
                    Some(CUSTOM_BASE),
                    Some("file-key"),
                ),
                "mode mismatch",
            ),
        ];
        for (settings, auth, label) in cases {
            let (app, _dir) = app_with_custom_files(&settings, &auth).await;
            let err = resolve_model(&app, None).expect_err(label);
            assert!(
                matches!(err, AppError::ModelsNotConfigured),
                "{label}: expected ModelsNotConfigured, got {err:?}"
            );
        }
    }
}
