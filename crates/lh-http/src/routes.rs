//! The H1+H2 route table: chats CRUD, the settled turn stream,
//! per-chat settings, artifact-ui, images, `POST /api/chat`
//! (subset), the events notification channel, and the H2
//! settings/models/keys/prompts/custom-provider/claude-code/search
//! surfaces. Mounted under `/api` by the lib routers
//! (`learnharness/app/api/**`, spec 03 Appendix A).

pub(crate) mod chat_post;
pub(crate) mod chats;
pub(crate) mod claude_code;
pub(crate) mod custom_provider;
pub(crate) mod events;
pub(crate) mod keys;
pub(crate) mod models;
pub(crate) mod settings;

use axum::routing::{get, post, put};
use axum::Router;

use crate::HttpState;

/// All routes, relative (the `/api` nest lives in `lib.rs`).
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
        // H2: settings/models/keys/custom-provider/claude-code/search.
        .route("/settings", get(settings::get_settings))
        .route("/settings/prompts", get(settings::get_prompts))
        .route(
            "/settings/prompts/{*segment}",
            put(settings::put_prompt).delete(settings::delete_prompt),
        )
        .route("/settings/{section}", put(settings::put_settings_section))
        .route("/models", get(models::get_models).post(models::post_models))
        .route("/keys", get(keys::get_keys))
        .route("/keys/{id}", put(keys::put_key).delete(keys::delete_key))
        .route(
            "/custom-provider",
            get(custom_provider::get_custom_provider)
                .post(custom_provider::post_custom_provider)
                .patch(custom_provider::patch_custom_provider)
                .delete(custom_provider::delete_custom_provider),
        )
        .route("/claude-code", get(claude_code::get_claude_code))
        .route("/search", get(settings::get_search))
        .with_state(state)
}
