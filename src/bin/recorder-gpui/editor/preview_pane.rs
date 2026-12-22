//! The preview picture and the Compare button (`ui/components/preview-pane.slint`).

use recorder::i18n::tr;
use std::sync::Arc;

use gpui::{
    div, img, px, svg, App, Context, Entity, ImageSource, InteractiveElement, IntoElement,
    MouseButton, ObjectFit, ParentElement, Render, RenderImage, Styled, StyledImage, Subscription, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    Disableable, Sizable,
};

use crate::{assets::Icon, state::AppState, theme};

/// The frame at the playhead.
pub struct PreviewPane {
    state: Entity<AppState>,
    /// The picture in the window's texture atlas.
    shown: Option<Arc<RenderImage>>,
    /// How many pictures have been released.
    #[cfg(test)]
    pub(crate) dropped: usize,
    _observe: Subscription,
}

impl PreviewPane {
    pub fn new(state: Entity<AppState>, _: &mut Window, cx: &mut Context<Self>) -> PreviewPane {
        // a window closed while Compare was held never saw the release
        state.update(cx, |s, cx| hold_compare(s, false, cx));
        PreviewPane {
            _observe: cx.observe(&state, |_, _, cx| cx.notify()),
            state,
            shown: None,
            #[cfg(test)]
            dropped: 0,
        }
    }
}

impl Render for PreviewPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme::current(cx);
        let ed = &self.state.read(cx).ed;
        let (image, busy, note) = (ed.image.clone(), ed.preview.busy(), ed.preview.note());
        // the only place a frame is released
        if image.as_ref().map(|i| i.id) != self.shown.as_ref().map(|i| i.id) {
            if let Some(old) = std::mem::replace(&mut self.shown, image.clone()) {
                // gpui 0.3.0 never fails here
                let _ = window.drop_image(old);
                #[cfg(test)]
                {
                    self.dropped += 1;
                }
            }
        }
        let picture = match image {
            Some(image) => div()
                .debug_selector(|| "preview-image".into())
                .size_full()
                // out of flow: an img in flow keeps its own height and is cut off by the frame
                .relative()
                .child(img(ImageSource::Render(image)).debug_selector(|| "preview-picture".into()).absolute().size_full().object_fit(ObjectFit::Contain)),
            None => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .px(px(8.))
                .child(
                    div()
                        .debug_selector(|| "preview-placeholder".into())
                        .min_w_0()
                        .truncate()
                        .text_size(px(13.))
                        .text_color(t.muted_foreground)
                        .child(tr("No preview yet").into_owned()),
                ),
        };
        let spinner = busy.then(|| {
            div().absolute().left_0().top(px(2.)).child(
                svg()
                    .path(Icon::RotateCcw.path())
                    .size(px(12.))
                    .text_color(t.muted_foreground),
            )
        });
        let has_note = !note.is_empty();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .debug_selector(|| "preview-frame".into())
                    .flex_1()
                    .min_h(px(32.))
                    .overflow_hidden()
                    .bg(t.card)
                    .border_1()
                    .border_color(t.border_hairline)
                    .rounded(theme::RADIUS_LG)
                    .child(picture),
            )
            .child(
                div()
                    .relative()
                    .flex_none()
                    .children(spinner)
                    .children(has_note.then(|| {
                        div()
                            .debug_selector(|| "preview-note".into())
                            .mt(px(4.))
                            .pl(px(if busy { 18. } else { 0. }))
                            .w_full()
                            .text_size(px(12.))
                            .text_color(t.muted_foreground)
                            .child(note)
                    })),
            )
    }
}

fn hold_compare(s: &mut AppState, on: bool, cx: &mut Context<AppState>) {
    // a release without a press has nothing to undo
    if on || s.ed.compare {
        s.ed.compare = on;
        let fx = s.ed.preview.set_compare(on);
        s.preview_fx(fx, cx);
    }
}

/// Held to see the frame without the adjustments; it sits in the time readout row.
pub fn compare_button(state: &Entity<AppState>, cx: &App) -> impl IntoElement {
    let enabled = state.read(cx).ed.image.is_some();
    let hold = |state: &Entity<AppState>, on: bool, cx: &mut App| state.update(cx, |s, cx| hold_compare(s, on, cx));
    let (down, up, out) = (state.clone(), state.clone(), state.clone());
    div()
        .debug_selector(|| "compare".into())
        .flex_none()
        .capture_any_mouse_down(move |event, _, cx| {
            if enabled && event.button == MouseButton::Left {
                hold(&down, true, cx);
            }
        })
        .capture_any_mouse_up(move |event, _, cx| {
            if event.button == MouseButton::Left {
                hold(&up, false, cx);
            }
        })
        .on_mouse_up_out(MouseButton::Left, move |_, _, cx| hold(&out, false, cx))
        .child(
            Button::new("compare")
                .ghost()
                .small()
                .h(px(24.))
                .icon(gpui_component::Icon::empty().path(Icon::Eye.path()))
                .label(tr("Compare").into_owned())
                .disabled(!enabled),
        )
}

#[cfg(all(test, feature = "gpui-test", target_os = "linux"))]
mod tests;
