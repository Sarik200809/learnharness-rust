//! LearnHarness theme mapping and typography tokens.
//!
//! Mirrors `learnharness/app/globals.css`, `learnharness/src/core/themes.ts`,
//! and `spec/06-ui-design.md` §3.5.

use gpui_kit::component::{
    Theme, ThemeMode as KitThemeMode, highlighter::HighlightTheme, scroll::ScrollbarMode,
};
use gpui_kit::*;
use lh_core::themes::{ThemeColors, ThemeMode, hover_surface, parse_rgb};
use lh_server::Appearance;

use crate::assets::{LH_MARK_RING_PATH, LH_MARK_SPIRAL_PATH};

/// Type ladder from `learnharness/app/globals.css:136-149`.
#[allow(dead_code)]
pub const TEXT_XS: f32 = 11.0;
#[allow(dead_code)]
pub const TEXT_SM: f32 = 12.5;
#[allow(dead_code)]
pub const TEXT_BASE: f32 = 14.0;
#[allow(dead_code)]
pub const TEXT_LG: f32 = 16.0;
#[allow(dead_code)]
pub const TEXT_XL: f32 = 20.0;
#[allow(dead_code)]
pub const TEXT_2XL: f32 = 25.0;
#[allow(dead_code)]
pub const TEXT_3XL: f32 = 32.0;

/// Radii ladder from `learnharness/app/globals.css:151-155`.
pub const RADIUS_SM: f32 = 4.0;
pub const RADIUS_MD: f32 = 8.0;
pub const RADIUS_LG: f32 = 12.0;
pub const RADIUS_XL: f32 = 16.0;

/// Bundled font family names (exact TTF name-table families).
pub const FONT_MONO: &str = "JetBrains Mono";
pub const FONT_PROSE_DEFAULT: &str = "Source Sans 3";
pub const FONT_TITLE_SERIF: &str = "CMU Serif";

/// Extra LearnHarness-specific semantic tokens & typography settings
/// (`spec/06-ui-design.md` §3.5 `LhThemeExt`).
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct LhTheme {
    pub mode: ThemeMode,
    pub background: Hsla,
    pub surface: Hsla,
    pub hover_surface: Hsla,
    pub border: Hsla,
    pub text: Hsla,
    pub text_muted: Hsla,
    pub lh_accent: Hsla,
    pub lh_line_strong: Hsla,
    pub lh_ink_strong: Hsla,
    pub lh_ink_italic: Hsla,
    pub lh_ink_code: Hsla,
    pub lh_error: Hsla,
    pub lh_success: Hsla,
    pub lh_warning: Hsla,
    pub code_bg: Hsla,
    pub prose_font: SharedString,
    pub mono_font: SharedString,
    pub title_font: SharedString,
    pub prose_size: f32,
    pub heading_weight: FontWeight,
    pub session_name_serif: bool,
    pub compact_session_list: bool,
    pub transcript_max_rem: Option<f32>,
    pub expand_agent_thinking: bool,
    pub expand_user_thinking: bool,
}

impl Global for LhTheme {}

impl LhTheme {
    pub fn global(cx: &App) -> &Self {
        cx.global::<Self>()
    }
}

/// Convert `#rgb`/`#rrggbb` into GPUI [`Hsla`].
pub fn hex_to_hsla(hex: &str) -> Hsla {
    let [r, g, b] = parse_rgb(hex).unwrap_or([0x14, 0x14, 0x14]);
    let packed = ((r as u32) << 24) | ((g as u32) << 16) | ((b as u32) << 8) | 0xff;
    rgba(packed).into()
}

