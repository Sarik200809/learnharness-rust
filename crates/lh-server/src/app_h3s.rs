//! Source-directory `change()`: the organization-action door behind
//! `POST /api/graph/sources`. parity:
//! `learnharness/src/server/source-organization.ts:29-53` (`change()`)
//! over `parseOrganizationAction` / `applyOrganizationAction`
//! (`src/core/source-organization.ts:92-135`), spec 03 Appendix A,
//! spec 04 §2.17. This discharges the `change()` half deferred in
//! D47 (the read half is [`App::source_directory`]).

use lh_store::StoreError;

/// Re-exported so `lh-http` (which does not depend on `lh-store`
/// directly) can name the directory entry types `App` returns.
pub use lh_store::source_organization::{
    OrganizationAction, SourceDirectory, SourceEntry, SourceEntryKind,
};
use serde_json::Value;

use crate::app::{App, AppEvent};

/// The `change()` failure channel. TS: `SourceOrganizationInputError`
/// (`server/source-organization.ts:11`) — parse/validation refusals the
/// route maps to 400 `{error}` — vs every other throw (directory read,
/// store write, chat rename), which the route maps to its generic 500.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceChangeError {
    /// TS `SourceOrganizationInputError(message)`.
    Input(String),
    /// Any other failure; the route answers its generic 500 text.
    Other(String),
}

impl std::fmt::Display for SourceChangeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SourceChangeError::Input(message) | SourceChangeError::Other(message) => {
                f.write_str(message)
            }
        }
    }
}

impl std::error::Error for SourceChangeError {}

/// One successful `change()`: the fresh directory plus, for
/// `create-folder`, the minted folder id. TS:
/// `SourceDirectory & {createdFolderId?}` (`source-organization.ts:52`).
#[derive(Debug, Clone, PartialEq)]
pub struct SourceChangeOutcome {
    pub directory: lh_store::source_organization::SourceDirectory,
    pub created_folder_id: Option<String>,
}

fn map_store(e: StoreError) -> SourceChangeError {
    match e {
        StoreError::InvalidSourceOrganizationAction(message) => SourceChangeError::Input(message),
        other => SourceChangeError::Other(other.to_string()),
    }
}

impl App {
    /// Apply one organization action and return the fresh directory.
    /// parity: `sourceDirectory.change(raw)`
    /// (`server/source-organization.ts:29-53`):
    /// 1. `parseOrganizationAction` — failures become `Input` (400).
    /// 2. Read the directory; `rename-source` checks the entry
    ///    (missing/gone → `Input("Source no longer exists.")`), chat
    ///    renames route to [`App::rename_chat`] (which emits
    ///    `chats-changed`, as TS `chatStore.renameChat` does at
    ///    `store/chats.ts:202`).
    /// 3. Every other action (and the notes `rename-source` placement
    ///    branch) goes through the store's locked
    ///    `apply_action` read-modify-write — TS's
    ///    `applyOrganizationAction` + `sourceOrganizationStore.write`
    ///    (`core/source-organization.ts:110-135`,
    ///    `server/source-organization.ts:40-50`); action refusals are
    ///    `Input`, store failures are `Other`.
    /// 4. Re-read and return, with `createdFolderId` for a create.
    ///
    /// TS's store write emits `sources-changed`
    /// (`store/source-organization.ts:28`) after every organization
    /// write; the apply path below emits [`AppEvent::SourcesChanged`]
    /// at the same moment. The chat `rename-source` branch writes no
    /// organization (TS `renameChat` only), so it emits nothing here
    /// beyond `rename_chat`'s own `chats-changed`.
    pub async fn source_directory_change(
        &self,
        raw: &Value,
    ) -> Result<SourceChangeOutcome, SourceChangeError> {
        let action =
            lh_store::source_organization::parse_organization_action(raw).map_err(map_store)?;
        let directory = self.source_directory().map_err(SourceChangeError::Other)?;
        if let OrganizationAction::RenameSource { id, name } = &action {
            let entry = directory.sources.iter().find(|s| &s.id == id);
            match entry {
                Some(entry) if entry.kind == SourceEntryKind::Chat => {
                    self.rename_chat(id, name)
                        .await
                        .map_err(|e| SourceChangeError::Other(e.to_string()))?;
                    let fresh = self.source_directory().map_err(SourceChangeError::Other)?;
                    return Ok(SourceChangeOutcome {
                        directory: fresh,
                        created_folder_id: None,
                    });
                }
                Some(entry) if entry.kind == SourceEntryKind::Notes => {}
                _ => return Err(SourceChangeError::Input("Source no longer exists.".into())),
            }
        }
        let source_ids: Vec<String> = directory.sources.iter().map(|s| s.id.clone()).collect();
        let (_next, created_folder_id) = self
            .inner
            .source_organization
            .apply_action(raw, &source_ids)
            .map_err(map_store)?;
        // parity: store/source-organization.ts:28 — the write above is
        // TS's `sourceOrganizationStore.write`, which emits post-write.
        self.emit(AppEvent::SourcesChanged);
        let fresh = self.source_directory().map_err(SourceChangeError::Other)?;
        Ok(SourceChangeOutcome {
            directory: fresh,
            created_folder_id,
        })
    }

    /// The TS DELETE routes' `finally` emits, in TS order:
    /// `sources-changed` + `chats-changed` + `activity-changed`
    /// (`app/api/graph/sources/route.ts:18`,
    /// `.../folders/[id]/route.ts:22`). Runs on every path through
    /// the lh-http DELETE handlers, success or failure.
    pub fn emit_deletion_finally_events(&self) {
        self.emit(AppEvent::SourcesChanged);
        self.emit(AppEvent::ChatsChanged);
        self.emit(AppEvent::ActivityChanged);
    }
}
