//! The H1+H2+H3+H5 route table: chats CRUD, the settled turn stream,
//! per-chat settings, artifact-ui, images, `POST /api/chat`
//! (subset), the events notification channel, the H2
//! settings/models/keys/prompts/custom-provider/claude-code/search
//! surfaces, the H3 jobs/activity/graph surfaces, and the H5
//! chat extras (dismiss/steer/markdown/side-chats), dictation,
//! themes, subscriptions, and plugin transport. Mounted under
//! `/api` by the lib routers (`learnharness/app/api/**`, spec 03
//! Appendix A). Deferred: plugin-catalog + plugin
//! documents/markdown (D79/D80).

pub(crate) mod activity;
pub(crate) mod chat_extra;
pub(crate) mod chat_post;
pub(crate) mod chats;
pub(crate) mod claude_code;
pub(crate) mod custom_provider;
pub(crate) mod events;
pub(crate) mod graph;
pub(crate) mod graph_sources;
pub(crate) mod keys;
pub(crate) mod models;
pub(crate) mod plugins;
pub(crate) mod settings;
pub(crate) mod stt;
pub(crate) mod subscriptions;
pub(crate) mod themes;

use axum::routing::{delete, get, post, put};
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
        .route("/jobs", get(activity::get_jobs))
        .route("/activity", get(activity::get_activity))
        .route("/activity/abort", post(activity::post_activity_abort))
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
        // H3: jobs/activity (above) + graph read/mutate surfaces.
        .route("/graph", get(graph::get_graph))
        .route("/graph/costs", get(graph::get_graph_costs))
        .route("/graph/status", get(graph::get_graph_status))
        .route("/graph/positions", put(graph::put_graph_positions))
        .route(
            "/graph/render-settings",
            get(graph::get_graph_render_settings).put(graph::put_graph_render_settings),
        )
        .route("/graph/nodes/{id}", delete(graph::delete_graph_node))
        .route(
            "/graph/coverage/extract",
            post(graph::post_graph_coverage_extract),
        )
        .route(
            "/graph/sources",
            get(graph_sources::get_sources)
                .post(graph_sources::post_sources)
                .delete(graph_sources::delete_sources),
        )
        .route(
            "/graph/sources/folders/{id}",
            delete(graph_sources::delete_folder),
        )
        .route("/graph/import", post(graph_sources::post_import))
        // H5: chat extras (dismiss/steer/markdown/side-chats).
        .route("/chats/{id}/dismiss", post(chat_extra::post_dismiss))
        .route("/chats/{id}/steer", post(chat_extra::post_steer))
        .route("/chats/{id}/markdown", get(chat_extra::get_markdown))
        .route(
            "/chats/{id}/side-chats",
            get(chat_extra::get_side_chats).post(chat_extra::post_side_chat),
        )
        .route(
            "/chats/{id}/side-chats/{threadId}",
            get(chat_extra::get_side_chat).patch(chat_extra::patch_side_chat),
        )
        .route(
            "/chats/{id}/side-chats/{threadId}/stop",
            post(chat_extra::post_stop_side_chat),
        )
        // H5: dictation (STT).
        .route("/stt/token", get(stt::get_token))
        .route(
            "/stt/custom-key",
            get(stt::get_custom_key)
                .put(stt::put_custom_key)
                .delete(stt::delete_custom_key),
        )
        .route("/stt/local", get(stt::get_local))
        .route(
            "/stt/local/model",
            post(stt::post_local_model).delete(stt::delete_local_model),
        )
        .route("/stt/transcribe/{engine}", post(stt::post_transcribe))
        // H5: themes / subscriptions / plugins. The community
        // plugin-catalog and plugin documents/markdown routes are
        // deferred (deviations D79/D80).
        .route(
            "/themes",
            get(themes::get_themes).post(themes::create_theme),
        )
        .route("/themes/{id}", delete(themes::delete_theme))
        .route(
            "/subscriptions",
            get(subscriptions::get_subscriptions).post(subscriptions::post_subscriptions),
        )
        .route(
            "/subscriptions/browser",
            get(subscriptions::get_subscription_browser)
                .post(subscriptions::post_subscription_browser),
        )
        .route(
            "/plugins",
            get(plugins::get_plugins)
                .post(plugins::post_plugins)
                .put(plugins::put_plugins),
        )
        .route("/plugins/{id}", put(plugins::put_plugin))
        .route("/plugins/{id}/call", post(plugins::post_plugin_call))
        .route(
            "/plugins/{id}/assets/{*file}",
            get(plugins::get_plugin_asset),
        )
        .with_state(state)
}
