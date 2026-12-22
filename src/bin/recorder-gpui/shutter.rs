//! The record button of the simple view: a ring with a red disc that turns into a rounded square while recording.
#![allow(dead_code)] // the simple view that draws it is not built yet

use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, App, ClickEvent, Div, InteractiveElement, IntoElement,
    ParentElement, Rgba, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::theme::Tokens;

/// The disc at `delta`: 0 is a 40 px circle, 1 a 24 px square with 6 px corners.
fn disc(delta: f32, red: Rgba) -> Div {
    div()
        .size(px(40. - 16. * delta))
        .rounded(px(20. - 14. * delta))
        .bg(red)
}

/// Clicking calls `click` once on a mouse click, Enter or Space; a disabled button calls nothing.
/// `reduce_motion` (from `cx.reduce_motion()`) switches the 150 ms morph off.
pub fn shutter(
    recording: bool,
    enabled: bool,
    t: &Tokens,
    reduce_motion: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let red = t.rec;
    let morph = if reduce_motion {
        disc(if recording { 1. } else { 0. }, red).into_any_element()
    } else {
        // keyed by the state, so each flip plays once and nothing loops
        disc(if recording { 0. } else { 1. }, red)
            .with_animation(
                format!("simple-rec-{recording}"),
                Animation::new(Duration::from_millis(150)),
                move |_, delta| disc(if recording { delta } else { 1. - delta }, red),
            )
            .into_any_element()
    };
    let ring = t.ring;
    div()
        .id("simple-rec")
        .debug_selector(|| "simple-rec".into())
        .size(px(64.))
        .rounded_full()
        .border_2()
        .border_color(t.border_hairline_strong)
        .flex()
        .items_center()
        .justify_center()
        .child(morph)
        .when(!enabled, |d| d.opacity(0.5))
        .when(enabled, |d| {
            d.tab_index(0)
                .focus_visible(move |d| d.border_color(ring))
                .on_click(move |e: &ClickEvent, window, cx| click(e, window, cx))
        })
}

#[cfg(all(test, feature = "gpui-test", target_os = "linux"))]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use gpui::{
        AppContext as _, Context, FocusHandle, InteractiveElement as _, IntoElement, Modifiers,
        ParentElement, Render, Styled, TestAppContext, VisualTestContext, Window, div, px,
    };
    use gpui_component::Root;

    use super::shutter;
    use crate::theme;

    /// A focused button clicks on key up, which `simulate_keystrokes` does not send.
    fn press_enter(cx: &mut VisualTestContext) {
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").expect("keystroke"),
        });
        cx.run_until_parked();
    }

    struct Probe {
        clicks: Rc<Cell<u32>>,
        enabled: bool,
        root: FocusHandle,
    }

    impl Render for Probe {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let clicks = self.clicks.clone();
            let reduce = cx.reduce_motion();
            div().size(px(200.)).track_focus(&self.root).child(shutter(
                false,
                self.enabled,
                &theme::tokens(false),
                reduce,
                move |_, _, _| clicks.set(clicks.get() + 1),
            ))
        }
    }

    /// A window of `Root` (it binds Tab) around the probe; the probe's own focus handle is the first focus.
    fn window(cx: &mut TestAppContext, clicks: &Rc<Cell<u32>>, enabled: bool) -> VisualTestContext {
        cx.update(gpui_component::init);
        let root = cx.update(|cx| cx.focus_handle());
        let (_, cx) = cx.add_window_view(|window, cx| {
            let probe = cx.new(|_| Probe {
                clicks: clicks.clone(),
                enabled,
                root: root.clone(),
            });
            Root::new(probe, window, cx)
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        cx.clone()
    }

    #[gpui::test]
    fn shutter_is_focusable_and_clicks(cx: &mut TestAppContext) {
        let clicks = Rc::new(Cell::new(0));
        let mut cx = window(cx, &clicks, true);
        press_enter(&mut cx);
        assert_eq!(clicks.get(), 1, "Enter");
        let b = cx.debug_bounds("simple-rec").expect("the button is drawn");
        cx.simulate_click(b.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(clicks.get(), 2, "mouse click");
    }

    #[gpui::test]
    fn shutter_disabled_calls_nothing(cx: &mut TestAppContext) {
        let clicks = Rc::new(Cell::new(0));
        let mut cx = window(cx, &clicks, false);
        press_enter(&mut cx);
        let b = cx.debug_bounds("simple-rec").expect("the button is drawn");
        cx.simulate_click(b.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(clicks.get(), 0);
    }
}
