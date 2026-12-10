//! `POST /api/chat` — the input-event subset (text / answer / retry).
//! parity: `app/api/chat/route.ts` → `handleChatRequest`
//! (`src/server/chat-handler.ts:201-224`) + `parseChatInput`
//! (`src/core/input-events.ts:222-288`).
//!
//! H4: dispatch goes through `App::handle_chat_input`; the
//! sibling-answer case (answering one of several pending questions
//! leaves the turn open, chat-handler.ts:565-573) answers the SSE
//! `settledTurnResponse` terminal instead of `{ok:true}`. The
//! remaining input kinds (continue/thinking/next/retry-question/
//! plugin-*) still refuse with the parse layer's
//! `unknown input type: …` wording (400) until they have dispatchers.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use lh_core::question::QuestionAnswer;
use lh_core::submission_images::{
    validate_submission_image_array, ImageContent, SubmissionImageChannels,
};
use serde_json::{json, Map, Value};

use lh_server::{ChatInput, ChatInputOutcome};

use crate::body::parse_json_body_strict;
use crate::error::{err, from_app_error};
use crate::routes::chats::settled_turn_response;
use crate::HttpState;

/// JS `String(value)` for the `unknown input type` message
/// (`input-events.ts:286`).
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

fn number_as_u64(value: &Value) -> Option<u64> {
    if let Some(n) = value.as_u64() {
        return Some(n);
    }
    let f = value.as_f64()?;
    if f.is_finite() && f.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&f) {
        Some(f as u64)
    } else {
        None
    }
}

/// TS `parsePluginQuestionOccurrence` shape law
/// (`input-events.ts:194-199`).
fn occurrence_valid(value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    let non_empty = |key: &str| {
        obj.get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    };
    non_empty("messageId")
        && non_empty("toolCallId")
        && non_empty("toolName")
        && obj.get("contentIndex").and_then(number_as_u64).is_some()
}

/// TS `preparePluginSubmissionImages` (`plugin-submissions.ts:119-129`)
/// over the Rust structural validator: unknown channel keys refuse,
/// each named channel must be an image array, empties are omitted.
fn parse_image_channels(value: &Value) -> Result<SubmissionImageChannels, String> {
    let Some(obj) = value.as_object() else {
        return Err("Submission must contain objects".to_string());
    };
    if obj
        .keys()
        .any(|k| !matches!(k.as_str(), "answer" | "thinking" | "readingThinking"))
    {
        return Err("Unexpected or missing submission fields".to_string());
    }
    let mut channels = SubmissionImageChannels::default();
    for (key, target) in [
        ("answer", &mut channels.answer),
        ("thinking", &mut channels.thinking),
        ("readingThinking", &mut channels.reading_thinking),
    ] {
        if let Some(images) = obj.get(key) {
            *target = validate_submission_image_array(images)?;
        }
    }
    Ok(channels)
}

/// The graded-answer fields off the wire object (unknown keys ride
/// nowhere — the in-process `QuestionAnswer` is the typed shape).
fn parse_question_answer(value: &Value) -> QuestionAnswer {
    let empty = Map::new();
    let obj = value.as_object().unwrap_or(&empty);
    let text_of = |key: &str| obj.get(key).and_then(Value::as_str).map(str::to_string);
    QuestionAnswer {
        selected: obj
            .get("selected")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|v| number_as_u64(v).map(|n| n as usize))
                    .collect()
            })
            .unwrap_or_default(),
        text: text_of("text"),
        thinking: text_of("thinking"),
        reading_thinking: text_of("readingThinking"),
        confidence: obj
            .get("confidence")
            .and_then(number_as_u64)
            .and_then(|n| u8::try_from(n).ok()),
        dont_know: obj
            .get("dontKnow")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        dismissed: obj
            .get("dismissed")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

