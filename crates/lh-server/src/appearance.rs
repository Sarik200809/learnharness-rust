//! The resolved look: active theme with overrides plus the typography
//! settings the UI needs. TS: `src/core/themes.ts` `readThemeBoot` and the
//! `appearance` defaults in `src/core/settings.ts:593`.

use lh_core::themes::{effective_colors, resolve_theme, ThemeColors, ThemeMode};
use serde_json::Value;

/// What the desktop UI paints with.
#[derive(Debug, Clone)]
pub struct Appearance {
    pub theme_id: String,
    pub theme_name: String,
    pub mode: ThemeMode,
    /// The 12 colors after `appearance.background` / `colors` / `mdRendering` overrides.
    pub colors: ThemeColors,
    /// Reading font; `None` = Source Sans 3 (TS default `fontFamily: null`).
    pub font_family: Option<String>,
    /// Prose size in px, 12–24 (TS default 16).
    pub prose_font_size: f32,
    /// Session titles in CMU Serif (TS `sessionNameSerif`, default true).
    pub session_name_serif: bool,
    /// Sidebar rows without the meta line (TS `compactSessionList`, default false).
    pub compact_session_list: bool,
    /// Markdown heading weight 100–900 (TS `mdRendering.headingWeight`, default 900).
    pub heading_weight: u16,
    /// Transcript cap in rem; `None` = Full (TS `transcriptMaxWidth`).
    pub transcript_max_rem: Option<f32>,
    /// Agent thinking starts open (TS `expandByDefault.agentThinking`, default false).
    pub expand_agent_thinking: bool,
    /// Learner thinking starts open (TS `expandByDefault.userThinking`, default true).
    pub expand_user_thinking: bool,
}

impl Appearance {
    pub(crate) fn resolve(appearance: Option<&Value>, customs: &[lh_core::themes::Theme]) -> Self {
        let a = appearance.filter(|v| v.is_object());
        let get = |k: &str| a.and_then(|a| a.get(k));
        let theme = resolve_theme(get("theme").and_then(Value::as_str), customs);
        let colors = effective_colors(&theme, a);
        let num = |k: &str| get(k).and_then(Value::as_f64).filter(|n| n.is_finite());
        let flag = |k: &str, d: bool| get(k).and_then(Value::as_bool).unwrap_or(d);
        let expand = |k: &str, d: bool| a.and_then(|a| a.pointer(&format!("/expandByDefault/{k}"))).and_then(Value::as_bool).unwrap_or(d);
        Self {
            theme_id: theme.id,
            theme_name: theme.name,
            mode: theme.mode,
            colors,
            font_family: get("fontFamily").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(String::from),
            prose_font_size: num("proseFontSize").map(|n| n.clamp(12.0, 24.0) as f32).unwrap_or(16.0),
            session_name_serif: flag("sessionNameSerif", true),
            compact_session_list: flag("compactSessionList", false),
            heading_weight: a
                .and_then(|a| a.pointer("/mdRendering/headingWeight"))
                .and_then(Value::as_f64)
                .map(|n| n.round().clamp(100.0, 900.0) as u16)
                .unwrap_or(900),
            transcript_max_rem: num("transcriptMaxWidth").map(|n| n as f32),
            expand_agent_thinking: expand("agentThinking", false),
            expand_user_thinking: expand("userThinking", true),
        }
    }
}

/// Synchronously load the resolved [`Appearance`] from `data_dir` without
/// starting Pi. Used by `lh-app` before opening the first window so there is
/// no wrong-theme first frame (TS `readThemeBoot` in `app/layout.tsx`).
pub fn load_appearance(data_dir: &std::path::Path) -> Appearance {
    let settings = lh_store::SettingsStore::new(data_dir).load().unwrap_or_default();
    let customs = lh_store::ThemeStore::new(data_dir).list();
    Appearance::resolve(settings.0.get("appearance"), &customs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_follow_ts() {
        let a = Appearance::resolve(None, &[]);
        assert_eq!((a.theme_id.as_str(), a.colors.background.as_str()), ("default", "#141414"));
        assert_eq!((a.prose_font_size, a.session_name_serif, a.heading_weight), (16.0, true, 900));
        assert!(a.font_family.is_none() && !a.expand_agent_thinking && a.expand_user_thinking);
        let b = Appearance::resolve(Some(&json!({"theme":"gruvbox-dark","fontFamily":"Arial","proseFontSize":40})), &[]);
        assert_eq!((b.theme_name.as_str(), b.font_family.as_deref(), b.prose_font_size), ("Gruvbox Dark", Some("Arial"), 24.0));
    }
}
