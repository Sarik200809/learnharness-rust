//! The H1 route table: chats CRUD, the settled turn stream, per-chat
//! settings, artifact-ui, images, `POST /api/chat` (subset), and the
//! events notification channel. Mounted under `/api` by the lib
//! routers (`learnharness/app/api/**`, spec 03 Appendix A).

pub(crate) mod chat_post;
pub(crate) mod chats;
pub(crate) mod events;

use axum::routing::{get, post, put};
use axum::Router;

use crate::HttpState;

/// All H1 routes, relative (the `/api` nest lives in `lib.rs`).
pub fn api_routes(state: HttpState) -> Router {
    Router::new()
        .route("/chats", get(chats::list_chats).post(chats::create_chat))
        .route(
            "/chats/{id}",
            get(chats::get_chat)
                .put(chats::rename_chat)
                .delete(chats::delete_chat),
        )
        .route("/chats/{id}/settings", put(chats::put_chat_settings))
        .route("/chats/{id}/images/{snapshotId}", get(chats::get_image))
        .route("/chats/{id}/artifact-ui", post(chats::post_artifact_ui))
        .route("/chats/{id}/stream", get(chats::get_stream))
        .route("/chat", post(chat_post::post_chat))
        .route("/events", get(events::get_events))
        .with_state(state)
}
