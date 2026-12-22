//! The About page (`ui/pages/about.slint`).

use gpui::{div, px, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString, Styled};

use crate::{
    state::AppState,
    theme::Tokens,
    widgets::{page_title, setting_row},
};

pub fn about(state: &Entity<AppState>, s: &AppState, t: &Tokens) -> impl IntoElement {
    let ffmpeg: SharedString = s.ffmpeg_version.clone().unwrap_or_else(|| "Checking…".into()).into();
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
        .child(page_title("About"))
        .child(setting_row(
            "Application",
            value("app", "recorder-rs".into()).font_weight(FontWeight::MEDIUM),
        ))
        .child(setting_row(
            "Version",
            value("version", env!("CARGO_PKG_VERSION").into()),
        ))
        .child(setting_row(
            "ffmpeg",
            value("ffmpeg", ffmpeg)
                .text_size(px(13.))
                .text_color(t.muted_foreground),
        ))
        .children(crate::ffmpeg_card::ffmpeg_card(state, s, t))
        .child(
            div()
                .text_size(px(13.))
                .text_color(t.muted_foreground)
                .child("Clean-room recorder; contains no third-party recorder code."),
        )
        .child(div().debug_selector(|| "page-bottom".into()).h(px(1.)).flex_none())
}
