//! Themes service layer: catalog order, import slug/collision laws,
//! DELETE refusals and the active-theme fallback.
//! parity: learnharness/app/api/themes/route.ts:17-36,
//! app/api/themes/[id]/route.ts:13-23, src/store/themes.ts:31-60,
//! src/core/themes.ts:88-104 (parseThemeFile), tests/themes-api.test.tsx
//! :137-198 — spec 05 (themes). Temp data dirs only.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use lh_core::themes::{ThemeMode, THEME_COLOR_KEYS};
use lh_pi_client::SidecarConfig;
use lh_pi_protocol::FauxScript;
use lh_server::{App, AppConfig};
use serde_json::{json, Value};

async fn app_with() -> (App, tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let config = AppConfig {
        data_dir: data_dir.clone(),
        auth_file: dir.path().join("auth.json"),
        sidecar: SidecarConfig::discover(),
        faux_scripts: Some(Arc::new(Mutex::new(VecDeque::<FauxScript>::new()))),
        job_faux_scripts: Some(Arc::new(Mutex::new(HashMap::new()))),
        enable_compaction: true,
        enable_extraction: true,
        prepare_stages: None,
    };
    (App::start(config).await.expect("start"), dir, data_dir)
}

/// TS tests/themes-api.test.tsx:64-72 `ayu`.
fn ayu(name: &str) -> Value {
    json!({
        "name": name,
        "mode": "dark",
        "colors": {
            "background": "#0f1419", "surface": "#14191f", "border": "#253340",
            "text": "#e6e1cf", "textMuted": "#5c6773", "accent": "#ffb454",
            "bold": "#ffb454", "italic": "#95e6cb", "code": "#e6b673",
            "error": "#f07178", "success": "#aad94c", "warning": "#ffb454",
        },
    })
}

fn seed_settings(data_dir: &Path, appearance: Value) {
    let mut map = serde_json::Map::new();
    map.insert("version".into(), json!(1));
    map.insert("appearance".into(), appearance);
    lh_store::SettingsStore::new(data_dir)
        .save(&lh_core::settings::Settings(map))
        .unwrap();
}

fn stored_appearance(data_dir: &Path) -> Value {
    lh_store::SettingsStore::new(data_dir)
        .load()
        .unwrap()
        .0
        .get("appearance")
        .cloned()
        .unwrap_or(Value::Null)
}

// parity: tests/themes-api.test.tsx:137-147 — presets first (grid
// order), then customs sorted by id.
#[tokio::test]
async fn preset_list_order_shape_then_customs_sorted_by_id() {
    let (app, _dir, _data_dir) = app_with().await;

    let themes = app.list_themes();
    let ids: Vec<&str> = themes.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "default",
            "catppuccin-latte",
            "catppuccin-frappe",
            "catppuccin-macchiato",
            "catppuccin-mocha",
            "rose-pine",
            "rose-pine-dawn",
            "gruvbox-dark",
            "ivory",
            "pastel",
            "nvchad-onedark",
        ]
    );
    let default = &themes[0];
    assert_eq!((default.name.as_str(), default.builtin), ("Default", true));
    assert_eq!(default.mode, ThemeMode::Dark);
    assert_eq!(default.colors.background, "#141414");
    assert_eq!(default.colors.warning, "#f59e0b");
    assert!(themes.iter().all(|t| t.builtin));

    app.create_theme(&ayu("Zeta")).unwrap();
    app.create_theme(&ayu("Alpha")).unwrap();
    let ids: Vec<String> = app.list_themes().into_iter().map(|t| t.id).collect();
    assert_eq!(
        &ids[11..],
        ["alpha", "zeta"],
        "customs append after presets, sorted by id"
    );
}

