//! `<data>/plugins-state.json`: persisted plugin enable choices and
//! catalog provenance. TS: `readState`/`writeState`
//! (`src/server/plugin-host.ts:117-145`), state file at
//! `<plugins dir>/../plugins-state.json` (:201). The record shape and
//! validation live in `lh_core::plugins::PluginsState`; this module owns
//! only the file. Spec 01 §2.11, spec 05 §2.1.
//!
//! Byte laws: writes are compact `JSON.stringify(state)` with **no
//! trailing newline**, temp file `<file>.<uuid>.tmp` at mode 0600, fsync
//! before rename (:138-145). An absent file reads as the default state;
//! an unsafe or unparseable file throws — it is never reset.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use lh_core::plugins::PluginsState;

use crate::atomic::{create_parent, write_text_atomic};
use crate::error::StoreError;
use crate::json::{parse_ts_json, to_ts_json_compact};

/// TS: `readState` (`src/server/plugin-host.ts:117-137`).
pub fn read_plugins_state(filename: &Path) -> Result<PluginsState, StoreError> {
    // `exists()` (:105): ENOENT is absent; anything else propagates.
    match fs::symlink_metadata(filename) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(PluginsState::default());
        }
        Err(e) => return Err(StoreError::io(filename, e)),
        Ok(stat) => {
            if !stat.is_file() || stat.file_type().is_symlink() {
                return Err(StoreError::Corrupt("Unsafe plugins-state.json".to_string()));
            }
        }
    }
    let bytes = fs::read(filename).map_err(|e| StoreError::io(filename, e))?;
    let text = String::from_utf8_lossy(&bytes);
    let parsed = parse_ts_json(&text).map_err(|_| {
        StoreError::Corrupt("Invalid or unsupported plugins-state.json".to_string())
    })?;
    PluginsState::parse(&parsed).map_err(StoreError::Corrupt)
}

/// TS: `writeState` (`src/server/plugin-host.ts:138-145`): compact JSON,
/// no trailing newline, mode 0600 temp then rename. The shared atomic
/// writer names its temp `<file>.tmp-<uuid>` where TS uses
/// `<file>.<uuid>.tmp`; the name is transient either way.
pub fn write_plugins_state(filename: &Path, state: &PluginsState) -> Result<(), StoreError> {
    let text = to_ts_json_compact(&state.to_value());
    create_parent(filename).map_err(|e| StoreError::io(filename, e))?;
    write_text_atomic(filename, &text, Some(0o600), false)
        .map_err(|e| StoreError::io(filename, e))?;
    Ok(())
}

/// The plugins-state file for a learning data directory
/// (`<data>/plugins-state.json`, `src/server/plugin-host.ts:201`).
#[derive(Debug, Clone)]
pub struct PluginsStateStore {
    file: PathBuf,
}

impl PluginsStateStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            file: data_dir.join("plugins-state.json"),
        }
    }

    pub fn from_file(file: &Path) -> Self {
        Self {
            file: file.to_path_buf(),
        }
    }

    pub fn file(&self) -> &Path {
        &self.file
    }

    pub fn read(&self) -> Result<PluginsState, StoreError> {
        read_plugins_state(&self.file)
    }

    pub fn write(&self, state: &PluginsState) -> Result<(), StoreError> {
        write_plugins_state(&self.file, state)
    }
}