/// Mix a `#hex` color toward black by `keep_ratio` (e.g. `0.86` = 86% color, 14% black).
/// Matches `color-mix(in oklab, var(--background) 86%, black)` in `globals.css:528`.
fn mix_with_black(hex: &str, keep_ratio: f32) -> Hsla {
    let [r, g, b] = parse_rgb(hex).unwrap_or([0x14, 0x14, 0x14]);
    let scale = |c: u8| ((c as f32 * keep_ratio).round().clamp(0.0, 255.0)) as u32;
    let packed = (scale(r) << 24) | (scale(g) << 16) | (scale(b) << 8) | 0xff;
    rgba(packed).into()
}

/// Relative luminance for picking readable text ink on colored status buttons.
fn contrast_fg(hex: &str, dark_fg: Hsla, light_fg: Hsla) -> Hsla {
    let [r, g, b] = parse_rgb(hex).unwrap_or([0, 0, 0]);
    let lum = 0.2126 * (r as f32 / 255.0)
        + 0.7152 * (g as f32 / 255.0)
        + 0.0722 * (b as f32 / 255.0);
    if lum > 0.55 { dark_fg } else { light_fg }
}

fn weight_from_u16(w: u16) -> FontWeight {
    match w {
        0..=150 => FontWeight::THIN,
        151..=250 => FontWeight::EXTRA_LIGHT,
        251..=350 => FontWeight::LIGHT,
        351..=450 => FontWeight::NORMAL,
        451..=550 => FontWeight::MEDIUM,
        551..=650 => FontWeight::SEMIBOLD,
        651..=750 => FontWeight::BOLD,
        751..=850 => FontWeight::EXTRA_BOLD,
        _ => FontWeight::BLACK,
    }
}

