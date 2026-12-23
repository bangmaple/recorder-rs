//! The gear button and its sheet: language, save folder, updates, about and the way into Advanced mode.

use gpui::{
    div, prelude::FluentBuilder as _, px, svg, AnyElement, App, Context, Entity, FocusHandle,
    InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement, Styled, Subscription, Window,
};
use gpui_component::{searchable_list::SearchableVec, select::SelectEvent, tooltip::Tooltip};
use recorder::i18n::tr;
use recorder::settings::UiMode;

use crate::{
    assets::Icon,
    modal::{self, act, button as text_button, Look},
    pages::{about::about, general::language_labels},
    state::AppState,
    theme::{self, Tokens},
    update_card::update_card,
    widgets::{hinted, toggle, Choice, Opt},
};

/// The panel's gear; a dot says an update waits behind it.
pub fn button(state: &Entity<AppState>, s: &AppState, t: &Tokens) -> impl IntoElement {
    // 2 download, 3 install
    let update = s.update.model.as_ref().is_some_and(|m| m.action >= 2);
    let state = state.clone();
    let ring = t.ring;
    div()
        .id("simple-gear")
        .debug_selector(|| "simple-gear".into())
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(36.))
        .rounded(theme::RADIUS_MD)
        .border_2()
        .border_color(t.background)
        .cursor_pointer()
        .tab_index(0)
        .focus(move |d| d.border_color(ring))
        .child(svg().path(Icon::Settings.path()).size(px(18.)).text_color(t.foreground))
        .when(update, |d| {
            d.child(
                div()
                    .debug_selector(|| "simple-gear-badge".into())
                    .absolute()
                    .top(px(4.))
                    .right(px(4.))
                    .size(px(8.))
                    .rounded_full()
                    .bg(t.primary),
            )
        })
        .tooltip(move |window, cx| {
            let text = if update { tr("Settings: an update is available") } else { tr("Settings") };
            Tooltip::new(text.into_owned()).build(window, cx)
        })
        .on_click(move |_, _, cx| {
            state.update(cx, |s, cx| {
                s.gear_open = true;
                cx.notify();
            })
        })
}

struct Sheet {
    language: Choice,
    dialog: FocusHandle,
    close: FocusHandle,
    open: bool,
    /// What had the focus when the sheet opened.
    back: Option<FocusHandle>,
    _picked: Subscription,
}

impl Sheet {
    fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Sheet>) -> Sheet {
        let language = Choice::new(language_labels(), state.read(cx).controls.language_index, window, cx);
        let picked = cx.subscribe_in(&language.state, window, move |_, _, event, _, cx| {
            if let SelectEvent::<SearchableVec<Opt>>::Confirm(Some(index)) = event {
                let index = *index as i32;
                state.update(cx, |s, cx| s.set_language(index, cx));
            }
        });
        Sheet { language, dialog: cx.focus_handle(), close: cx.focus_handle(), open: false, back: None, _picked: picked }
    }
}

/// A label above its control: the sheet is too narrow for them side by side.
fn row(label: impl Into<SharedString>, control: impl IntoElement) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .items_start()
        .gap(px(4.))
        .child(div().text_size(px(14.)).font_weight(gpui::FontWeight::MEDIUM).child(label.into()))
        .child(control)
}

pub fn overlay(state: &Entity<AppState>, window: &mut Window, cx: &mut App, t: &Tokens) -> Option<AnyElement> {
    let sheet = window.use_keyed_state("gear-sheet", cx, |window, cx| Sheet::new(state.clone(), window, cx));
    let s = state.read(cx);
    let (open, simple, index) = (s.gear_open && s.simple_shown(), s.simple_shown(), s.controls.language_index);
    let focused = window.focused(cx);
    let (dialog, close, was_open, back) = sheet.update(cx, |sheet, _| {
        let was_open = std::mem::replace(&mut sheet.open, open);
        if open && !was_open {
            sheet.back = focused;
        }
        (sheet.dialog.clone(), sheet.close.clone(), was_open, sheet.back.clone())
    });
    if !open {
        // Advanced has no gear to go back to
        if let Some(back) = back.filter(|_| was_open && simple) {
            window.focus(&back, cx);
        }
        return None;
    }
    sheet.update(cx, |sheet, cx| sheet.language.sync(language_labels(), index, window, cx));
    // not `keep_focus` on every frame: the open language list is deferred and counts as outside, so it would close
    if !was_open || window.focused(cx).is_none() {
        window.focus(&close, cx);
    }

    let s = state.read(cx);
    let locked = s.locked();
    let lock: Option<SharedString> = s.lock_hint().map(SharedString::from);
    let folder = s.controls.out_dir.clone();
    let shown: SharedString =
        if folder.is_empty() { tr("Default recordings folder").into_owned().into() } else { folder.clone().into() };
    let browse = {
        let state = state.clone();
        let go = act(move |window, cx| state.update(cx, |s, cx| s.browse(Some(window), s.opener, s.spawner, cx)));
        text_button("gear-browse", tr("Browse").into_owned(), Look::Outline, !locked, None, t, go)
    };
    let path = div()
        .id("gear-folder")
        .debug_selector(|| "gear-folder".into())
        .w_full()
        .min_w_0()
        .text_size(px(13.))
        .text_color(t.muted_foreground)
        .text_ellipsis_middle()
        .child(shown.clone())
        .tooltip(move |window, cx| Tooltip::new(shown.clone()).build(window, cx));
    let language = sheet.read(cx).language.render(locked);
    let dismiss = {
        let state = state.clone();
        act(move |_, cx| {
            state.update(cx, |s, cx| {
                s.gear_open = false;
                cx.notify();
            })
        })
    };
    let advanced = {
        let state = state.clone();
        toggle("gear-advanced-switch", false, false, move |_, window, cx| {
            state.update(cx, |s, cx| s.set_ui_mode(UiMode::Advanced, window, cx))
        })
        .label(tr("Advanced mode").into_owned())
    };
    let body = div()
        .id("gear-scroll")
        .flex()
        .flex_col()
        .gap(px(16.))
        .min_h_0()
        .overflow_y_scroll()
        .child(row(tr("Language").into_owned(), hinted("gear-language", lock.clone(), language)))
        .child(row(
            tr("Output folder").into_owned(),
            div().flex().flex_col().items_start().gap(px(4.)).w_full().child(path).child(hinted("gear-browse-row", lock, browse)),
        ))
        // a flex column would squeeze these two instead of scrolling
        .child(div().flex_none().child(update_card(state, state.read(cx), t)))
        .child(div().flex_none().child(about(state, state.read(cx), t)));
    let card = div()
        .flex()
        .flex_col()
        .gap(px(12.))
        .min_h_0()
        .child(modal::title(tr("Settings").into_owned()))
        .child(body)
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(hinted("gear-advanced", None, advanced))
                .child(text_button("gear-close", tr("Close").into_owned(), Look::Outline, true, Some(&close), t, dismiss.clone())),
        );
    Some(modal::modal("gear-dialog", &dialog, card, dismiss, t))
}
