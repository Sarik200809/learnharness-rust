//! Store errors.

use std::io;
use std::path::PathBuf;

/// What a store operation can fail with.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// TS: `chatFile` in `src/store/chats.ts`.
    #[error("Invalid chat id: {0}")]
    InvalidChatId(String),
    /// TS: `jobFile` in `src/store/jobs.ts`.
    #[error("Invalid job id: {0}")]
    InvalidJobId(String),
    /// TS: `Chat not found: <id>` (`src/store/chats.ts`).
    #[error("Chat not found: {0}")]
    NotFound(String),
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    /// A typed record could not be serialized for storage. Not reachable for
    /// the plain-data types this crate writes; kept honest over panicking.
    #[error("could not serialize record: {0}")]
    Serialize(String),
    /// TS: `AuthStorageError` (`src/store/auth.ts`). Deliberately carries no
    /// file contents, location or filesystem message.
    #[error("Authorization storage unavailable")]
    AuthStorage { kind: Option<io::ErrorKind> },
    /// TS: `saveImageSnapshot` identity check (`src/store/chats.ts:144-146`).
    #[error("Invalid image snapshot identity")]
    InvalidSnapshot,
    /// TS: `assertOrdinaryVar` (`src/store/auth.ts`).
    #[error("Use the custom endpoint editor")]
    ReservedAuthVar,
    /// TS: `assertGraphFormat` (`src/store/graph-format.ts:48-51`) — the
    /// exact refusal wording for a newer-stamped graph data dir.
    #[error(
        "Graph data is stamped with format version {0}, but this build understands only 1. \
         The app is older than its data — upgrade the app before touching the knowledge map."
    )]
    GraphFormatVersion(i64),
    /// TS `parseSourceOrganization` (`src/core/source-organization.ts:72`):
    /// the one refusal for corrupt, malformed or newer organization data.
    #[error(
        "Could not read source organization. Its data is invalid or newer than this app."
    )]
    InvalidSourceOrganization,
    /// A `parseOrganizationAction` / `applyOrganizationAction` refusal
    /// (`src/core/source-organization.ts:92-135`); the message is the
    /// exact TS wording, carried verbatim.
    #[error("{0}")]
    InvalidSourceOrganizationAction(String),
    /// A corrupt or unsupported plugin record/state file. The message is
    /// the exact TS wording, carried verbatim: e.g. `Corrupt or
    /// unsupported plugin task record: <id>` and `Corrupt plugin task
    /// JSON: <id>` (`src/store/plugin-task-records.ts:15,71`),
    /// `Invalid plugin agent record: <id>` /
    /// `Unable to read plugin agent record <id>`
    /// (`src/store/plugin-agent-records.ts:19,45`), and the
    /// `plugins-state.json` refusals (`src/server/plugin-host.ts:121-132`).
    /// Corrupt plugin data is never silently skipped or reset.
    #[error("{0}")]
    Corrupt(String),
    /// Any other verbatim plugin-store refusal: invalid plugin/task/agent
    /// identifiers, unsafe data directories and files, duplicate task
    /// request identities, identity mismatches
    /// (`src/store/plugin-data-paths.ts:10,24,27`,
    /// `src/store/plugin-task-records.ts:54,58,67,146,150`,
    /// `src/store/plugin-agent-records.ts:8`). The message is the exact
    /// TS wording, carried verbatim.
    #[error("{0}")]
    InvalidPlugin(String),
}

impl StoreError {
    pub(crate) fn io(path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}