/// Map the 12 LearnHarness colors + typography settings onto `gpui_kit::component::Theme`
/// and install [`LhTheme`] as a GPUI global (`spec/06-ui-design.md` §3.5).
pub fn sync_appearance(appearance: &Appearance, cx: &mut App) {
    let c: &ThemeColors = &appearance.colors;
    let mode = appearance.mode;
    let kit_mode = match mode {
        ThemeMode::Dark => KitThemeMode::Dark,
        ThemeMode::Light => KitThemeMode::Light,
    };

    let bg = hex_to_hsla(&c.background);
    let surface = hex_to_hsla(&c.surface);
    let hover_hex = hover_surface(c, mode);
    let hover = hex_to_hsla(&hover_hex);
    let border = hex_to_hsla(&c.border);
    let text = hex_to_hsla(&c.text);
    let muted_fg = hex_to_hsla(&c.text_muted);
    let lh_accent = hex_to_hsla(&c.accent);
    let lh_ink_strong = hex_to_hsla(&c.bold);
    let lh_ink_italic = hex_to_hsla(&c.italic);
    let lh_ink_code = hex_to_hsla(&c.code);
    let error = hex_to_hsla(&c.error);
    let success = hex_to_hsla(&c.success);
    let warning = hex_to_hsla(&c.warning);
    let code_bg = mix_with_black(
        &c.background,
        if mode == ThemeMode::Dark { 0.86 } else { 0.96 },
    );

    let dark_ink: Hsla = rgba(0x141414ff).into();
    let light_ink: Hsla = rgba(0xfafafaff).into();
    let error_fg = contrast_fg(&c.error, dark_ink, light_ink);
    let success_fg = contrast_fg(&c.success, dark_ink, light_ink);
    let warning_fg = contrast_fg(&c.warning, dark_ink, light_ink);

    let prose_font: SharedString = appearance
        .font_family
        .clone()
        .unwrap_or_else(|| FONT_PROSE_DEFAULT.to_string())
        .into();
    let mono_font: SharedString = FONT_MONO.into();
    let title_font: SharedString = if appearance.session_name_serif {
        FONT_TITLE_SERIF.into()
    } else {
        prose_font.clone()
    };

    // Switch ThemeMode first so gpui-component does not reload defaults over our custom colors.
    if Theme::global(cx).mode != kit_mode {
        Theme::change(kit_mode, None, cx);
    }

    Theme::update(cx, |theme| {
        theme.focus_ring = false;
        theme.radius = px(RADIUS_MD);
        theme.radius_lg = px(RADIUS_LG);
        theme.font_family = prose_font.clone();
        theme.mono_font_family = mono_font.clone();
        theme.font_size = px(appearance.prose_font_size);
        theme.mono_font_size = px(TEXT_SM);
        theme.scrollbar_mode = ScrollbarMode::Scrolling;
        theme.highlight_theme = match mode {
            ThemeMode::Dark => HighlightTheme::default_dark(),
            ThemeMode::Light => HighlightTheme::default_light(),
        };

        let tc = &mut theme.colors;
        // 1. background -> --background
        tc.background = bg;
        tc.title_bar = bg;
        tc.status_bar = bg;
        tc.sidebar = bg;
        tc.list = bg;
        tc.table = bg;
        tc.accordion = bg;
        tc.tab_bar = bg;
        tc.overlay = bg.opacity(0.80);

        // 2. text -> --foreground
        tc.foreground = text;
        tc.sidebar_foreground = text;
        tc.table_head_foreground = text;
        tc.table_foot_foreground = text;
        tc.tab_active_foreground = text;
        tc.description_list_label_foreground = text;

        // 3–6, 9–11. surface -> --card / --popover / --secondary / --muted
        tc.group_box = surface;
        tc.group_box_foreground = text;
        tc.popover = surface;
        tc.popover_foreground = text;
        tc.secondary = surface;
        tc.secondary_foreground = text;
        tc.secondary_hover = hover;
        tc.secondary_active = hover;
        tc.button = surface;
        tc.button_foreground = text;
        tc.button_hover = hover;
        tc.button_active = hover;
        tc.button_secondary = surface;
        tc.button_secondary_foreground = text;
        tc.button_secondary_hover = hover;
        tc.button_secondary_active = hover;
        tc.muted = surface;
        tc.skeleton = surface;
        tc.list_head = surface;
        tc.list_even = bg;
        tc.table_even = bg;
        tc.table_head = bg;
        tc.table_foot = bg;
        tc.description_list_label = surface;
        tc.tab = surface;
        tc.tab_bar_segmented = bg;
        tc.scrollbar = gpui_kit::transparent_black();

        // 7–8. --primary = text, --primary-foreground = background
        tc.primary = text;
        tc.primary_hover = text.opacity(0.90);
        tc.primary_active = text.opacity(0.85);
        tc.primary_foreground = bg;
        tc.button_primary = text;
        tc.button_primary_hover = text.opacity(0.90);
        tc.button_primary_active = text.opacity(0.85);
        tc.button_primary_foreground = bg;
        tc.sidebar_primary = text;
        tc.sidebar_primary_foreground = bg;
        tc.progress_bar = text;
        tc.slider_bar = text;
        tc.slider_thumb = text;
        tc.caret = text;
        tc.link = text;
        tc.link_hover = text.opacity(0.85);
        tc.link_active = text;

        // 12. textMuted -> --muted-foreground
        tc.muted_foreground = muted_fg;
        tc.tab_foreground = muted_fg;
        tc.scrollbar_thumb = border;
        tc.scrollbar_thumb_hover = muted_fg;

        // 13–14. hover_surface -> --accent (hover/selection surface, NOT theme highlight)
        tc.accent = hover;
        tc.accent_foreground = text;
        tc.list_hover = hover;
        tc.list_active = hover;
        tc.table_hover = hover;
        tc.table_active = hover;
        tc.sidebar_accent = hover;
        tc.sidebar_accent_foreground = text;
        tc.tab_active = hover;
        tc.list_highlight_foreground = text;

        // 15, 24. error -> --destructive / --lh-error
        tc.danger = error;
        tc.danger_hover = error.opacity(0.88);
        tc.danger_active = error.opacity(0.80);
        tc.danger_foreground = error_fg;
        tc.button_danger = error;
        tc.button_danger_hover = error.opacity(0.88);
        tc.button_danger_active = error.opacity(0.80);
        tc.button_danger_foreground = error_fg;
        tc.red = error;

        // 16–17. border -> --border / --input
        tc.border = border;
        tc.input = border;
        tc.sidebar_border = border;
        tc.title_bar_border = border;
        tc.status_bar_border = border;
        tc.table_row_border = border;
        tc.window_border = border;
        tc.list_active_border = border;
        tc.table_active_border = border;

        // 18–19. accent -> --ring / --lh-accent
        tc.ring = lh_accent;
        tc.drag_border = lh_accent;
        tc.drop_target = lh_accent.opacity(0.15);
        tc.switch = lh_accent;
        tc.switch_thumb = text;
        tc.selection = lh_accent.opacity(0.25);

        // 25. success -> --lh-success
        tc.success = success;
        tc.success_hover = success.opacity(0.85);
        tc.success_active = success.opacity(0.75);
        tc.success_foreground = success_fg;
        tc.button_success = success;
        tc.button_success_hover = success.opacity(0.85);
        tc.button_success_active = success.opacity(0.75);
        tc.button_success_foreground = success_fg;
        tc.green = success;

        // 26. warning -> --lh-warning
        tc.warning = warning;
        tc.warning_hover = warning.opacity(0.85);
        tc.warning_active = warning.opacity(0.75);
        tc.warning_foreground = warning_fg;
        tc.button_warning = warning;
        tc.button_warning_hover = warning.opacity(0.85);
        tc.button_warning_active = warning.opacity(0.75);
        tc.button_warning_foreground = warning_fg;
        tc.yellow = warning;
    });

    cx.set_global(LhTheme {
        mode,
        background: bg,
        surface,
        hover_surface: hover,
        border,
        text,
        text_muted: muted_fg,
        lh_accent,
        lh_line_strong: text,
        lh_ink_strong,
        lh_ink_italic,
        lh_ink_code,
        lh_error: error,
        lh_success: success,
        lh_warning: warning,
        code_bg,
        prose_font,
        mono_font,
        title_font,
        prose_size: appearance.prose_font_size,
        heading_weight: weight_from_u16(appearance.heading_weight),
        session_name_serif: appearance.session_name_serif,
        compact_session_list: appearance.compact_session_list,
        transcript_max_rem: appearance.transcript_max_rem,
        expand_agent_thinking: appearance.expand_agent_thinking,
        expand_user_thinking: appearance.expand_user_thinking,
    });
}

