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
}

impl StoreError {
    pub(crate) fn io(path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}
