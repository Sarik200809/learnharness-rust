//! Origin-aware plugin data directories. TS:
//! `src/store/plugin-data-paths.ts` (`safePluginDataDirectory` :9-30,
//! `CorePluginDataLocation` :5); callers in
//! `src/server/plugin-host.ts:323` and
//! `src/store/plugin-task-records.ts:119-132`. Spec 01 §2.11.

use std::fs;
use std::path::{Component, Path, PathBuf};

use lh_core::plugins::is_plugin_id;

use crate::error::StoreError;

/// TS: `CorePluginDataLocation` (`src/store/plugin-data-paths.ts:5`):
/// the core-plugin data root plus the reserved core ids
/// (`src/server/plugins.ts:29-34`).
#[derive(Debug, Clone)]
pub struct CorePluginDataLocation {
    pub directory: PathBuf,
    pub ids: Vec<String>,
}

/// Which root a plugin's data lives under. TS decides this from an
/// optional core location (`plugin-data-paths.ts:11`): an id in the core
/// list resolves under the core data root, everything else under the
/// community plugins directory.
#[derive(Debug, Clone, Copy)]
pub enum PluginDataOrigin<'a> {
    Community,
    Core(&'a CorePluginDataLocation),
}

/// `path.resolve` (`src/store/plugin-data-paths.ts:12`): made absolute
/// against the current directory and lexically normalized (`.` and `..`
/// folded without touching the filesystem), like Node's `path.resolve`.
fn resolve(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// TS: `safePluginDataDirectory`
/// (`src/store/plugin-data-paths.ts:9-30`).
///
/// `community_directory` is the plugins root (`<data>/plugins`); a core
/// origin instead resolves under the core data root. Levels checked with
/// `lstat`: the root, `<root>/<id>`, and for community plugins also
/// `<root>/<id>/data`. A symlink or non-directory at any level is
/// refused, and every level's realpath must stay inside the root's
/// realpath. Missing levels return `Ok(None)` (TS `null`) unless
/// `create` is set, in which case the root is created recursively and
/// deeper levels one at a time (TS `mkdirSync(directory, {recursive:
/// directory === root})`). The returned path is the unresolved joined
/// path, exactly as TS returns it.
pub fn safe_plugin_data_directory(
    community_directory: &Path,
    id: &str,
    origin: PluginDataOrigin<'_>,
    create: bool,
) -> Result<Option<PathBuf>, StoreError> {
    if !is_plugin_id(id) {
        return Err(StoreError::InvalidPlugin("Invalid plugin id".to_string()));
    }
    let is_core = matches!(origin, PluginDataOrigin::Core(loc) if loc.ids.iter().any(|c| c == id));
    let root = resolve(match origin {
        PluginDataOrigin::Core(loc) if is_core => &loc.directory,
        _ => community_directory,
    });
    let plugin = root.join(id);
    let directories: Vec<PathBuf> = if is_core {
        vec![root.clone(), plugin.clone()]
    } else {
        vec![root.clone(), plugin.clone(), plugin.join("data")]
    };
    let mut real_root: Option<PathBuf> = None;
    for directory in &directories {
        let stat = match fs::symlink_metadata(directory) {
            Ok(stat) => stat,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if !create {
                    return Ok(None);
                }
                if directory == &root {
                    fs::create_dir_all(directory).map_err(|e| StoreError::io(directory, e))?;
                } else {
                    fs::create_dir(directory).map_err(|e| StoreError::io(directory, e))?;
                }
                fs::symlink_metadata(directory).map_err(|e| StoreError::io(directory, e))?
            }
            Err(e) => return Err(StoreError::io(directory, e)),
        };
        if !stat.is_dir() || stat.file_type().is_symlink() {
            return Err(StoreError::InvalidPlugin(format!(
                "Unsafe plugin data directory: {}",
                directory.display()
            )));
        }
        let real = fs::canonicalize(directory).map_err(|e| StoreError::io(directory, e))?;
        let root_real = real_root.get_or_insert_with(|| real.clone());
        if real.strip_prefix(root_real).is_err() {
            return Err(StoreError::InvalidPlugin(
                "Plugin data directory escapes root".to_string(),
            ));
        }
    }
    Ok(directories.last().cloned())
}
