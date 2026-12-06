//! Home screen (empty knowledge graph chrome) and New-session draft screens.
//!
//! Mirrors `learnharness/components/home.tsx`, `components/graph-view.tsx` (empty state + top-right chrome),
//! and `learnharness/components/new-session.tsx`.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::{prelude::FluentBuilder as _, *};

use crate::app_view::LearnHarnessApp;
use crate::composer::render_dock_shell_and_stats;
use crate::sidebar::render_sidebar_reopen_button;
use crate::theme::{LhTheme, RADIUS_LG, TEXT_BASE, TEXT_SM, TEXT_XS};

/// Render the Home screen (`/`, graph-mode chrome without canvas yet).
/// Matches `.scratch/ts-screens/home.png`.
pub fn render_home_screen(
    app: &LearnHarnessApp,
    cx: &Context<LearnHarnessApp>,
) -> impl IntoElement {
    let lh = LhTheme::global(cx).clone();
    let muted = lh.text_muted;
    let fg = lh.text;
    let hover_bg = lh.hover_surface;
    let pill_bg = lh.surface.opacity(0.85);

    div()
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .h_full()
        .bg(lh.background)
        // Floating top-left reopen sidebar button when collapsed
        .when(!app.sidebar_open, |el| {
            el.child(
                div()
                    .absolute()
                    .top_2()
                    .left_3()
                    .child(render_sidebar_reopen_button(app, cx)),
            )
        })
        // Floating top-right chrome: Chains + Extract files… pills (inert)
        .child(
            h_flex()
                .absolute()
                .top_2()
                .right_2()
                .items_center()
                .gap_2()
                .font_family(lh.mono_font.clone())
                .child(
                    h_flex()
                        .id("home-chains-pill")
                        .h(px(36.0))
                        .items_center()
                        .gap(px(6.0))
                        .px_3()
                        .rounded(px(RADIUS_LG))
                        .border_1()
                        .border_color(lh.border)
                        .bg(pill_bg)
                        .text_size(px(TEXT_SM))
                        .text_color(muted)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg).text_color(fg))
                        .tooltip(|window, cx| Tooltip::new("Not ported yet").build(window, cx))
                        .child(Icon::new(LucideIcon::ListTree).size(px(14.0)))
                        .child("Chains"),
                )
                .child(
                    h_flex()
                        .id("home-extract-pill")
                        .h(px(36.0))
                        .items_center()
                        .gap(px(6.0))
                        .px_3()
                        .rounded(px(RADIUS_LG))
                        .border_1()
                        .border_color(lh.border)
                        .bg(pill_bg)
                        .text_size(px(TEXT_SM))
                        .text_color(muted)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg).text_color(fg))
                        .tooltip(|window, cx| Tooltip::new("Not ported yet").build(window, cx))
                        .child(Icon::new(LucideIcon::Waypoints).size(px(14.0)))
                        .child("Extract files…"),
                ),
        )
        // Centered empty Knowledge graph state
        .child(
            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .items_center()
                .justify_center()
                .pb(px(80.0))
                .gap_2()
                .font_family(lh.mono_font.clone())
                .child(
                    Icon::new(LucideIcon::Waypoints)
                        .size(px(40.0))
                        .text_color(muted.opacity(0.4)),
                )
                .child(
                    div()
                        .pt_1()
                        .text_size(px(TEXT_BASE))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .child("Knowledge graph"),
                )
                .child(
                    div()
                        .text_size(px(TEXT_SM))
                        .text_color(muted)
                        .child("Start a session to begin learning."),
                )
                .child(
                    div()
                        .max_w(px(360.0))
                        .text_center()
                        .text_size(px(TEXT_XS))
                        .text_color(muted.opacity(0.85))
                        .child("Attach your material with the paperclip or drag and drop."),
                ),
        )
        // Bottom floating dock (max-w 46rem, pb-5, leading TEACH|PRACTICE switch)
        .child(
            div()
                .w_full()
                .pb_5()
                .child(render_dock_shell_and_stats(
                    app,
                    true,  // is_home
                    false, // is_session
                    app.home_practice_mode,
                    cx,
                )),
        )
}

/// Render the New Session draft screen (`/chat/new` or `/chat/new?mode=practice`).
/// Matches `.scratch/ts-screens/new-teach.png` and `new-practice.png`.
pub fn render_new_session_screen(
    app: &LearnHarnessApp,
    practice: bool,
    cx: &Context<LearnHarnessApp>,
) -> impl IntoElement {
    let lh = LhTheme::global(cx).clone();
    let title = if practice {
        "New practice session"
    } else {
        "New session"
    };
    let description = if practice {
        "Pick nodes from your knowledge graph, describe what you want to practice, or bring your own problem."
    } else {
        "The teacher will open by probing what you already know."
    };

    div()
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .h_full()
        .bg(lh.background)
        // Floating top-left reopen sidebar button when collapsed (no TopBar on draft!)
        .when(!app.sidebar_open, |el| {
            el.child(
                div()
                    .absolute()
                    .top_2()
                    .left_3()
                    .child(render_sidebar_reopen_button(app, cx)),
            )
        })
        // Centered empty state positioned right above the bottom dock (matching new-teach.png)
        .child(
            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .items_center()
                .justify_end()
                .pb(px(110.0))
                .px_6()
                .gap_1p5()
                .font_family(lh.mono_font.clone())
                .child(
                    div()
                        .text_size(px(TEXT_SM))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(lh.text)
                        .child(title),
                )
                .child(
                    div()
                        .max_w(px(640.0))
                        .text_center()
                        .text_size(px(TEXT_SM))
                        .text_color(lh.text_muted)
                        .child(description),
                ),
        )
        // Bottom dock (max-w 46rem, pb-4, no leading mode switch)
        .child(
            div()
                .w_full()
                .pb_4()
                .child(render_dock_shell_and_stats(
                    app,
                    false, // is_home
                    false, // is_session
                    practice,
                    cx,
                )),
        )
}
