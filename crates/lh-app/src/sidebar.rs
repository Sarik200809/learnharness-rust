//! Left navigation sidebar (288px, inline, collapsible).
//!
//! Mirrors `learnharness/components/sidebar.tsx` and `components/activity-dock.tsx`.

use chrono::Utc;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    Icon, h_flex,
    input::Input,
    menu::{ContextMenuExt as _, PopupMenuItem},
    scroll::ScrollableElement as _,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::{prelude::FluentBuilder as _, *};
use lh_server::ChatSummary;

use crate::app_view::{BackendStatus, LearnHarnessApp, Route, SessionKindFilter};
use crate::theme::{LhTheme, RADIUS_MD, RADIUS_SM, TEXT_SM, TEXT_XS, render_lh_mark};

/// Compute the sidebar row's second-line status text (`sidebar.tsx:295 sessionMeta`).
pub fn session_meta(chat: &ChatSummary, now: chrono::DateTime<Utc>) -> String {
    let ago = lh_core::time::time_ago(&chat.updated_at, now);
    if chat.pending_question {
        if ago.is_empty() {
            "Waiting for input".to_string()
        } else {
            format!("Waiting for input · {ago}")
        }
    } else if chat.practice && chat.pending_problem {
        if ago.is_empty() {
            "Problem waiting".to_string()
        } else {
            format!("Problem waiting · {ago}")
        }
    } else if chat.busy {
        "Working…".to_string()
    } else {
        ago
    }
}

/// Fuzzy subsequence match (case-insensitive) matching `sidebar.tsx` session search.
pub fn fuzzy_matches(title: &str, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    let t = title.to_lowercase();
    if t.contains(&q) {
        return true;
    }
    let mut chars = q.chars();
    let mut current = chars.next();
    for ch in t.chars() {
        if Some(ch) == current {
            current = chars.next();
            if current.is_none() {
                return true;
            }
        }
    }
    false
}

/// Floating reopen toggle when the sidebar is collapsed (`sidebar.tsx` `SidebarToggle`).
pub fn render_sidebar_reopen_button(
    app: &LearnHarnessApp,
    cx: &Context<LearnHarnessApp>,
) -> impl IntoElement {
    let lh = LhTheme::global(cx);
    let hover_bg = lh.hover_surface;
    let fg = lh.text;
    let muted = lh.text_muted;
    let _ = app;
    div()
        .id("sidebar-reopen-btn")
        .flex()
        .size(px(36.0))
        .items_center()
        .justify_center()
        .rounded(px(RADIUS_MD))
        .cursor_pointer()
        .text_color(muted)
        .hover(move |s| s.bg(hover_bg).text_color(fg))
        .tooltip(|window, cx| Tooltip::new("Open sidebar").build(window, cx))
        .on_click(cx.listener(|this, _, _, cx| {
            this.sidebar_open = true;
            cx.notify();
        }))
        .child(Icon::new(LucideIcon::PanelLeftOpen).size(px(16.0)))
}

