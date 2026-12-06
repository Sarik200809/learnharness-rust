//! Themes: 12 colors, the built-in presets, custom theme files and the
//! appearance overrides. TS: `learnharness/src/core/themes.ts`.

use serde_json::Value;

/// Light or dark. TS `ThemeMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    Dark,
    Light,
}

/// The 12 theme colors as `#hex` strings. TS `ThemeColors`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeColors {
    pub background: String,
    pub surface: String,
    pub border: String,
    pub text: String,
    pub text_muted: String,
    pub accent: String,
    pub bold: String,
    pub italic: String,
    pub code: String,
    pub error: String,
    pub success: String,
    pub warning: String,
}

/// The 12 keys, in the order the Settings grid shows them. TS `THEME_COLOR_KEYS`.
pub const THEME_COLOR_KEYS: [&str; 12] = [
    "background", "accent", "surface", "bold", "border", "italic", "text", "code", "textMuted", "error", "success",
    "warning",
];

/// Keys whose override lives in `appearance.colors`. TS `COLOR_OVERRIDE_KEYS`.
pub const COLOR_OVERRIDE_KEYS: [&str; 9] =
    ["surface", "border", "text", "textMuted", "accent", "code", "error", "success", "warning"];

impl ThemeColors {
    fn slot_mut(&mut self, key: &str) -> Option<&mut String> {
        Some(match key {
            "background" => &mut self.background,
            "surface" => &mut self.surface,
            "border" => &mut self.border,
            "text" => &mut self.text,
            "textMuted" => &mut self.text_muted,
            "accent" => &mut self.accent,
            "bold" => &mut self.bold,
            "italic" => &mut self.italic,
            "code" => &mut self.code,
            "error" => &mut self.error,
            "success" => &mut self.success,
            "warning" => &mut self.warning,
            _ => return None,
        })
    }
}

/// A theme in the catalog. TS `Theme`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    pub id: String,
    pub name: String,
    pub mode: ThemeMode,
    pub colors: ThemeColors,
    pub builtin: bool,
}

/// TS `DEFAULT_THEME_ID`.
pub const DEFAULT_THEME_ID: &str = "default";

/// `#rgb` / `#rrggbb`. TS `isHex`.
pub fn is_hex(v: &str) -> bool {
    let b = v.as_bytes();
    (b.len() == 4 || b.len() == 7) && b[0] == b'#' && b[1..].iter().all(u8::is_ascii_hexdigit)
}

/// "Rosé Pine Moon" → "rose-pine-moon". TS `themeIdFromName`.
pub fn theme_id_from_name(name: &str) -> String {
    let folded: String = name.chars().filter_map(fold_diacritic).collect::<String>().to_lowercase();
    let mut out = String::new();
    let mut in_run = false;
    for c in folded.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
            in_run = false;
        } else if !in_run {
            out.push('-');
            in_run = true;
        }
    }
    let cut: String = out.chars().take(64).collect();
    cut.trim_matches('-').to_string()
}

/// NFD + strip combining marks, for the Latin letters themes actually use.
fn fold_diacritic(c: char) -> Option<char> {
    if ('\u{300}'..='\u{36f}').contains(&c) {
        return None;
    }
    Some(match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => 'a',
        'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' => 'A',
        'è' | 'é' | 'ê' | 'ë' => 'e',
        'È' | 'É' | 'Ê' | 'Ë' => 'E',
        'ì' | 'í' | 'î' | 'ï' => 'i',
        'Ì' | 'Í' | 'Î' | 'Ï' => 'I',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' => 'o',
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' => 'O',
        'ù' | 'ú' | 'û' | 'ü' => 'u',
        'Ù' | 'Ú' | 'Û' | 'Ü' => 'U',
        'ñ' => 'n',
        'Ñ' => 'N',
        'ç' => 'c',
        'Ç' => 'C',
        'ý' | 'ÿ' => 'y',
        other => other,
    })
}