/// `POST /api/chat`. Failure order mirrors TS: invalid JSON (400) →
/// empty chatId (404 `Unknown chat`) → input parse (400s) → dispatch
/// (404 `Unknown chat` / 409 busy / 503 envelopes / 400 `Invalid`).
pub async fn post_chat(State(state): State<HttpState>, body: Bytes) -> Response {
    let Some(value) = parse_json_body_strict(&body) else {
        return err(StatusCode::BAD_REQUEST, "Invalid JSON body");
    };
    let chat_id = value
        .get("chatId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let Some(chat_id) = chat_id else {
        return err(StatusCode::NOT_FOUND, "Unknown chat");
    };
    let chat_id = chat_id.to_string();
    let input = value.get("input");
    // TS `typeof input === "object"` — arrays pass the object check
    // and fall to `unknown input type: undefined` below.
    let is_object_like = matches!(input, Some(Value::Object(_)) | Some(Value::Array(_)));
    if !is_object_like {
        return err(StatusCode::BAD_REQUEST, "input must be an object");
    }
    let input_obj: Map<String, Value> = input
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let type_str = input_obj.get("type").and_then(Value::as_str);
    let dispatch: Result<ChatInput, lh_server::AppError> = match type_str {
        Some("text") => {
            // Images parse before the text law (input-events.ts:242-248).
            let mut images: Vec<ImageContent> = Vec::new();
            if let Some(images_value) = input_obj.get("images") {
                match validate_submission_image_array(images_value) {
                    Ok(parsed) => images = parsed,
                    Err(message) => {
                        return err(StatusCode::BAD_REQUEST, &message);
                    }
                }
            }
            let has_images = !images.is_empty();
            let text = input_obj.get("text").and_then(Value::as_str);
            match text {
                Some(text) if !text.trim().is_empty() || has_images => Ok(ChatInput::Text {
                    text: text.to_string(),
                    images,
                }),
                _ => {
                    return err(
                        StatusCode::BAD_REQUEST,
                        "text input requires non-empty text or images",
                    )
                }
            }
        }
        Some("answer") => {
            let tool_call_id = input_obj
                .get("toolCallId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let Some(tool_call_id) = tool_call_id else {
                return err(StatusCode::BAD_REQUEST, "answer input requires toolCallId");
            };
            let tool_call_id = tool_call_id.to_string();
            let answer_value = input_obj.get("answer");
            let answer_is_object =
                matches!(answer_value, Some(Value::Object(_)) | Some(Value::Array(_)));
            if !answer_is_object {
                return err(
                    StatusCode::BAD_REQUEST,
                    "answer input requires the graded answer object",
                );
            }
            let answer_value = answer_value.cloned().unwrap_or(Value::Null);
            let mut channels = SubmissionImageChannels::default();
            if let Some(images_value) = answer_value.get("images") {
                match parse_image_channels(images_value) {
                    Ok(parsed) => channels = parsed,
                    Err(message) => {
                        return err(StatusCode::BAD_REQUEST, &message);
                    }
                }
            }
            // Occurrence law (input-events.ts:215-219,258).
            if let Some(occurrence) = input_obj.get("occurrence") {
                if !occurrence_valid(occurrence) {
                    return err(
                        StatusCode::BAD_REQUEST,
                        "Plugin question input requires an exact occurrence",
                    );
                }
            } else if !channels.is_empty() {
                return err(
                    StatusCode::BAD_REQUEST,
                    "Image-bearing submissions require an exact occurrence",
                );
            }
            Ok(ChatInput::Answer {
                tool_call_id,
                answer: parse_question_answer(&answer_value),
                images: channels,
            })
        }
        Some("retry") => Ok(ChatInput::Retry),
        _ => {
            return err(
                StatusCode::BAD_REQUEST,
                &format!("unknown input type: {}", js_string(input_obj.get("type"))),
            )
        }
    };
    let input = match dispatch {
        Ok(input) => input,
        Err(e) => return from_app_error(&e, "Unknown chat"),
    };
    // Started → ack `{ok:true}` (chat-handler.ts:987); the sibling
    // no-turn case → the settled terminal with NO chat-scoped
    // failure notice (`settledTurnResponse()`, :573).
    match state.app.handle_chat_input(&chat_id, input).await {
        Ok(ChatInputOutcome::Started) => {
            (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
        }
        Ok(ChatInputOutcome::SettledNoTurn) => settled_turn_response(None),
        Err(e) => from_app_error(&e, "Unknown chat"),
    }
}
