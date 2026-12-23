//! Home (`ui/pages/home.slint`): the tab strip and the six recording-mode tiles.

use recorder::i18n::{tr};
use gpui::{
    div, prelude::FluentBuilder as _, px, svg, Div, Entity, FocusHandle, FontWeight, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, SharedString, StatefulInteractiveElement, Styled,
};
use gpui_component::tooltip::Tooltip;
use recorder::platform::caps::Capability;

use crate::{
    assets::Icon,
    state::AppState,
    theme::{self, Tokens},
};

const TABS: [&str; 4] = ["Get started", "Videos", "Images", "Audios"]; // tr

/// Label, icon and the capability the mode needs, in the order of the mode numbers.
const TILES: [(&str, Icon, Option<Capability>); 6] = [
    ("Rectangle area", Icon::SquareDashed, Some(Capability::AreaCapture)), // tr
    ("Fullscreen", Icon::Monitor, None), // tr
    ("Specific window", Icon::AppWindow, Some(Capability::WindowCapture)), // tr
    ("Device recording", Icon::HdmiPort, Some(Capability::DeviceCapture)), // tr
    ("Game recording", Icon::Gamepad2, Some(Capability::GameLibrary)), // tr
    ("Audio only", Icon::AudioLines, None), // tr
];

fn pick_tab(state: &Entity<AppState>, tab: usize, cx: &mut gpui::App) {
    state.update(cx, |s, cx| {
        if !s.busy {
            s.home_tab = tab;
            cx.notify();
        }
    });
}

/// The segmented control; Left and Right wrap around once a tab was clicked.
fn tabs(state: &Entity<AppState>, s: &AppState, focus: &FocusHandle, t: &Tokens) -> Div {
    let (current, busy) = (s.home_tab, s.busy);
    let keys = state.clone();
    let ring = t.ring;
    let items = TABS.iter().enumerate().map(|(i, label)| {
        let active = i == current;
        let hover = t.surface_1;
        let (state, focus) = (state.clone(), focus.clone());
        div()
            .id(("home-tab", i))
            .debug_selector(move || format!("tab-{i}"))
            .flex()
            .items_center()
            .justify_center()
            .min_w(px(100.))
            .px(px(12.))
            .h_full()
            .rounded(theme::RADIUS_MD)
            .text_size(px(14.))
            .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
            .text_color(if active { t.foreground } else { t.muted_foreground })
            .when(active, |d| d.bg(t.background).shadow_sm())
            .when(!busy, |d| {
                d.cursor_pointer()
                    .when(!active, |d| d.hover(move |d| d.bg(hover)))
                    .on_click(move |_, window, cx| {
                        window.focus(&focus, cx);
                        pick_tab(&state, i, cx);
                    })
            })
            .child(tr(label).into_owned())
    });
    div().flex().child(
        div()
            .debug_selector(|| "tabs".into())
            .track_focus(focus)
            .on_key_down(move |event: &KeyDownEvent, _, cx| {
                let step = match event.keystroke.key.as_str() {
                    "left" => TABS.len() - 1,
                    "right" => 1,
                    _ => return,
                };
                let tab = (keys.read(cx).home_tab + step) % TABS.len();
                pick_tab(&keys, tab, cx);
            })
            .flex()
            .gap(px(4.))
            // 2 px of the padding is the focus ring
            .p(px(2.))
            .border_2()
            .border_color(gpui::transparent_black())
            .focus_visible(move |d| d.border_color(ring))
            .h(px(36.))
            .rounded(theme::RADIUS_LG)
            .bg(t.muted)
            .children(items),
    )
}

/// `ui/components/tile.slint`; a reason dims the tile and is its hint.
fn tile(state: &Entity<AppState>, s: &AppState, mode: usize, t: &Tokens) -> impl IntoElement {
    let (label, icon, needs) = TILES[mode];
    let reason: SharedString = needs.map_or("", |c| s.reasons.get(c)).to_owned().into();
    let usable = reason.is_empty();
    let active = s.controls.record_mode == mode as i32;
    let (hover, ring) = (t.surface_1, t.ring);
    let state = state.clone();
    div()
        .id(("tile", mode))
        .debug_selector(move || format!("tile-{mode}"))
        .relative()
        .flex()
        .flex_1()
        // a long translation wraps instead of pushing the last tile out of the window
        .min_w_0()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .rounded(theme::RADIUS_LG)
        .bg(t.card)
        .when(active, |d| d.border_2().border_color(t.foreground))
        .when(!active, |d| d.border_1().border_color(t.border_hairline))
        .when(!usable, |d| {
            d.opacity(0.4).tooltip(move |window, cx| {
                let reason = reason.clone();
                Tooltip::element(move |_, _| div().debug_selector(|| "hint".into()).child(reason.clone()))
                    .build(window, cx)
            })
        })
        .when(usable, |d| {
            d.cursor_pointer()
                .tab_index(0)
                .focus_visible(move |d| d.border_2().border_color(ring))
                .hover(move |d| d.bg(hover))
                .on_click(move |_, _, cx| state.update(cx, |s, cx| s.pick_mode(mode as i32, cx)))
        })
        .child(svg().path(icon.path()).size(px(28.)).flex_none().text_color(t.foreground))
        .child(div().max_w_full().px(px(4.)).text_center().text_size(px(13.)).text_color(t.muted_foreground).child(tr(label).into_owned()))
        .child(
            div()
                .absolute()
                .top(px(6.))
                .left(px(6.))
                .flex()
                .items_center()
                .justify_center()
                .size(px(18.))
                .rounded(px(4.))
                .bg(t.surface_3)
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.foreground)
                .child(SharedString::from((mode + 1).to_string())),
        )
}

pub fn home(state: &Entity<AppState>, s: &AppState, focus: &FocusHandle, t: &Tokens) -> impl IntoElement {
    let row = |first: usize| {
        div()
            .flex()
            .flex_1()
            .min_h(px(80.))
            .gap(px(10.))
            .children((first..first + 3).map(|mode| tile(state, s, mode, t)))
    };
    div()
        .size_full()
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(tabs(state, s, focus, t))
        .when(s.home_tab > 0, |d| d.child(crate::videos::page(state, s, t)))
        .when(s.home_tab == 0, |d| {
            d.child(
                div()
                    .flex()
                    .flex_1()
                    .flex_col()
                    .gap(px(10.))
                    .child(row(0))
                    .child(row(3)),
            )
            .child(
                div()
                    .debug_selector(|| "caption".into())
                    .flex_none()
                    .w_full()
                    .text_center()
                    .text_size(px(13.))
                    .text_color(t.muted_foreground)
                    .child(tr("Select the recording mode you want to use.").into_owned()),
            )
        })
}
