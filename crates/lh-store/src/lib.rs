//! Filesystem adapters. See spec/01-data-and-storage.md.
//!
//! Mirrors `learnharness/src/store/` and the data-location part of
//! `learnharness/config.ts`. Every file written here must be byte-identical to
//! what the TS app writes.

mod atomic;
pub mod auth;
pub mod auth_keys;
pub mod chats;
mod error;
pub mod graph;
pub mod jobs;
pub mod json;
pub mod paths;
pub mod plugin_agent_records;
pub mod plugin_data_paths;
pub mod plugin_task_records;
pub mod plugins_state;
pub mod settings;
pub mod source_organization;
pub mod themes;

pub use atomic::write_json_atomic;
pub use auth::AuthStore;
pub use chats::ChatStore;
pub use error::StoreError;
pub use graph::{GraphStore, LedgerKind};
pub use jobs::JobStore;
pub use json::{parse_ts_json, to_ts_json, to_ts_json_compact};
pub use paths::Paths;
pub use plugin_agent_records::{PluginAgentRecord, PluginAgentStore};
pub use plugin_data_paths::{
    safe_plugin_data_directory, CorePluginDataLocation, PluginDataOrigin,
};
pub use plugin_task_records::PluginTaskRecord;
pub use plugin_task_records::PluginTaskStore;
pub use plugins_state::{read_plugins_state, write_plugins_state, PluginsStateStore};
pub use settings::SettingsStore;
pub use source_organization::SourceOrganizationStore;
pub use themes::ThemeStore;
