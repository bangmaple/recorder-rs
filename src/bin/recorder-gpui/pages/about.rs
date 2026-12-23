//! The About page (`ui/pages/about.slint`).

use gpui::{div, px, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString, Styled};
use recorder::{app::shell_open::open_failed, i18n::tr};

use crate::{
    modal::{act, button, Look},
    state::AppState,
    theme::Tokens,
    widgets::{page_title, setting_row},
};

pub fn about(state: &Entity<AppState>, s: &AppState, t: &Tokens) -> impl IntoElement {
    let ffmpeg: SharedString = s.ffmpeg_version.clone().unwrap_or_else(|| tr("Checking…").into_owned()).into();
    let value = |id: &'static str, text: SharedString| {
        div()
            .debug_selector({
                let selector = format!("{id}-{text}");
                move || selector
            })
            .min_w_0()
            .text_size(px(14.))
            .child(text)
    };
    div()
        .flex()
        .flex_col()
        .gap(px(16.))
        .pr(px(12.))
        .child(page_title(tr("About").into_owned()))
        .child(setting_row(
            tr("Application").into_owned(),
            value("app", "recorder-rs".into()).font_weight(FontWeight::MEDIUM),
        ))
        .child(setting_row(
            tr("Version").into_owned(),
            value("version", env!("CARGO_PKG_VERSION").into()),
        ))
        .child(setting_row(
            "ffmpeg",
            value("ffmpeg", ffmpeg)
                .text_size(px(13.))
                .text_color(t.muted_foreground),
        ))
        .children(crate::ffmpeg_card::ffmpeg_card(state, s, t))
        .children(recorder::app::about::has_notices().then(|| {
            let state = state.clone();
            let click = act(move |_, cx| {
                state.update(cx, |s, cx| {
                    s.open_outside(
                        |play| {
                            let file = recorder::app::about::notices_path()?;
                            play(&file).map_err(|code| open_failed(recorder::app::about::NOTICES_NAME, code))
                        },
                        cx,
                    )
                });
            });
            div().flex().child(button("licences", tr("Licences").into_owned(), Look::Outline, true, None, t, click))
        }))
        .child(
            div()
                .text_size(px(13.))
                .text_color(t.muted_foreground)
                .child(tr("Clean-room recorder; contains no third-party recorder code.").into_owned()),
        )
        .child(div().debug_selector(|| "page-bottom".into()).h(px(1.)).flex_none())
}
