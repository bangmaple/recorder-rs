//! Status row (`ui/app.slint`): summary, "Change area", status text of up to three lines.

use gpui::{
    div, font, px, Div, InteractiveElement, ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled,
    TextRun, Window,
};
use gpui_component::tooltip::Tooltip;
use recorder::i18n::tr;

use crate::{state::AppState, theme::Tokens};

const TEXT: f32 = 13.;
const LINE: f32 = 18.;
const LINES: usize = 3;
/// Space left of the summary, right of the status and between the texts.
const SIDE: f32 = 20.;
const GAP: f32 = 8.;

fn run(text: &str, family: &SharedString, color: gpui::Hsla) -> TextRun {
    TextRun {
        len: text.len(),
        font: font(family.clone()),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}

fn width_of(text: &str, family: &SharedString, window: &Window) -> f32 {
    let run = run(text, family, Default::default());
    let line = window
        .text_system()
        .shape_line(text.to_owned().into(), px(TEXT), &[run], None);
    f32::from(line.width)
}

/// Lines `text` takes when wrapped at `width`.
fn lines(text: &str, width: f32, family: &SharedString, window: &Window) -> usize {
    let run = run(text, family, Default::default());
    window
        .text_system()
        .shape_text(text.to_owned().into(), px(TEXT), &[run], Some(px(width)), None)
        .map(|lines| lines.iter().map(|l| l.wrap_boundaries().len() + 1).sum())
        .unwrap_or(1)
}

pub fn status_row(s: &AppState, family: &SharedString, window: &Window, t: &Tokens) -> Div {
    let total = f32::from(window.viewport_size().width);
    // a very long summary elides instead of squeezing the status text out
    let summary = width_of(&s.summary, family, window).ceil().min(total * 0.45);
    let link: Option<SharedString> = (s.area_link && !s.locked()).then(|| tr("Change area").into_owned().into());
    let link_width = link.as_ref().map_or(0., |l| width_of(l, family, window).ceil());
    let room = (total - 2. * SIDE - summary - link_width - 2. * GAP).max(0.);
    let status = s.status.clone();
    let truncated = lines(&status, room, family, window) > LINES;

    div()
        .debug_selector(|| "status-row".into())
        .flex()
        .flex_none()
        .items_center()
        .gap(px(GAP))
        .min_h(px(40.))
        .max_h(px(72.))
        .py(px(8.))
        .px(px(SIDE))
        .text_size(px(TEXT))
        .line_height(px(LINE))
        .text_color(t.muted_foreground)
        .child(
            div()
                .debug_selector(|| "summary".into())
                .flex_none()
                .w(px(summary))
                .truncate()
                .child(SharedString::from(s.summary.clone())),
        )
        .child(
            div()
                .flex_none()
                .w(px(link_width))
                .whitespace_nowrap()
                .text_color(t.primary)
                .children(link.map(|l| div().debug_selector(|| "change-area".into()).cursor_pointer().child(l))),
        )
        .child(status_text(status, truncated, total))
}

fn status_text(status: SharedString, truncated: bool, total: f32) -> Stateful<Div> {
    let full = status.clone();
    let text = div()
        .id("status")
        .flex_1()
        .min_w_0()
        .debug_selector(|| "status".into())
        .text_right()
        .line_clamp(LINES)
        .text_ellipsis()
        .child(status);
    if !truncated {
        return text;
    }
    text.tooltip(move |window, cx| {
        let full = full.clone();
        Tooltip::element(move |_, _| {
            div()
                .debug_selector(|| "status-hint".into())
                .max_w(px((total - 80.).min(440.)))
                .child(full.clone())
        })
        .build(window, cx)
    })
}