/// TS `isThemeId`.
pub fn is_theme_id(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 64
        && v.split('-').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
}

/// Validate a theme file. TS `parseThemeFile`; `Err` names the first bad field.
pub fn parse_theme_file(raw: &Value) -> Result<(String, ThemeMode, ThemeColors), String> {
    let r = raw.as_object().ok_or("theme must be a JSON object")?;
    let name = r.get("name").and_then(Value::as_str).filter(|n| !n.trim().is_empty()).ok_or("name must be a non-empty string")?;
    if theme_id_from_name(name).is_empty() {
        return Err("name must contain a letter or digit".into());
    }
    let mode = match r.get("mode").and_then(Value::as_str) {
        Some("dark") => ThemeMode::Dark,
        Some("light") => ThemeMode::Light,
        _ => return Err(r#"mode must be "dark" or "light""#.into()),
    };
    let c = r.get("colors").and_then(Value::as_object).ok_or("colors must be an object")?;
    let mut colors = builtin_themes()[0].colors.clone();
    for key in THEME_COLOR_KEYS {
        let v = c.get(key).and_then(Value::as_str).filter(|v| is_hex(v)).ok_or(format!("colors.{key} must be a #hex color"))?;
        *colors.slot_mut(key).expect("known key") = v.to_string();
    }
    Ok((name.trim().to_string(), mode, colors))
}

/// A custom theme read from `<themes>/<id>.json`, or `None` when invalid.
/// TS `src/store/themes.ts` `read`.
pub fn custom_theme(id: &str, raw: &Value) -> Option<Theme> {
    if !is_theme_id(id) || is_builtin_theme_id(id) {
        return None;
    }
    let (name, mode, colors) = parse_theme_file(raw).ok()?;
    Some(Theme { id: id.to_string(), name, mode, colors, builtin: false })
}

#[allow(clippy::too_many_arguments)]
fn colors(
    background: &str, surface: &str, border: &str, text: &str, text_muted: &str, accent: &str, bold: &str,
    italic: &str, code: &str, error: &str, success: &str, warning: &str,
) -> ThemeColors {
    ThemeColors {
        background: background.into(), surface: surface.into(), border: border.into(), text: text.into(),
        text_muted: text_muted.into(), accent: accent.into(), bold: bold.into(), italic: italic.into(),
        code: code.into(), error: error.into(), success: success.into(), warning: warning.into(),
    }
}

fn builtin(name: &str, mode: ThemeMode, c: ThemeColors) -> Theme {
    Theme { id: theme_id_from_name(name), name: name.into(), mode, colors: c, builtin: true }
}

/// The 11 presets, exact hexes. TS `BUILTIN_THEMES` (`src/core/themes.ts:144`).
pub fn builtin_themes() -> Vec<Theme> {
    use ThemeMode::*;
    vec![
        Theme {
            id: DEFAULT_THEME_ID.into(),
            name: "Default".into(),
            mode: Dark,
            builtin: true,
            colors: colors("#141414", "#1c1c1c", "#434343", "#e6e6e6", "#8d8d8d", "#8d8d8d", "#e6e6e6", "#e6e6e6", "#e6e6e6", "#ef4444", "#22c55e", "#f59e0b"),
        },
        builtin("Catppuccin Latte", Light, colors("#eff1f5", "#e6e9ef", "#ccd0da", "#4c4f69", "#6c6f85", "#8839ef", "#7287fd", "#ea76cb", "#fe640b", "#d20f39", "#40a02b", "#df8e1d")),
        builtin("Catppuccin Frappé", Dark, colors("#303446", "#414559", "#51576d", "#c6d0f5", "#a5adce", "#ca9ee6", "#eebebe", "#f4b8e4", "#ef9f76", "#e78284", "#a6d189", "#e5c890")),
        builtin("Catppuccin Macchiato", Dark, colors("#24273a", "#363a4f", "#494d64", "#cad3f5", "#a5adcb", "#c6a0f6", "#b7bdf8", "#f5bde6", "#f5a97f", "#ed8796", "#a6da95", "#eed49f")),
        builtin("Catppuccin Mocha", Dark, colors("#1e1e2e", "#313244", "#45475a", "#cdd6f4", "#a6adc8", "#cba6f7", "#b4befe", "#f5c2e7", "#fab387", "#f38ba8", "#a6e3a1", "#f9e2af")),
        builtin("Rosé Pine", Dark, colors("#191724", "#1f1d2e", "#403d52", "#e0def4", "#908caa", "#c4a7e7", "#c4a7e7", "#ebbcba", "#f6c177", "#eb6f92", "#9ccfd8", "#f6c177")),
        builtin("Rosé Pine Dawn", Light, colors("#faf4ed", "#fffaf3", "#dfdad9", "#575279", "#797593", "#907aa9", "#907aa9", "#d7827e", "#ea9d34", "#b4637a", "#56949f", "#ea9d34")),
        builtin("Gruvbox Dark", Dark, colors("#282828", "#32302f", "#504945", "#ebdbb2", "#a89984", "#fe8019", "#83a598", "#d3869b", "#8ec07c", "#fb4934", "#b8bb26", "#fabd2f")),
        builtin("Ivory", Light, colors("#faf9f5", "#f0eee6", "#e0ddd2", "#3d3d3a", "#83827d", "#d97757", "#3266c9", "#3f8f6b", "#c4613f", "#c43d3d", "#3f8f6b", "#b8822a")),
        builtin("Pastel", Light, colors("#f2f0e8", "#e8e6dc", "#d6d3c6", "#4a4842", "#8f8b80", "#4f8a46", "#4f8a46", "#8a5cb5", "#b8623b", "#c0533f", "#4f8a46", "#b8862c")),
        builtin("NvChad Onedark", Dark, colors("#1e222a", "#282c34", "#42464e", "#abb2bf", "#565c64", "#61afef", "#c882e7", "#a3b8ef", "#e7c787", "#e06c75", "#98c379", "#e7c787")),
    ]
}

/// TS `isBuiltinThemeId`.
pub fn is_builtin_theme_id(id: &str) -> bool {
    builtin_themes().iter().any(|t| t.id == id)
}

/// The active theme: builtin, then custom, else Default. TS `resolveTheme`.
pub fn resolve_theme(id: Option<&str>, customs: &[Theme]) -> Theme {
    let all = builtin_themes();
    let Some(id) = id.filter(|i| !i.is_empty()) else { return all[0].clone() };
    all.iter().chain(customs).find(|t| t.id == id).cloned().unwrap_or_else(|| all[0].clone())
}

/// Merge the override homes onto the theme. TS `effectiveColors`.
/// `appearance` is the settings record's `appearance` object.
pub fn effective_colors(theme: &Theme, appearance: Option<&Value>) -> ThemeColors {
    let mut out = theme.colors.clone();
    let Some(a) = appearance else { return out };
    let hex = |v: Option<&Value>| v.and_then(Value::as_str).filter(|s| is_hex(s)).map(str::to_string);
    if let Some(v) = hex(a.get("background")) {
        out.background = v;
    }
    if let Some(v) = hex(a.pointer("/mdRendering/boldColor")) {
        out.bold = v;
    }
    if let Some(v) = hex(a.pointer("/mdRendering/italicColor")) {
        out.italic = v;
    }
    for key in COLOR_OVERRIDE_KEYS {
        if let Some(v) = hex(a.get("colors").and_then(|c| c.get(key))) {
            *out.slot_mut(key).expect("known key") = v;
        }
    }
    out
}

/// Shift every channel by `add`, clamped. TS `shiftHex`.
pub fn shift_hex(hex: &str, add: i32) -> String {
    let rgb = parse_rgb(hex).unwrap_or([0, 0, 0]);
    let ch = |c: u8| (c as i32 + add).clamp(0, 255) as u8;
    format!("#{:02x}{:02x}{:02x}", ch(rgb[0]), ch(rgb[1]), ch(rgb[2]))
}

/// `#rgb`/`#rrggbb` → channels.
pub fn parse_rgb(hex: &str) -> Option<[u8; 3]> {
    if !is_hex(hex) {
        return None;
    }
    let h = &hex[1..];
    let p = |s: &str| u8::from_str_radix(s, 16).ok();
    if h.len() == 3 {
        let d = |i: usize| p(&h[i..i + 1].repeat(2));
        Some([d(0)?, d(1)?, d(2)?])
    } else {
        Some([p(&h[0..2])?, p(&h[2..4])?, p(&h[4..6])?])
    }
}

/// The hover surface step. TS `HOVER_STEP`.
pub const HOVER_STEP: i32 = 14;

/// The shadcn `--accent` hover surface: `surface` ±14. TS `themeVars`.
pub fn hover_surface(c: &ThemeColors, mode: ThemeMode) -> String {
    shift_hex(&c.surface, if mode == ThemeMode::Dark { HOVER_STEP } else { -HOVER_STEP })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn slugs_match_ts() {
        // parity: learnharness/src/core/themes.ts:113 themeIdFromName
        assert_eq!(theme_id_from_name("Rosé Pine Moon"), "rose-pine-moon");
        assert_eq!(theme_id_from_name("Catppuccin Frappé"), "catppuccin-frappe");
        assert_eq!(theme_id_from_name("  Sample Dark!! "), "sample-dark");
        assert_eq!(theme_id_from_name("***"), "");
        assert!(is_theme_id("nvchad-onedark"));
        assert!(!is_theme_id("-x") && !is_theme_id("A") && !is_theme_id(""));
    }

    #[test]
    fn eleven_presets_with_ts_ids() {
        let ids: Vec<String> = builtin_themes().into_iter().map(|t| t.id).collect();
        assert_eq!(ids, ["default", "catppuccin-latte", "catppuccin-frappe", "catppuccin-macchiato", "catppuccin-mocha", "rose-pine", "rose-pine-dawn", "gruvbox-dark", "ivory", "pastel", "nvchad-onedark"]);
    }

    #[test]
    fn custom_theme_resolves_and_overrides_apply() {
        let raw = json!({"name":"Sample Dark","mode":"dark","colors":{"background":"#141118","surface":"#201c27","border":"#443e52","text":"#e8e2f0","textMuted":"#a89fb8","accent":"#d3bbfc","bold":"#d3bbfc","italic":"#f1b7c4","code":"#a6cdf7","error":"#f27c92","success":"#88d6b2","warning":"#ecc486"}});
        let t = custom_theme("sample-dark", &raw).unwrap();
        assert!(custom_theme("default", &raw).is_none(), "preset ids are reserved");
        let active = resolve_theme(Some("sample-dark"), &[t]);
        assert_eq!(active.colors.surface, "#201c27");
        assert_eq!(resolve_theme(Some("gone"), &[]).id, "default");
        let c = effective_colors(&active, Some(&json!({"background":"#000","colors":{"accent":"#ff0000","text":null},"mdRendering":{"boldColor":"#123456"}})));
        assert_eq!((c.background.as_str(), c.accent.as_str(), c.bold.as_str(), c.text.as_str()), ("#000", "#ff0000", "#123456", "#e8e2f0"));
    }

    #[test]
    fn hover_step() {
        // parity: themes.ts HOVER_STEP comment: #1c1c1c → #2a2a2a
        assert_eq!(hover_surface(&builtin_themes()[0].colors, ThemeMode::Dark), "#2a2a2a");
        assert_eq!(shift_hex("#fff", 14), "#ffffff");
    }
}
