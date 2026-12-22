//! The page column on the left (`ui/components/nav-row.slint`).

use gpui::{
    div, prelude::FluentBuilder as _, px, svg, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled,
};

use crate::{
    assets::Icon,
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
        .gap(px(4.))
        .children(NAV.map(|(label, icon, to, badge)| {
            let selected = page == to;
            let color = if selected { t.foreground } else { t.muted_foreground };
            let (hover, on) = (t.surface_1, t.surface_2);
            let state = state.clone();
            div()
                .id(label)
                .debug_selector(move || format!("nav-{label}"))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(10.))
                .h(px(34.))
                .pl(px(12.))
                .pr(px(10.))
                .rounded(theme::RADIUS_MD)
                .when(selected, |d| d.bg(on).font_weight(FontWeight::SEMIBOLD))
                .when(!selected && !busy, |d| d.hover(move |d| d.bg(hover)))
                .when(!busy, |d| {
                    d.cursor_pointer().on_click(move |_, _, cx| {
                        state.update(cx, |s, cx| {
                            s.page = to;
                            cx.notify();
                        })
                    })
                })
                .child(svg().path(icon.path()).size(px(16.)).flex_none().text_color(color))
                .child(div().text_size(px(14.)).text_color(color).child(recorder::i18n::tr(label).into_owned()))
                .when_some(badge, |d, badge| {
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .h(px(16.))
                            .px(px(6.))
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
