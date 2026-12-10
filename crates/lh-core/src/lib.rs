//! LearnHarness domain types and pure logic.
//!
//! Mirrors `learnharness/src/core/`. No IO, no async, no UI. Every type that
//! maps a TS contract names its source file.

pub mod chat;
pub mod citations;
pub mod compaction;
pub mod content_reader;
pub mod coverage;
pub mod custom_provider_auth;
pub mod dictation;
pub mod dock_state;
pub mod graph;
pub mod graph_deletion;
pub mod graph_initial_layout;
pub mod ids;
pub mod jobs;
pub mod layout;
pub mod math_delims;
pub mod messages;
pub mod notes_limits;
pub mod pan_zoom;
pub mod plan;
pub mod plan_layout;
pub mod plugin_questions;
pub mod plugins;
pub mod question;
pub mod question_layout;
pub mod render_settings;
pub mod session_clusters;
pub mod session_markdown;
pub mod settings;
pub mod side_chat;
pub mod submission_images;
pub mod subscription;
pub mod tex_commands;
pub mod text_decode;
pub mod themes;
pub mod time;
pub mod title;
