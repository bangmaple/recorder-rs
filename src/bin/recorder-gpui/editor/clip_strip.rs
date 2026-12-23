//! The clip cards (`ui/components/clip-strip.slint`): the clips that are joined, in order, with an Add files button.
//! The editor owns the order and the selection; this only reports what was clicked.

use recorder::i18n::{tr};
use gpui::{
    prelude::FluentBuilder as _,
    div, px, svg, Context, ElementId, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Subscription, Window,
};
use gpui_component::{
    button::Button,
    scroll::ScrollableElement,
    Disableable, Sizable,
};
use recorder::app::editor::Edit;

use crate::{assets::Icon, state::AppState, theme};

/// Select, add, remove and reorder clips.
pub struct ClipStrip {
    state: Entity<AppState>,
    scroll: ScrollHandle,
    _observe: Subscription,
}

impl ClipStrip {
    pub fn new(state: Entity<AppState>, _: &mut Window, cx: &mut Context<Self>) -> ClipStrip {
        ClipStrip {
            _observe: cx.observe(&state, |_, _, cx| cx.notify()),
            state,
            scroll: ScrollHandle::new(),
        }
    }

    /// 22 px icon button inside a card. A disabled one still takes the click, so it cannot select the card underneath.
    fn mini(&self, i: usize, what: &'static str, icon: Icon, edit: Option<Edit>, cx: &Context<Self>) -> impl IntoElement {
        let t = theme::current(cx);
        let state = self.state.clone();
        let enabled = edit.is_some();
        let ring = t.ring;
        div()
            .id(SharedString::from(format!("clip-{i}-{what}")))
            .debug_selector(move || format!("clip-{i}-{what}"))
            .size(px(22.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::RADIUS_SM)
            .border_1()
            .border_color(gpui::transparent_black())
            .when(enabled, |d| d.tab_index(0).focus_visible(move |d| d.border_color(ring)))
            .opacity(if enabled { 1.0 } else { 0.3 })
            .hover(|s| if enabled { s.bg(t.surface_3).cursor_pointer() } else { s.cursor_default() })
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                if let Some(edit) = edit.clone() {
                    state.update(cx, |s, cx| s.edit_session(edit, cx));
                }
            })
            .child(svg().path(icon.path()).size(px(14.)).text_color(t.muted_foreground))
    }
}

impl Render for ClipStrip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme::current(cx);
        let s = self.state.read(cx);
        let locked = s.ed.export.view.exporting;
        let (clips, selected) = s.ed.editor.view().map_or((Vec::new(), 0), |v| (v.clips, v.selected));
        let count = clips.len();
        let cards = clips.into_iter().enumerate().map(|(i, (name, duration))| {
            let n = i32::try_from(i).unwrap_or(i32::MAX);
            let state = self.state.clone();
            let chosen = i == selected;
            let remove = (count > 1 && !locked).then_some(Edit::RemoveClip(n));
            let left = (i > 0 && !locked).then(|| Edit::MoveClip(n, n - 1));
            let right = (i + 1 < count && !locked).then(|| Edit::MoveClip(n, n + 1));
            let border = if chosen { 2. } else { 1. };
            // Slint places the buttons from the card's outer edge, gpui from inside the border
            let (edge, inner) = (px(6. - border), px(32. - border));
            let card = if chosen { div().border_2() } else { div().border_1() };
            let ring = t.ring;
            card
                .id(ElementId::NamedInteger("clip".into(), i as u64))
                .debug_selector(move || format!("clip-{i}"))
                .relative()
                .flex_none()
                .w(px(168.))
                .h(px(52.))
                .rounded(theme::RADIUS_MD)
                .cursor_pointer()
                .tab_index(0)
                .focus_visible(move |d| d.border_color(ring))
                .border_color(if chosen { t.info } else { t.border_hairline })
                .bg(if chosen { t.surface_3 } else { t.card })
                .hover(|s| if chosen { s } else { s.bg(t.surface_2) })
                .on_click(move |_, _, cx| state.update(cx, |s, cx| s.edit_session(Edit::SelectClip(n), cx)))
                .child(
                    div()
                        .absolute()
                        .left(px(10.))
                        .top(px(8.))
                        .right(px(32.))
                        .truncate()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.foreground)
                        .child(SharedString::from(name)),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(10.))
                        .top(px(30.))
                        .text_size(px(12.))
                        .text_color(t.muted_foreground)
                        .child(SharedString::from(duration)),
                )
                .child(div().absolute().right(edge).top(px(4.)).child(self.mini(i, "remove", Icon::X, remove, cx)))
                .child(div().absolute().right(inner).top(px(26.)).child(self.mini(i, "left", Icon::ChevronLeft, left, cx)))
                .child(div().absolute().right(edge).top(px(26.)).child(self.mini(i, "right", Icon::ChevronRight, right, cx)))
        });
        let cards: Vec<_> = cards.collect();
        let add = self.state.clone();
        div()
            .flex()
            .h(px(72.))
            .gap(px(8.))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(
                        div()
                            .id("clip-scroll")
                            .debug_selector(|| "clip-scroll".into())
                            .size_full()
                            .flex()
                            .items_start()
                            .gap(px(8.))
                            .overflow_x_scroll()
                            .track_scroll(&self.scroll)
                            .children(cards),
                    )
                    .horizontal_scrollbar(&self.scroll),
            )
            .child(
                div().flex_none().child(
                    div().debug_selector(|| "clip-add".into()).child(
                        Button::new("clip-add")
                            .outline()
                            .small()
                            .icon(gpui_component::Icon::empty().path(Icon::Plus.path()))
                            .label(tr("Add files").into_owned())
                            .disabled(locked)
                            .on_click(move |_, window, cx| add.update(cx, |s, cx| s.add_clips(Some(window), cx))),
                    ),
                ),
            )
    }
}

#[cfg(all(test, feature = "gpui-test", target_os = "linux"))]
mod tests;
