//! Our own dialogs: a scrim that swallows everything, a card that keeps the focus, and focusable buttons.

use std::rc::Rc;

use gpui::{
    black, deferred, div, prelude::FluentBuilder as _, px, AnyElement, App, ClickEvent, Div, FocusHandle,
    FontWeight, InteractiveElement, IntoElement, KeyDownEvent, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window,
};
use gpui_component::FocusTrapElement as _;

use crate::theme::{self, Tokens};

pub type Act = Rc<dyn Fn(&mut Window, &mut App)>;

pub fn act(f: impl Fn(&mut Window, &mut App) + 'static) -> Act {
    Rc::new(f)
}

#[derive(Clone, Copy, PartialEq)]
pub enum Look {
    Outline,
    Primary,
    Danger,
}

/// A button's face; the caller adds focus and click handling.
pub fn face(id: impl Into<SharedString>, label: impl Into<SharedString>, look: Look, enabled: bool, t: &Tokens) -> Stateful<Div> {
    let ring = t.ring;
    let id: SharedString = id.into();
    div()
        .id(id.clone())
        .debug_selector(move || id.into())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(36.))
        .px(px(12.))
        .rounded(theme::RADIUS_MD)
        .text_size(px(14.))
        .font_weight(FontWeight::MEDIUM)
        .border_2()
        .border_color(t.border_hairline)
        .map(|d| match look {
            Look::Outline => d.text_color(t.foreground),
            Look::Primary => d.bg(t.primary).text_color(t.primary_foreground),
            Look::Danger => d.bg(t.rec).text_color(t.on_accent),
        })
        .when(!enabled, |d| d.opacity(0.4))
        .when(enabled, |d| d.cursor_pointer())
        .focus(move |d| d.border_color(ring))
        .child(label.into())
}

/// A button the keyboard reaches by Tab; Enter and Space click it. `focus`: the caller's handle, to focus it.
pub fn button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    look: Look,
    enabled: bool,
    focus: Option<&FocusHandle>,
    t: &Tokens,
    on_click: Act,
) -> Stateful<Div> {
    face(id, label, look, enabled, t).when(enabled, |d| {
        let d = match focus {
            Some(f) => d.track_focus(&f.clone().tab_stop(true)),
            None => d.tab_index(0),
        };
        d.on_click(move |_: &ClickEvent, window, cx| on_click(window, cx))
    })
}

/// A dimmed backdrop over the whole window. A click beside the card and Escape call `dismiss`; Tab stays inside.
pub fn modal(id: &'static str, focus: &FocusHandle, card: impl IntoElement, dismiss: Act, t: &Tokens) -> AnyElement {
    layered(0, id, focus, card, dismiss, t)
}

/// A `modal` above the component library's dialogs, popups and toasts: they paint at `usize::MAX / 2` and just over.
pub fn top_modal(id: &'static str, focus: &FocusHandle, card: impl IntoElement, dismiss: Act, t: &Tokens) -> AnyElement {
    layered(usize::MAX / 2 + 2, id, focus, card, dismiss, t)
}

fn layered(priority: usize, id: &'static str, focus: &FocusHandle, card: impl IntoElement, dismiss: Act, t: &Tokens) -> AnyElement {
    let outside = dismiss.clone();
    let inside = focus.clone();
    deferred(
        div()
            .id(("scrim", id.len()))
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .bg(black().opacity(0.5))
            .flex()
            .items_center()
            .justify_center()
            .on_click(move |e: &ClickEvent, window, cx| {
                // Enter or Space on a focused control must not count as a click on the backdrop
                if !matches!(e, ClickEvent::Keyboard(_)) {
                    outside(window, cx)
                }
            })
            .child(
                div()
                    .occlude()
                    .id(id)
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .debug_selector(move || id.into())
                    .w(px(440.))
                    .max_w_full()
                    .max_h_full()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .p(px(20.))
                    .bg(t.card)
                    .text_color(t.foreground)
                    .border_1()
                    .border_color(t.border_hairline_strong)
                    .rounded(theme::RADIUS_LG)
                    .on_key_down(move |e: &KeyDownEvent, window, cx| {
                        match e.keystroke.key.as_str() {
                            "escape" => dismiss(window, cx),
                            "left" | "right" => step(&inside, false, window, cx),
                            _ => {}
                        }
                        // typed text must reach a field in the card: stopping the key would swallow it
                        if e.keystroke.key_char.is_none() || e.keystroke.key == "enter" {
                            cx.stop_propagation();
                        }
                    })
                    .child(card)
                    .focus_trap(id, focus),
            ),
    )
    .with_priority(priority)
    .into_any_element()
}

/// The next (or, `back`, previous) tab stop inside `container`, wrapping: `focus_next` alone walks out of it.
pub fn step(container: &FocusHandle, back: bool, window: &mut Window, cx: &mut App) {
    let advance = if back { Window::focus_prev } else { Window::focus_next };
    advance(window, cx);
    let mut seen = Vec::new();
    while !container.contains_focused(window, cx) {
        let at = window.focused(cx);
        if seen.contains(&at) {
            window.focus(container, cx);
            break;
        }
        seen.push(at);
        advance(window, cx);
    }
}

/// Keeps the focus inside an open dialog: `default` takes it whenever it is anywhere else.
pub fn keep_focus(container: &FocusHandle, default: &FocusHandle, window: &mut Window, cx: &mut App) {
    if !container.contains_focused(window, cx) {
        window.focus(default, cx);
    }
}

pub fn title(text: impl Into<SharedString>) -> Div {
    div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child(text.into())
}

pub fn text(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div().text_size(px(14.)).text_color(t.muted_foreground).child(text.into())
}

pub fn buttons() -> Div {
    div().flex().justify_end().gap(px(8.)).pt(px(12.))
}
