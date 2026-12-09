//! System Chrome/Chromium discovery.
//!
//! Parity: `learnharness/src/agent/subagents/headless.ts:98-125`
//! (`CHROME_CANDIDATES` + `resolveChromeExecutablePath`): `CHROME_PATH`
//! first, then well-known absolute install paths. No PATH search, ever.
//! The TS list checks macOS and Linux paths on every platform; here the
//! platform-appropriate subset is selected at compile time (the extra
//! paths cannot exist on the other platforms in practice).

use std::path::PathBuf;

/// The platform install-path candidates (headless.ts:98-111), in TS order.
pub fn default_candidates() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let pf = std::env::var_os("PROGRAMFILES")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
        let pfx = std::env::var_os("PROGRAMFILES(X86)")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"));
        let chrome = |root: PathBuf| {
            root.join("Google")
                .join("Chrome")
                .join("Application")
                .join("chrome.exe")
        };
        let mut out = vec![chrome(pf), chrome(pfx)];
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            out.push(chrome(PathBuf::from(local)));
        }
        out
    }
    #[cfg(target_os = "macos")]
    {
        vec![
            PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
            PathBuf::from("/Applications/Chromium.app/Contents/MacOS/Chromium"),
            PathBuf::from("/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
        ]
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        vec![
            PathBuf::from("/usr/bin/google-chrome"),
            PathBuf::from("/usr/bin/google-chrome-stable"),
            PathBuf::from("/usr/bin/chromium"),
            PathBuf::from("/usr/bin/chromium-browser"),
        ]
    }
}

/// Discovery with injectable env/candidates for tests: a non-empty
/// `chrome_path` that exists wins, then the first existing candidate.
/// Parity: headless.ts:113-125 (empty-string env values are filtered out).
pub fn find_browser_exe_with(chrome_path: Option<&str>, candidates: &[PathBuf]) -> Option<PathBuf> {
    if let Some(p) = chrome_path {
        if !p.is_empty() {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(pb);
            }
        }
    }
    candidates.iter().find(|c| c.is_file()).cloned()
}

/// Find a system Chrome/Chromium executable: `$CHROME_PATH`, then the
/// platform candidates. `None` when nothing exists.
pub fn find_browser_exe() -> Option<PathBuf> {
    let env = std::env::var("CHROME_PATH").ok();
    find_browser_exe_with(env.as_deref(), &default_candidates())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn existing() -> PathBuf {
        // Our own manifest always exists; used as the "found executable".
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")
    }

    // parity: headless.ts:114-120 — CHROME_PATH wins when it exists.
    #[test]
    fn chrome_path_wins_over_candidates() {
        let found = existing();
        let other = PathBuf::from("/definitely/not/here/chrome");
        let got = find_browser_exe_with(Some(found.to_str().unwrap()), &[other]);
        assert_eq!(got, Some(found));
    }

    // parity: headless.ts:114-115 — an empty CHROME_PATH is ignored.
    #[test]
    fn empty_chrome_path_falls_through_to_candidates() {
        let found = existing();
        assert_eq!(
            find_browser_exe_with(Some(""), std::slice::from_ref(&found)),
            Some(found)
        );
    }

    // parity: headless.ts:117-124 — a missing CHROME_PATH is skipped, the
    // first existing candidate wins, and none-existing yields None.
    #[test]
    fn missing_paths_are_skipped_in_order() {
        let found = existing();
        let missing = PathBuf::from("/definitely/not/here/chrome");
        assert_eq!(
            find_browser_exe_with(
                Some("/also/missing/chrome"),
                &[missing.clone(), found.clone()]
            ),
            Some(found)
        );
        assert_eq!(find_browser_exe_with(None, &[missing]), None);
        assert_eq!(find_browser_exe_with(Some(""), &[]), None);
    }

    #[test]
    fn directories_are_rejected() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let found = existing();
        assert_eq!(
            find_browser_exe_with(Some(dir.to_str().unwrap()), std::slice::from_ref(&found)),
            Some(found.clone())
        );
        assert_eq!(find_browser_exe_with(Some(dir.to_str().unwrap()), std::slice::from_ref(&dir)), None);
    }
}