// parity: route.ts:26-35 + themes-api.test.tsx:137-162 — slug id,
// -2/-3 collision suffixes (incl. the 64-char truncation), file shape.
#[tokio::test]
async fn create_slug_collision_suffixes_and_file_shape() {
    let (app, _dir, data_dir) = app_with().await;

    let mut body = ayu("  My Ayu  ");
    body["junk"] = json!(true);
    body["colors"]["junkColor"] = json!("#000000");
    let first = app.create_theme(&body).unwrap();
    assert_eq!(first.id, "my-ayu");
    assert_eq!(first.name, "My Ayu", "name stored trimmed (parseThemeFile)");
    assert!(!first.builtin);
    assert_eq!(first.mode, ThemeMode::Dark);
    assert_eq!(first.colors.accent, "#ffb454");

    let second = app.create_theme(&ayu("My Ayu")).unwrap();
    assert_eq!(second.id, "my-ayu-2");

    // On disk: {name, mode, colors} only, colors in THEME_COLOR_KEYS
    // order, tab-pretty JSON + trailing newline (store/themes.ts:51-52).
    let file_text = std::fs::read_to_string(data_dir.join("themes/my-ayu.json")).unwrap();
    assert!(file_text.ends_with('\n'));
    let file: Value = serde_json::from_str(&file_text).unwrap();
    let keys: Vec<&str> = file
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, ["name", "mode", "colors"]);
    let color_keys: Vec<&str> = file["colors"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(color_keys, THEME_COLOR_KEYS);

    // Long names truncate at 64 and suffix inside the cap.
    let long = "a".repeat(100);
    let a = app.create_theme(&ayu(&long)).unwrap();
    assert_eq!(a.id, "a".repeat(64));
    let b = app.create_theme(&ayu(&long)).unwrap();
    assert_eq!(b.id, format!("{}-2", "a".repeat(62)));
    assert!(data_dir.join(format!("themes/{}.json", b.id)).exists());
}

// parity: route.ts:27-32 + themes-api.test.tsx:173-178,210 — builtin
// ids are reserved WITHOUT refusing: a preset's name takes `<id>-2`.
#[tokio::test]
async fn builtin_name_collisions_get_suffix_not_error() {
    let (app, _dir, _data_dir) = app_with().await;

    let first = app.create_theme(&ayu("Default")).unwrap();
    assert_eq!(first.id, "default-2");
    let second = app.create_theme(&ayu("Default")).unwrap();
    assert_eq!(second.id, "default-3");
    let mocha = app.create_theme(&ayu("Catppuccin Mocha")).unwrap();
    assert_eq!(mocha.id, "catppuccin-mocha-2");
}

