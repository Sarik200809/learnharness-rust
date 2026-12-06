//! Custom themes: `<data>/themes/<id>.json`. TS: `src/store/themes.ts`.
//! Invalid or unreadable files are skipped, never an error.

use std::fs;
use std::path::{Path, PathBuf};

use lh_core::themes::{custom_theme, Theme};

use crate::json::parse_ts_json;

/// The custom theme directory (TS `THEMES_DIR` = `<data>/themes`).
#[derive(Debug, Clone)]
pub struct ThemeStore {
    dir: PathBuf,
}

impl ThemeStore {
    pub fn new(data_dir: &Path) -> Self {
        Self { dir: data_dir.join("themes") }
    }

    /// Every valid custom theme, sorted by id. TS `listThemes`.
    pub fn list(&self) -> Vec<Theme> {
        let Ok(entries) = fs::read_dir(&self.dir) else { return vec![] };
        let mut out: Vec<Theme> = entries
            .filter_map(Result::ok)
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let id = name.strip_suffix(".json")?;
                let raw = parse_ts_json(&fs::read_to_string(e.path()).ok()?).ok()?;
                custom_theme(id, &raw)
            })
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_valid_skips_bad() {
        let dir = tempfile::tempdir().unwrap();
        let t = dir.path().join("themes");
        fs::create_dir_all(&t).unwrap();
        let good = r##"{"name":"Sample Dark","mode":"dark","colors":{"background":"#141118","surface":"#201c27","border":"#443e52","text":"#e8e2f0","textMuted":"#a89fb8","accent":"#d3bbfc","bold":"#d3bbfc","italic":"#f1b7c4","code":"#a6cdf7","error":"#f27c92","success":"#88d6b2","warning":"#ecc486"}}"##;
        fs::write(t.join("sample-dark.json"), good).unwrap();
        fs::write(t.join("default.json"), good).unwrap(); // reserved id
        fs::write(t.join("broken.json"), "{").unwrap();
        fs::write(t.join("notes.txt"), good).unwrap();
        let ids: Vec<String> = ThemeStore::new(dir.path()).list().into_iter().map(|t| t.id).collect();
        assert_eq!(ids, ["sample-dark"]);
        assert!(ThemeStore::new(&dir.path().join("none")).list().is_empty());
    }
}
