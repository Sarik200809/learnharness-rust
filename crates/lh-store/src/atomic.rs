//! Crash-safe file replacement. TS: `src/store/atomic-write.ts`.
//!
//! A temp file `<file>.tmp-<uuid>` is written beside the target, synced and
//! renamed over it. The folder is not synced and there is no locking, as in TS.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::error::StoreError;
use crate::json::to_ts_json;

const TEMP_MARKER: &str = ".tmp-";
const RENAME_RETRY: Duration = Duration::from_millis(100);

/// Write `value` as TS formats data files (no trailing newline), atomically,
/// creating parent folders. `mode` sets the Unix permission bits exactly.
pub fn write_json_atomic(path: &Path, value: &Value, mode: Option<u32>) -> Result<(), StoreError> {
    create_parent(path).map_err(|e| StoreError::io(path, e))?;
    write_text_atomic(path, &to_ts_json(value), mode, false).map_err(|e| StoreError::io(path, e))
}

pub(crate) fn parent_of(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

pub(crate) fn create_parent(path: &Path) -> io::Result<()> {
    fs::create_dir_all(parent_of(path))
}

fn uuid_v4() -> String {
    let mut b: [u8; 16] = rand::random();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

fn temp_path(file: &Path) -> PathBuf {
    let mut name = OsString::from(file.as_os_str());
    name.push(TEMP_MARKER);
    name.push(uuid_v4());
    PathBuf::from(name)
}

fn create_temp(tmp: &Path, mode: Option<u32>) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode.unwrap_or(0o666));
    }
    let file = options.open(tmp)?;
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::PermissionsExt;
        // The umask may have cleared bits of the create mode.
        file.set_permissions(fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    Ok(file)
}

/// Replace `path` with `text`. On failure the old file is untouched, except
/// when the Windows in-place fallback fails midway: then the temp file keeps
/// the complete new bytes.
pub(crate) fn write_text_atomic(
    path: &Path,
    text: &str,
    mode: Option<u32>,
    allow_in_place_fallback: bool,
) -> io::Result<()> {
    let tmp = temp_path(path);
    let prepared = (|| {
        let mut file = create_temp(&tmp, mode)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        if rename_retrying(&tmp, path, allow_in_place_fallback)? {
            Ok(None)
        } else {
            // Held past the retry: save in place.
            OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(path)
                .map(Some)
        }
    })();
    match prepared {
        Ok(None) => Ok(()),
        Ok(Some(mut target)) => {
            target.write_all(text.as_bytes())?;
            tracing::warn!(path = %path.display(), "file is held open by another program; saved it in place");
            remove_temp(&tmp);
            Ok(())
        }
        Err(e) => {
            remove_temp(&tmp);
            Err(e)
        }
    }
}

/// `true` when the rename landed; `false` only when the caller allows the
/// Windows fallback and sharing violations outlast the retry.
fn rename_retrying(tmp: &Path, file: &Path, allow_in_place_fallback: bool) -> io::Result<bool> {
    let deadline = Instant::now() + RENAME_RETRY;
    let mut delay = 5;
    loop {
        match fs::rename(tmp, file) {
            Ok(()) => return Ok(true),
            Err(e) if is_sharing_violation(&e, file) => {
                if Instant::now() >= deadline {
                    // Writing through a symlink would truncate its referent.
                    let symlink =
                        fs::symlink_metadata(file).is_ok_and(|m| m.file_type().is_symlink());
                    if allow_in_place_fallback && !symlink {
                        return Ok(false);
                    }
                    return Err(e);
                }
                std::thread::sleep(Duration::from_millis(delay));
                delay = (delay * 2).min(40);
            }
            Err(e) => return Err(e),
        }
    }
}

/// Windows rename errors that held handles explain.
fn is_sharing_violation(error: &io::Error, file: &Path) -> bool {
    // ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION.
    if !cfg!(windows) || !matches!(error.raw_os_error(), Some(5 | 32 | 33)) {
        return false;
    }
    match fs::metadata(file) {
        Ok(m) => m.is_file() && !m.permissions().readonly(),
        // No target yet: the handle is on the temp file.
        Err(e) => e.kind() == io::ErrorKind::NotFound,
    }
}

fn remove_temp(tmp: &Path) {
    if let Err(e) = fs::remove_file(tmp) {
        if e.kind() != io::ErrorKind::NotFound {
            tracing::warn!(path = %tmp.display(), error = %e, "could not remove temp file");
        }
    }
}

/// Delete temp files that crashes left beside `file`; call after deleting it.
/// TS: `removeLeftoverTemps`.
pub(crate) fn remove_leftover_temps(file: &Path) {
    let Some(base) = file.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    let prefix = format!("{base}{TEMP_MARKER}");
    let entries = match fs::read_dir(parent_of(file)) {
        Ok(entries) => entries,
        Err(e) => {
            if e.kind() != io::ErrorKind::NotFound {
                tracing::warn!(path = %file.display(), error = %e, "could not look for temp files");
            }
            return;
        }
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(&prefix))
        {
            remove_temp(&entry.path());
        }
    }
}

/// Is `file` really absent, as on first boot? A "not found" can also come from
/// a dangling symlink in the file or its ancestors, so the nearest existing
/// entry must be a usable folder. TS: `settingsAreAbsent` (`store/settings.ts`)
/// and `authFileIsAbsent` (`store/auth.ts`).
pub(crate) fn is_truly_absent(file: &Path) -> bool {
    let mut candidate = file;
    loop {
        match fs::symlink_metadata(candidate) {
            Ok(_) => break,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let parent = parent_of(candidate);
                if parent == candidate {
                    return false;
                }
                candidate = parent;
            }
            Err(_) => return false,
        }
    }
    candidate != file
        && fs::metadata(candidate).is_ok_and(|m| m.is_dir())
        && fs::read_dir(candidate).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn writes_new_and_replaces_without_leftovers() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a/b.json");
        write_json_atomic(&file, &json!({"a": 1}), None).unwrap();
        write_json_atomic(&file, &json!({"a": 2}), None).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "{\n\t\"a\": 2\n}");
        assert_eq!(fs::read_dir(dir.path().join("a")).unwrap().count(), 1);
    }

    #[test]
    fn failure_leaves_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("taken");
        fs::create_dir_all(target.join("child")).unwrap();
        assert!(write_json_atomic(&target, &json!(1), None).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn mode_is_applied() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("secret.json");
        write_json_atomic(&file, &json!({}), Some(0o600)).unwrap();
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn leftover_temps_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("x.json");
        fs::write(temp_path(&file), "old").unwrap();
        fs::write(dir.path().join("y.json"), "keep").unwrap();
        remove_leftover_temps(&file);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
