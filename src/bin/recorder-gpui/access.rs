//! The permission buttons of macOS, in both layouts: screen recording and the microphone, while either is missing.
//! `AppState::access` is `None` on every other system, so nothing is drawn there.

use gpui::{div, prelude::*, px, AnyElement, Entity, SharedString};
use recorder::i18n::{tr, tr_known};
use recorder::platform::macos::pure::{access, Ask};

use crate::{
    modal::{button, Look},
    state::AppState,
    theme::Tokens,
};

const SCREEN: &str = "Allow screen recording"; // tr
const MIC: &str = "Allow microphone"; // tr

/// The strip above the page or the panel; `None` when there is nothing to say.
pub fn strip(state: &Entity<AppState>, s: &AppState, t: &Tokens) -> Option<AnyElement> {
    let a = access(s.access?);
    if a.screen.is_none() && a.mic.is_none() && a.notes.is_empty() {
        return None;
    }
    let ask = |selector: &'static str, label: &'static str, ask: Ask| {
        let state = state.clone();
        let click = std::rc::Rc::new(move |_: &mut gpui::Window, cx: &mut gpui::App| state.update(cx, |s, cx| s.ask_access(ask, cx)));
        div().debug_selector(move || selector.into()).child(button(selector, tr(label).into_owned(), Look::Outline, true, None, t, click))
    };
    let note = |msg: &'static str| {
        let text: SharedString = tr_known(msg).into_owned().into();
        div().debug_selector(|| "access-note".into()).text_size(px(12.)).text_color(t.muted_foreground).text_center().child(text)
    };
    Some(
        div()
            .debug_selector(|| "access".into())
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(4.))
            .px(px(12.))
            .py(px(6.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_center()
                    .gap(px(8.))
                    .children(a.screen.map(|k| ask("access-screen", SCREEN, k)))
                    .children(a.mic.map(|k| ask("access-mic", MIC, k))),
            )
            .children(a.notes.into_iter().map(note))
            .into_any_element(),
    )
}
