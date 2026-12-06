//! Where data lives. TS: `config.ts` (`LH_DATA_DIR`, `LH_AUTH_FILE`) and
//! `electron/main.cjs` (`DATA_DIR`, `AUTH_FILE`, app name `LearnHarness`).

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

/// The Electron app's product name, which names its userData folder.
const APP_NAME: &str = "LearnHarness";

/// The two data locations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// Every mutable record (`LH_DATA_DIR`).
    pub data_dir: PathBuf,
    /// The key file (`LH_AUTH_FILE`).
    pub auth_file: PathBuf,
}

impl Paths {
    /// `LH_DATA_DIR` / `LH_AUTH_FILE`; each unset (or empty) one defaults to
    /// the Electron app's userData: Linux `$XDG_CONFIG_HOME/LearnHarness`
    /// (`~/.config/LearnHarness`), macOS
    /// `~/Library/Application Support/LearnHarness`, Windows
    /// `%APPDATA%/LearnHarness`. `data_dir` is `<userData>/data`,
    /// `auth_file` is `<userData>/auth.json`.
    pub fn from_env() -> Paths {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self::resolve(|name| std::env::var_os(name), dirs::config_dir(), &cwd)
    }

    fn resolve(
        var: impl Fn(&str) -> Option<OsString>,
        config_dir: Option<PathBuf>,
        cwd: &Path,
    ) -> Paths {
        let user_data = config_dir
            .unwrap_or_else(|| cwd.to_path_buf())
            .join(APP_NAME);
        let from_var = |name: &str| {
            var(name)
                .filter(|v| !v.is_empty())
                .map(|v| absolute(cwd, Path::new(&v)))
        };
        Paths {
            data_dir: from_var("LH_DATA_DIR").unwrap_or_else(|| user_data.join("data")),
            auth_file: from_var("LH_AUTH_FILE").unwrap_or_else(|| user_data.join("auth.json")),
        }
    }
}

/// Node's `path.resolve`: make absolute and fold `.` and `..` lexically.
fn absolute(cwd: &Path, path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in cwd.join(path).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_electron_user_data() {
        let p = Paths::resolve(|_| None, Some("/home/u/.config".into()), Path::new("/w"));
        assert_eq!(p.data_dir, Path::new("/home/u/.config/LearnHarness/data"));
        assert_eq!(
            p.auth_file,
            Path::new("/home/u/.config/LearnHarness/auth.json")
        );
    }

    // parity: learnharness/config.ts:20,157 — spec 01
    #[test]
    fn env_overrides_resolve_against_cwd() {
        let var = |name: &str| match name {
            "LH_DATA_DIR" => Some(OsString::from("./x/../data/")),
            "LH_AUTH_FILE" => Some(OsString::from("")),
            _ => None,
        };
        let p = Paths::resolve(var, Some("/c".into()), Path::new("/w"));
        assert_eq!(p.data_dir.as_os_str(), "/w/data");
        assert_eq!(p.auth_file, Path::new("/c/LearnHarness/auth.json"));
    }
}