/// Render the 288px left navigation sidebar (`learnharness/components/sidebar.tsx`).
pub fn render_sidebar(app: &LearnHarnessApp, cx: &Context<LearnHarnessApp>) -> AnyElement {
    if !app.sidebar_open {
        return div().into_any_element();
    }

    let lh = LhTheme::global(cx).clone();
    let entity = cx.entity().clone();
    let now = Utc::now();
    let query = app.sidebar_search.read(cx).value().to_string();
    let compact = lh.compact_session_list;

    let filtered_chats: Vec<&ChatSummary> = app
        .chats
        .iter()
        .filter(|chat| match app.sidebar_filter {
            SessionKindFilter::All => true,
            SessionKindFilter::Teach => !chat.practice,
            SessionKindFilter::Practice => chat.practice,
        })
        .filter(|chat| fuzzy_matches(&chat.title, &query))
        .collect();

    let mut sessions_col = v_flex().w_full();
    if matches!(app.backend_status, BackendStatus::Starting) && app.chats.is_empty() {
        sessions_col = sessions_col.child(
            div()
                .px_4()
                .py_4()
                .font_family(lh.mono_font.clone())
                .text_size(px(TEXT_XS))
                .text_color(lh.text_muted)
                .child("Loading…"),
        );
    } else if filtered_chats.is_empty() {
        let empty_msg = if !query.trim().is_empty() {
            "No sessions match."
        } else {
            "No sessions yet."
        };
        sessions_col = sessions_col.child(
            div()
                .px_4()
                .py_4()
                .font_family(lh.mono_font.clone())
                .text_size(px(TEXT_XS))
                .text_color(lh.text_muted)
                .child(empty_msg),
        );
    } else {
        for chat in filtered_chats {
            let chat_id = chat.id.clone();
            let chat_id_select = chat_id.clone();
            let chat_id_rename = chat_id.clone();
            let chat_id_delete = chat_id.clone();
            let entity_ctx = entity.clone();

            let is_active = matches!(&app.route, Route::Chat(id) if id == &chat.id);
            let is_renaming = app.renaming_chat_id.as_deref() == Some(chat.id.as_str());
            let title = if chat.title.trim().is_empty() {
                "Untitled session".to_string()
            } else {
                chat.title.clone()
            };
            let meta = session_meta(chat, now);
            let practice = chat.practice;
            let hover_bg = lh.hover_surface;
            let active_bg = if is_active || is_renaming {
                lh.hover_surface
            } else {
                gpui_kit::transparent_black()
            };

            let row = if is_renaming {
                h_flex()
                    .id(ElementId::Name(format!("chat-rename-row-{chat_id}").into()))
                    .w_full()
                    .items_center()
                    .px_3()
                    .when(compact, |el| el.h(px(32.0)))
                    .when(!compact, |el| el.py_2())
                    .bg(lh.hover_surface)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .w_full()
                                    .border_b_1()
                                    .border_color(lh.border)
                                    .font_family(if compact {
                                        lh.mono_font.clone()
                                    } else {
                                        lh.prose_font.clone()
                                    })
                                    .text_size(px(if compact { TEXT_SM } else { lh.prose_size }))
                                    .child(Input::new(&app.rename_input).appearance(false)),
                            )
                            .when(!compact, |el| {
                                el.child(
                                    div()
                                        .font_family(lh.mono_font.clone())
                                        .text_size(px(TEXT_XS))
                                        .text_color(lh.text_muted)
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .child(meta),
                                )
                            }),
                    )
                    .into_any_element()
            } else {
                let row_inner = h_flex()
                    .id(ElementId::Name(format!("chat-row-{chat_id}").into()))
                    .w_full()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .when(compact, |el| el.h(px(32.0)))
                    .when(!compact, |el| el.py_2())
                    .bg(active_bg)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_chat(chat_id_select.clone(), window, cx);
                    }))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.0))
                            .child(
                                div()
                                    .font_family(if compact {
                                        lh.mono_font.clone()
                                    } else {
                                        lh.prose_font.clone()
                                    })
                                    .text_size(px(if compact { TEXT_SM } else { lh.prose_size }))
                                    .line_height(relative(1.3))
                                    .text_color(lh.text)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(title),
                            )
                            .when(!compact, |el| {
                                el.child(
                                    div()
                                        .font_family(lh.mono_font.clone())
                                        .text_size(px(TEXT_XS))
                                        .line_height(relative(1.4))
                                        .text_color(lh.text_muted)
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .child(meta),
                                )
                            }),
                    )
                    .when(practice, |el| {
                        el.child(
                            Icon::new(LucideIcon::Dumbbell)
                                .size(px(14.0))
                                .text_color(lh.text_muted.opacity(0.7)),
                        )
                    })
                    .context_menu(move |menu, _window, _cx| {
                        let id_rename = chat_id_rename.clone();
                        let id_delete = chat_id_delete.clone();
                        let entity_r = entity_ctx.clone();
                        let entity_d = entity_ctx.clone();
                        menu.item(PopupMenuItem::new("Rename").on_click(move |_, window, cx| {
                            entity_r.update(cx, |this, cx| {
                                this.begin_rename_chat(id_rename.clone(), window, cx);
                            });
                        }))
                        .item(
                            PopupMenuItem::new("Delete…")
                                .danger()
                                .on_click(move |_, _, cx| {
                                    entity_d.update(cx, |this, cx| {
                                        this.delete_chat(id_delete.clone(), cx);
                                    });
                                }),
                        )
                    });

                row_inner.into_any_element()
            };

            sessions_col = sessions_col.child(row);
        }
    }

    let hover_bg = lh.hover_surface;
    let fg = lh.text;
    let muted = lh.text_muted;

    v_flex()
        .w(px(288.0))
        .h_full()
        .flex_shrink_0()
        .bg(lh.background)
        .border_r_1()
        .border_color(lh.border)
        .font_family(lh.mono_font.clone())
        // 1. Wordmark band (60px total height: py-3 + size-9 = 60px)
        .child(
            h_flex()
                .h(px(60.0))
                .w_full()
                .flex_shrink_0()
                .items_center()
                .justify_between()
                .px_4()
                .child(
                    div()
                        .id("sidebar-home-mark")
                        .flex()
                        .size(px(36.0))
                        .items_center()
                        .justify_center()
                        .rounded(px(RADIUS_MD))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .tooltip(|window, cx| Tooltip::new("Home").build(window, cx))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.go_home(window, cx);
                        }))
                        .child(render_lh_mark(24.0, lh.lh_line_strong)),
                )
                .child(
                    div()
                        .id("sidebar-collapse-btn")
                        .flex()
                        .size(px(36.0))
                        .items_center()
                        .justify_center()
                        .rounded(px(RADIUS_MD))
                        .cursor_pointer()
                        .text_color(muted)
                        .hover(move |s| s.bg(hover_bg).text_color(fg))
                        .tooltip(|window, cx| Tooltip::new("Close sidebar").build(window, cx))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sidebar_open = false;
                            cx.notify();
                        }))
                        .child(Icon::new(LucideIcon::PanelLeftClose).size(px(16.0))),
                ),
        )
        // 2. + TEACHING and PRACTICE rows
        .child(
            v_flex()
                .px_3()
                .pb_3()
                .gap(px(2.0))
                .child(
                    h_flex()
                        .id("sidebar-new-teach")
                        .w_full()
                        .items_center()
                        .gap(px(6.0))
                        .rounded(px(RADIUS_MD))
                        .px_2()
                        .py(px(6.0))
                        .cursor_pointer()
                        .text_size(px(TEXT_XS))
                        .text_color(muted)
                        .hover(move |s| s.bg(hover_bg).text_color(fg))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_new_session(false, window, cx);
                        }))
                        .child(Icon::new(LucideIcon::Plus).size(px(12.0)))
                        .child("TEACHING"),
                )
                .child(
                    h_flex()
                        .id("sidebar-new-practice")
                        .w_full()
                        .items_center()
                        .gap(px(6.0))
                        .rounded(px(RADIUS_MD))
                        .px_2()
                        .py(px(6.0))
                        .cursor_pointer()
                        .text_size(px(TEXT_XS))
                        .text_color(muted)
                        .hover(move |s| s.bg(hover_bg).text_color(fg))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_new_session(true, window, cx);
                        }))
                        .child(Icon::new(LucideIcon::Dumbbell).size(px(12.0)))
                        .child("PRACTICE"),
                ),
        )
        // 3. SESSIONS label + search input + add-folder button (inert)
        .child(
            h_flex()
                .mx_3()
                .mb_2()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_size(px(TEXT_XS))
                        .text_color(muted.opacity(0.75))
                        .child("SESSIONS"),
                )
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .h(px(24.0))
                        .items_center()
                        .gap_1()
                        .px_1p5()
                        .rounded(px(RADIUS_SM))
                        .border_1()
                        .border_color(lh.border)
                        .bg(lh.background)
                        .child(
                            Icon::new(LucideIcon::Search)
                                .size(px(12.0))
                                .text_color(muted.opacity(0.7)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(lh.mono_font.clone())
                                .text_size(px(TEXT_XS))
                                .child(Input::new(&app.sidebar_search).appearance(false)),
                        ),
                )
                .child(
                    div()
                        .id("sidebar-add-folder")
                        .flex()
                        .size(px(24.0))
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .rounded(px(RADIUS_SM))
                        .text_color(muted)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg).text_color(fg))
                        .tooltip(|window, cx| Tooltip::new("Not ported yet").build(window, cx))
                        .child(Icon::new(LucideIcon::FolderPlus).size(px(14.0))),
                ),
        )
        // 4. Segmented TEACHING | PRACTICE | ALL filter
        .child(
            div().mx_3().pb_2().child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(2.0))
                    .p(px(2.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(lh.border.opacity(0.6))
                    .bg(lh.background)
                    .children([
                        (SessionKindFilter::Teach, "TEACHING", "kind-filter-teach"),
                        (
                            SessionKindFilter::Practice,
                            "PRACTICE",
                            "kind-filter-practice",
                        ),
                        (SessionKindFilter::All, "ALL", "kind-filter-all"),
                    ]
                    .into_iter()
                    .map(|(filter, label, id)| {
                        let active = app.sidebar_filter == filter;
                        div()
                            .id(id)
                            .flex_1()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(RADIUS_SM))
                            .px_2()
                            .py_1()
                            .cursor_pointer()
                            .text_size(px(TEXT_XS))
                            .when(active, |el| el.bg(hover_bg).text_color(fg))
                            .when(!active, |el| {
                                el.text_color(muted).hover(move |s| s.text_color(fg))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.sidebar_filter = filter;
                                cx.notify();
                            }))
                            .child(label)
                    })),
            ),
        )
        // 5. Scrollable sessions list
        .child(
            div()
                .id("sidebar-sessions-scroll")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scrollbar()
                .child(sessions_col),
        )
        // 6. Bottom-pinned BACKGROUND AGENTS (empty header)
        .child(
            div()
                .w_full()
                .border_t_1()
                .border_color(lh.border)
                .px_3()
                .pt_2()
                .pb_1()
                .child(
                    h_flex()
                        .id("sidebar-bg-agents")
                        .items_center()
                        .gap(px(6.0))
                        .px_2()
                        .py_1()
                        .text_size(px(TEXT_XS))
                        .text_color(muted.opacity(0.75))
                        .tooltip(|window, cx| Tooltip::new("Not ported yet").build(window, cx))
                        .child(Icon::new(LucideIcon::Activity).size(px(12.0)))
                        .child("BACKGROUND AGENTS"),
                ),
        )
        // 7. Bottom-pinned SETTINGS row
        .child(
            div().px_3().pb_3().pt_1().child(
                h_flex()
                    .id("sidebar-settings-btn")
                    .items_center()
                    .gap(px(6.0))
                    .rounded(px(RADIUS_MD))
                    .px_2()
                    .py(px(6.0))
                    .cursor_pointer()
                    .text_size(px(TEXT_XS))
                    .text_color(muted)
                    .hover(move |s| s.bg(hover_bg).text_color(fg))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_settings(window, cx);
                    }))
                    .child(Icon::new(LucideIcon::Settings).size(px(12.0)))
                    .child("SETTINGS"),
            ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use lh_server::ChatSummary;

    use super::{fuzzy_matches, session_meta};

    #[test]
    fn fuzzy_match_handles_substring_and_subsequence() {
        assert!(fuzzy_matches("Bayesian Knowledge Tracing", ""));
        assert!(fuzzy_matches("Bayesian Knowledge Tracing", "know"));
        assert!(fuzzy_matches("Bayesian Knowledge Tracing", "bkt"));
        assert!(!fuzzy_matches("Bayesian Knowledge Tracing", "xyz"));
    }

    #[test]
    fn session_meta_matches_ts_precedence() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-06T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let base = ChatSummary {
            id: "c1".into(),
            title: "Test".into(),
            updated_at: "2026-10-10T10:00:00Z".into(),
            practice: false,
            pending_question: false,
            pending_problem: false,
            busy: false,
        };
        assert_eq!(session_meta(&base, now), "2026-10-10");

        let mut pq = base.clone();
        pq.pending_question = true;
        assert_eq!(session_meta(&pq, now), "Waiting for input · 2026-10-10");

        let mut pp = base.clone();
        pp.practice = true;
        pp.pending_problem = true;
        assert_eq!(session_meta(&pp, now), "Problem waiting · 2026-10-10");

        let mut busy = base;
        busy.busy = true;
        assert_eq!(session_meta(&busy, now), "Working…");
    }
}