// parity: route.ts:24-25 + src/core/themes.ts:88-104 — 400 naming the
// first bad field, nothing written.
#[tokio::test]
async fn invalid_bodies_400_first_bad_field_exact_strings() {
    let (app, _dir, data_dir) = app_with().await;

    let mut no_name = ayu("X");
    no_name.as_object_mut().unwrap().remove("name");
    let mut blank_name = ayu("X");
    blank_name["name"] = json!("   ");
    let mut bad_mode = ayu("X");
    bad_mode["mode"] = json!("sepia");
    let mut no_colors = ayu("X");
    no_colors.as_object_mut().unwrap().remove("colors");
    let mut array_colors = ayu("X");
    array_colors["colors"] = json!([]);
    let mut missing_error = ayu("X");
    missing_error["colors"]
        .as_object_mut()
        .unwrap()
        .remove("error");
    let mut bad_accent = ayu("X");
    bad_accent["colors"]["accent"] = json!("red");
    let mut short_background = ayu("X");
    short_background["colors"]["background"] = json!("#12");

    let cases: Vec<(Value, &str)> = vec![
        (json!([1, 2]), "theme must be a JSON object"),
        (json!("nope"), "theme must be a JSON object"),
        (no_name, "name must be a non-empty string"),
        (blank_name, "name must be a non-empty string"),
        (ayu("***"), "name must contain a letter or digit"),
        (bad_mode, r#"mode must be "dark" or "light""#),
        (no_colors, "colors must be an object"),
        (array_colors, "colors must be an object"),
        (missing_error, "colors.error must be a #hex color"),
        (bad_accent, "colors.accent must be a #hex color"),
        (short_background, "colors.background must be a #hex color"),
    ];
    for (body, message) in cases {
        let err = app.create_theme(&body).unwrap_err();
        assert_eq!(err.status(), 400, "{body}");
        assert_eq!(err.message(), message, "{body}");
    }
    assert_eq!(app.list_themes().len(), 11, "nothing written on refusal");
    assert!(!data_dir.join("themes").exists());
}

// parity: app/api/themes/[id]/route.ts:15-17 — builtin 400, unknown
// (incl. invalid-file and crafted ids) 404, file untouched on refusal.
#[tokio::test]
async fn delete_builtin_400_unknown_and_invalid_file_404() {
    let (app, _dir, data_dir) = app_with().await;

    let err = app.delete_theme("catppuccin-mocha").unwrap_err();
    assert_eq!(err.status(), 400);
    assert_eq!(err.message(), "\"catppuccin-mocha\" is a built-in theme");
    let err = app.delete_theme("default").unwrap_err();
    assert_eq!(
        (err.status(), err.message()),
        (400, "\"default\" is a built-in theme")
    );

    let err = app.delete_theme("nope").unwrap_err();
    assert_eq!(
        (err.status(), err.message()),
        (404, "unknown theme \"nope\"")
    );
    let err = app.delete_theme("../escape").unwrap_err();
    assert_eq!(
        (err.status(), err.message()),
        (404, "unknown theme \"../escape\"")
    );

    let themes_dir = data_dir.join("themes");
    std::fs::create_dir_all(&themes_dir).unwrap();
    std::fs::write(themes_dir.join("broken.json"), "{").unwrap();
    let err = app.delete_theme("broken").unwrap_err();
    assert_eq!(
        (err.status(), err.message()),
        (404, "unknown theme \"broken\"")
    );
    assert!(
        themes_dir.join("broken.json").exists(),
        "404 refuses before any removal"
    );
}

// parity: routes/[id].ts:18-22 + themes-api.test.tsx:181-192 — removing
// the active theme falls back to "default"; every override survives.
#[tokio::test]
async fn delete_active_resets_theme_keeps_overrides() {
    let (app, _dir, data_dir) = app_with().await;

    let created = app.create_theme(&ayu("My Ayu")).unwrap();
    seed_settings(
        &data_dir,
        json!({
            "theme": created.id,
            "background": "#101010",
            "colors": { "warning": "#123456" },
            "codeLigatures": true,
            "mdRendering": { "boldColor": "#654321" },
        }),
    );

    let removed = app.delete_theme("my-ayu").unwrap();
    assert_eq!((removed.id.as_str(), removed.builtin), ("my-ayu", false));
    assert!(!data_dir.join("themes/my-ayu.json").exists());

    let appearance = stored_appearance(&data_dir);
    assert_eq!(appearance["theme"], "default");
    assert_eq!(appearance["background"], "#101010");
    assert_eq!(appearance["colors"]["warning"], "#123456");
    assert_eq!(appearance["codeLigatures"], true);
    assert_eq!(appearance["mdRendering"]["boldColor"], "#654321");
    assert_eq!(app.list_themes().len(), 11);
}

// parity: routes/[id].ts:20 — the reset only fires on an active match;
// an inactive delete leaves settings.json byte-untouched.
#[tokio::test]
async fn delete_inactive_leaves_settings_untouched() {
    let (app, _dir, data_dir) = app_with().await;

    app.create_theme(&ayu("My Ayu")).unwrap();
    seed_settings(
        &data_dir,
        json!({
            "theme": "catppuccin-latte",
            "background": "#101010",
            "colors": { "warning": "#123456" },
        }),
    );
    let before = std::fs::read(data_dir.join("settings.json")).unwrap();

    app.delete_theme("my-ayu").unwrap();

    let after = std::fs::read(data_dir.join("settings.json")).unwrap();
    assert_eq!(before, after, "inactive delete must not rewrite settings");
    assert_eq!(stored_appearance(&data_dir)["theme"], "catppuccin-latte");
    assert_eq!(stored_appearance(&data_dir)["colors"]["warning"], "#123456");
}
