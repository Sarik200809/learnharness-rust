//! `GET /api/events` — the SSE notification channel.
//! parity: `app/api/events/route.ts` + `eventsResponse`
//! (`src/server/events-stream.ts:30-81`): `event: <type>\ndata: <payload>`
//! frames, `: ping` every 25s, ui-stream headers. Mapping from
//! `AppEvent` (H1 design): `Streaming`/`Updated` drop (no TS
//! equivalent on this bus), `TurnSettled` drops its error,
//! `ExtractionChanged` and `ActivityChanged` speak
//! `activity-changed {}`, `RecordChanged` speaks
//! `record-changed {chatId}` at its TS-parity emission sites only,
//! `SourcesChanged` speaks `sources-changed {}`; a lagged or
//! closed broadcast ends the stream (the client resyncs on reconnect).

use axum::extract::State;
use axum::http::{header, HeaderValue};
use axum::response::{sse::Event, IntoResponse, Response, Sse};
use lh_server::AppEvent;
use serde_json::json;

use crate::HttpState;

fn map_app_event(event: &AppEvent) -> Option<(&'static str, String)> {
    let (type_name, payload) = match event {
        AppEvent::ChatsChanged => ("chats-changed", json!({})),
        AppEvent::TurnStarted { chat_id } => ("turn-started", json!({ "chatId": chat_id })),
        AppEvent::TurnSettled { chat_id, .. } => ("turn-settled", json!({ "chatId": chat_id })),
        AppEvent::CompactionChanged { chat_id, running } => (
            "compaction-changed",
            json!({ "chatId": chat_id, "running": running }),
        ),
        AppEvent::JobsChanged { chat_id } => ("jobs-changed", json!({ "chatId": chat_id })),
        AppEvent::ExtractionChanged { .. } => ("activity-changed", json!({})),
        AppEvent::ActivityChanged => ("activity-changed", json!({})),
        AppEvent::RecordChanged { chat_id } => ("record-changed", json!({ "chatId": chat_id })),
        AppEvent::SourcesChanged => ("sources-changed", json!({})),
        AppEvent::SideChatsChanged { chat_id } => {
            ("side-chats-changed", json!({ "chatId": chat_id }))
        }
        AppEvent::Streaming { .. } | AppEvent::Updated { .. } => return None,
    };
    let payload = serde_json::to_string(&payload).ok()?;
    Some((type_name, payload))
}

/// `GET /api/events`.
pub async fn get_events(State(state): State<HttpState>) -> Response {
    let rx = state.app.subscribe();
    // Dropped variants continue the loop; lag/close ends the stream.
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(event) => {
                    if let Some((type_name, payload)) = map_app_event(&event) {
                        let frame = Event::default().event(type_name).data(payload);
                        return Some((Ok::<_, std::convert::Infallible>(frame), rx));
                    }
                }
                Err(_) => return None,
            }
        }
    });
    let mut response = Sse::new(stream)
        .keep_alive(
            axum::response::sse::KeepAlive::new()
                .interval(state.ping_interval)
                .text("ping"),
        )
        .into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-transform"),
    );
    response.headers_mut().insert(
        axum::http::HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::map_app_event;
    use lh_server::AppEvent;

    // parity: learnharness/src/core/events.ts:21,25,31 — bus names and
    // payloads for the D84/D89 variants; Streaming/Updated stay dropped.
    #[test]
    fn new_variants_map_to_ts_bus_names() {
        assert_eq!(
            map_app_event(&AppEvent::RecordChanged {
                chat_id: "chat_1".into(),
            }),
            Some(("record-changed", r#"{"chatId":"chat_1"}"#.to_string()))
        );
        assert_eq!(
            map_app_event(&AppEvent::SourcesChanged),
            Some(("sources-changed", "{}".to_string()))
        );
        assert_eq!(
            map_app_event(&AppEvent::ActivityChanged),
            Some(("activity-changed", "{}".to_string()))
        );
        // Extraction sites keep speaking activity-changed (no double-emit
        // change); Updated/Streaming remain dropped on this bus.
        assert_eq!(
            map_app_event(&AppEvent::ExtractionChanged {
                chat_id: "chat_1".into(),
                running: true,
            }),
            Some(("activity-changed", "{}".to_string()))
        );
        assert_eq!(
            map_app_event(&AppEvent::Updated {
                chat_id: "chat_1".into(),
            }),
            None
        );
        assert_eq!(
            map_app_event(&AppEvent::Streaming {
                chat_id: "chat_1".into(),
                text: "hi".into(),
            }),
            None
        );
    }
}
