//! The Simple panel. A stub: only the line for users of the old layout.

use gpui::{div, px, AnyElement, App, Entity, InteractiveElement, IntoElement, ParentElement, Styled, Window};
use recorder::i18n::tr;

use crate::{
    modal::{act, button, Look},
    simple::gear,
    state::AppState,
    theme::Tokens,
};

pub fn panel(state: &Entity<AppState>, s: &AppState, t: &Tokens, _window: &mut Window, _cx: &App) -> AnyElement {
    let hint = (!s.first_run && !s.store.stash.advanced_hint_seen).then(|| {
        let state = state.clone();
        let dismiss = act(move |_, cx| state.update(cx, |s, cx| s.dismiss_advanced_hint(cx)));
        div()
            .debug_selector(|| "simple-advanced-line".into())
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(px(13.))
            .text_color(t.muted_foreground)
            .child(div().flex_1().min_w_0().child(tr("The old layout is under Advanced mode.").into_owned()))
            .child(button("simple-advanced-dismiss", tr("Dismiss").into_owned(), Look::Outline, true, None, t, dismiss))
    });
    div()
        .debug_selector(|| "simple-panel".into())
        .size_full()
        .flex()
        .flex_col()
        .p(px(16.))
        .child(div().flex().justify_end().child(gear::button(state, s, t)))
        .child(div().flex_1())
        .children(hint)
        .into_any_element()
}
