//! LearnHarness GPUI desktop application binary (`learnharness`).
//!
//! Launches a single 1440×900 window (min 640×600) styled with the active
//! LearnHarness theme and bundled fonts (JetBrains Mono, Source Sans 3,
//! CMU Serif Bold), backed by the in-process [`lh_server::App`] service.

mod app_view;
mod assets;
mod composer;
mod dictation;
mod format;
mod graph_view;
mod home;
mod math_plugin;
mod mermaid_plugin;
mod plan_view;
mod question_card;
mod question_layout_gpui;
mod runtime;
mod settings;
mod sidebar;
mod stage;
mod theme;
mod transcript;

use clap::Parser;
use gpui_kit::*;
use lh_server::AppConfig;
use tracing_subscriber::EnvFilter;

use crate::app_view::{LaunchOptions, LearnHarnessApp};
use crate::assets::{register_bundled_fonts, LhAssets};
use crate::settings::SettingsSection;
use crate::theme::sync_appearance;

#[derive(Parser, Debug)]
#[command(name = "learnharness", about = "LearnHarness desktop application")]
struct Cli {
    /// Open the window, wait ~2 seconds, print "SMOKE OK <n chats>" and exit.
    #[arg(long)]
    smoke: bool,

    /// Open a specific session id immediately at startup.
    #[arg(long)]
    open: Option<String>,

    /// Open the new-session draft screen (`teach` or `practice`).
    #[arg(long, value_name = "MODE")]
    new: Option<String>,

    /// Open the Settings modal at startup.
    #[arg(long)]
    settings: bool,

    /// Optional Settings tab (`providers`, `agent`, `appearance`, `graph`, `keyboard`, `general`).
    #[arg(long, value_name = "TAB")]
    settings_tab: Option<String>,

    /// Window size as `WxH` (default `1440x900`).
    #[arg(long, default_value = "1440x900")]
    size: String,
}

fn parse_size(s: &str) -> (f32, f32) {
    let mut parts = s.split(['x', 'X']);
    let w = parts
        .next()
        .and_then(|v| v.parse::<f32>().ok())
        .filter(|&v| v >= 320.0)
        .unwrap_or(1440.0);
    let h = parts
        .next()
        .and_then(|v| v.parse::<f32>().ok())
        .filter(|&v| v >= 320.0)
        .unwrap_or(900.0);
    (w, h)
}

fn parse_settings_tab(s: &str) -> SettingsSection {
    match s.to_lowercase().as_str() {
        "agent" => SettingsSection::Agent,
        "appearance" => SettingsSection::Appearance,
        "graph" => SettingsSection::Graph,
        "keyboard" => SettingsSection::Keyboard,
        "general" => SettingsSection::General,
        "core-plugins" | "core" => SettingsSection::CorePlugins,
        "community-plugins" | "plugins" => SettingsSection::CommunityPlugins,
        _ => SettingsSection::Providers,
    }
}

fn main() {
    let cli = Cli::parse();

    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("lh_app=info,lh_server=info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();

    let (win_w, win_h) = parse_size(&cli.size);
    let new_session = cli
        .new
        .as_deref()
        .map(|m| m.eq_ignore_ascii_case("practice"));
    let launch = LaunchOptions {
        smoke: cli.smoke,
        open_chat: cli.open,
        new_session,
        open_settings: cli.settings,
        settings_section: cli.settings_tab.as_deref().map(parse_settings_tab),
    };

    // Load the active LearnHarness theme synchronously before opening the first window
    // so there is zero wrong-theme first frame (TS `readThemeBoot`).
    let boot_config = AppConfig::from_env();
    let boot_appearance = lh_server::load_appearance(&boot_config.data_dir);

    gpui_kit::application()
        .with_assets(LhAssets)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            register_bundled_fonts(cx);
            sync_appearance(&boot_appearance, cx);

            let bounds = Bounds::centered(None, size(px(win_w), px(win_h)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(640.0), px(600.0))),
                titlebar: Some(TitlebarOptions {
                    title: Some("LearnHarness".into()),
                    ..Default::default()
                }),
                app_id: Some("learnharness".to_string()),
                focus: true,
                show: true,
                ..Default::default()
            };

            if let Err(err) = gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| LearnHarnessApp::new(launch.clone(), window, cx))
            }) {
                tracing::error!(error = %err, "failed to open LearnHarness window");
                eprintln!("failed to open window: {err}");
                cx.quit();
            }
        });
}

#[cfg(test)]
mod tests {
    use super::parse_size;

    #[test]
    fn parse_size_handles_valid_and_fallback() {
        assert_eq!(parse_size("1440x900"), (1440.0, 900.0));
        assert_eq!(parse_size("1280X720"), (1280.0, 720.0));
        assert_eq!(parse_size("bad"), (1440.0, 900.0));
    }
}