/// Render the two-tone LearnHarness mark (`learnharness/components/lh-mark.tsx`).
pub fn render_lh_mark(size_px: f32, line_strong: Hsla) -> impl IntoElement {
    let spiral_gray: Hsla = rgba(0x949494ff).into();
    div()
        .relative()
        .size(px(size_px))
        .flex_shrink_0()
        .child(
            svg()
                .path(LH_MARK_SPIRAL_PATH)
                .size(px(size_px))
                .text_color(spiral_gray)
                .absolute()
                .top_0()
                .left_0(),
        )
        .child(
            svg()
                .path(LH_MARK_RING_PATH)
                .size(px(size_px))
                .text_color(line_strong)
                .absolute()
                .top_0()
                .left_0(),
        )
}

#[cfg(test)]
mod tests {
    use super::{hex_to_hsla, mix_with_black};

    #[test]
    fn hex_parsing_handles_short_and_full_hex() {
        let a = hex_to_hsla("#141414");
        let b = hex_to_hsla("#e6e6e6");
        assert!(b.l > a.l);
        let c = hex_to_hsla("#fff");
        assert!(c.l > 0.99);
    }

    #[test]
    fn code_well_mix_is_darker_than_background() {
        let bg = hex_to_hsla("#141414");
        let well = mix_with_black("#141414", 0.86);
        assert!(well.l <= bg.l);
    }
}
