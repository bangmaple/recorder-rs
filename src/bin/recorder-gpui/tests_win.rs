//! The overlay windows, with the Win32 calls recorded instead of made.

use std::{cell::Cell, rc::Rc};

use gpui::{AppContext, Empty, IntoElement, Render, TestAppContext, VisualTestContext};

use crate::win;

struct Blank;
impl Render for Blank {
    fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        Empty
    }
}

#[gpui::test]
fn closing_the_main_window_quits_with_a_hidden_window_open(cx: &mut TestAppContext) {
    let main = cx.add_window(|_, _| Blank);
    let open = cx.update(|cx| cx.open_window(win::options(None), |_, cx| cx.new(|_| Blank)));
    cx.run_until_parked();
    drop(open);
    // the test platform's quit does nothing, so the quit itself is injected
    let quits = Rc::new(Cell::new(0));
    let seen = quits.clone();
    cx.update(|cx| win::quit_with_main_window(main.window_id(), move |_| seen.set(seen.get() + 1), cx));
    let others: Vec<_> = cx.windows().into_iter().filter(|w| w.window_id() != main.window_id()).collect();
    assert_eq!(others.len(), 1, "the hidden window is open");
    VisualTestContext::from_window(others[0], cx).update(|window, _| window.remove_window());
    cx.run_until_parked();
    assert_eq!(quits.get(), 0, "another window's close does not quit");
    VisualTestContext::from_window(main.into(), cx).update(|window, _| window.remove_window());
    cx.run_until_parked();
    assert_eq!(quits.get(), 1);
}
