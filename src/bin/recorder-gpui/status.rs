//! Status row (`ui/app.slint`): summary, "Change area", status text of up to six lines.

use gpui::{
    Entity,
    div, font, px, Div, InteractiveElement, ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled,
    TextRun, Window,
};
use gpui_component::tooltip::Tooltip;
use recorder::i18n::tr;

use crate::{state::AppState, theme::Tokens};

const TEXT: f32 = 13.;
const LINE: f32 = 18.;
/// A software recording through GDI names the encoder, the rate and the capture method: six lines hold them at 720 px.
const LINES: usize = 6;
/// Space left of the summary, right of the status and between the texts.
const SIDE: f32 = 20.;
const GAP: f32 = 8.;
const METER: f32 = 120.;
/// Where the summary starts while the meters show.
const METER_SIDE: f32 = 148.;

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

pub fn status_row(state: &Entity<AppState>, s: &AppState, family: &SharedString, window: &Window, t: &Tokens) -> Div {
    let total = f32::from(window.viewport_size().width);
    // a very long summary elides instead of squeezing the status text out
    let summary = width_of(&s.summary, family, window).ceil().min(total * 0.45);
    let link: Option<SharedString> = (s.area_link && !s.locked()).then(|| tr("Change area").into_owned().into());
    let link_width = link.as_ref().map_or(0., |l| width_of(l, family, window).ceil());
    // the meters push the summary to the right
    let left = if s.meter.is_some() { METER_SIDE } else { SIDE };
    let room = (total - left - SIDE - summary - link_width - 2. * GAP).max(0.);
    let status = s.status.clone();
    let shown: SharedString = if s.recording {
        format!("{}  {} MB  ·  {}", s.elapsed, s.file_size, status).into()
    } else {
        status.clone()
    };
    let truncated = lines(&shown, room, family, window) > LINES;

    div()
        .debug_selector(|| "status-row".into())
        .flex()
        .flex_none()
        .items_center()
        .gap(px(GAP))
        .min_h(px(40.))
        .max_h(px(LINES as f32 * LINE + 16.))
        .py(px(8.))
        .relative()
        .pl(px(left))
        .pr(px(SIDE))
        .children(s.meter.map(|levels| meters(levels, t)))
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
                .children(link.map(|l| {
                    let (state, ring) = (state.clone(), t.ring);
                    div()
                        .id("change-area")
                        .debug_selector(|| "change-area".into())
                        .cursor_pointer()
                        .tab_index(0)
                        .border_b_1()
                        .border_color(gpui::transparent_black())
                        .focus_visible(move |d| d.border_color(ring))
                        .on_click(move |_, _, cx| crate::host::pick_area(state.read(cx), None))
                        .child(l)
                })),
        )
        .child(status_text(shown, status, truncated, total))
}

/// Two level bars above the summary.
fn meters((left, right): (f32, f32), t: &Tokens) -> Div {
    let (track, fill) = (t.muted, t.primary);
    let bar = move |name: &'static str, level: f32| {
        div().w_full().h(px(4.)).bg(track).child(
            div()
                .debug_selector(move || name.into())
                .h_full()
                .w(px(METER * level.clamp(0., 1.)))
                .bg(fill),
        )
    };
    div()
        .absolute()
        .left(px(SIDE))
        .top(px(2.))
        .w(px(METER))
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(bar("meter-l", left))
        .child(bar("meter-r", right))
}

/// `shown` carries the time and size while recording; `full`, the hint, is the plain status.
fn status_text(shown: SharedString, full: SharedString, truncated: bool, total: f32) -> Stateful<Div> {
    let text = div()
        .id("status")
        .flex_1()
        .min_w_0()
        .debug_selector(|| "status".into())
        .text_right()
        .line_clamp(LINES)
        .text_ellipsis()
        .child(shown);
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
