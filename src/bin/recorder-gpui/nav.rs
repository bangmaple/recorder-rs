//! The page column on the left (`ui/components/nav-row.slint`) and the way to the Simple panel below it.

use gpui::{
    div, prelude::FluentBuilder as _, px, svg, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled,
};

use recorder::{i18n::tr, settings::UiMode};

use crate::{
    assets::Icon,
    modal::{act, button, Look},
    state::{AppState, Page},
    theme::{self, Tokens},
};

/// Label, icon, page and badge, in order.
pub const NAV: [(&str, Icon, Page, Option<&str>); 9] = [
    ("Home", Icon::House, Page::Home, None), // tr
    ("Games", Icon::Gamepad2, Page::Games, None), // tr
    ("General", Icon::Settings, Page::General, None), // tr
    ("Video", Icon::Film, Page::Video, None), // tr
    ("Audio", Icon::AudioLines, Page::Audio, None), // tr
    ("Agents", Icon::Bot, Page::Agents, None), // tr
    ("Editor", Icon::Scissors, Page::Editor, Some("new")), // tr
    ("Meetings", Icon::Users, Page::Meetings, None), // tr
    ("About", Icon::Info, Page::About, None), // tr
];

/// The rows; disabled only while the app is busy.
pub fn nav(state: &Entity<AppState>, page: Page, busy: bool, t: &Tokens) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .children(NAV.map(|(label, icon, to, badge)| {
            let selected = page == to;
            let color = if selected { t.foreground } else { t.muted_foreground };
            let (hover, on, ring) = (t.surface_1, t.surface_2, t.ring);
            let state = state.clone();
            div()
                .id(label)
                .debug_selector(move || format!("nav-{label}"))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(10.))
                .min_h(px(32.))
                .pl(px(10.))
                .pr(px(8.))
                .rounded(theme::RADIUS_MD)
                .border_2()
                .border_color(gpui::transparent_black())
                // a badge leaves the name less room
                .when(badge.is_some(), |d| d.gap(px(6.)).pr(px(4.)))
                .when(selected, |d| d.bg(on).font_weight(FontWeight::SEMIBOLD))
                .when(!selected && !busy, |d| d.hover(move |d| d.bg(hover)))
                .when(!busy, |d| {
                    d.cursor_pointer().tab_index(0).focus_visible(move |d| d.border_color(ring)).on_click(move |_, _, cx| {
                        state.update(cx, |s, cx| {
                            s.page = to;
                            cx.notify();
                        })
                    })
                })
                .child(svg().path(icon.path()).size(px(16.)).flex_none().text_color(color))
                // "Trình chỉnh sửa" and its badge are wider than the column: the name takes a second line
                .child(div().min_w_0().line_height(px(14.)).text_size(px(14.)).text_color(color).child(tr(label).into_owned()))
                .when_some(badge, |d, badge| {
                    d.child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .h(px(16.))
                            .px(px(4.))
                            .rounded(px(8.))
                            .bg(t.info)
                            .text_color(t.on_accent)
                            .text_size(px(10.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(badge),
                    )
                })
        }))
}

/// "Simple mode", or "Back to Simple" while only peeking at this layout.
pub fn mode_button(state: &Entity<AppState>, peek: bool, t: &Tokens) -> impl IntoElement {
    let state = state.clone();
    let switch = act(move |window, cx| {
        state.update(cx, |s, cx| {
            if peek {
                s.back_to_simple(window, cx)
            } else {
                s.set_ui_mode(UiMode::Simple, window, cx)
            }
        })
    });
    let (id, label) = if peek { ("back-to-simple", tr("Back to Simple")) } else { ("nav-simple", tr("Simple mode")) };
    // 13 px and narrow sides: the longest translation has to fit the 160 px column
    button(id, label.into_owned(), Look::Outline, true, None, t, switch).flex_none().px(px(4.)).text_size(px(13.))
}
