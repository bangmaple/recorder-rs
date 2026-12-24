//! The "recording a meeting" strip (`ui/indicator.slint`): one hidden window prepared at startup, shown and hidden
//! through `recorder::app::indicator`.

use recorder::i18n::{tr};
use std::{cell::RefCell, rc::Rc};

use gpui::{
    div, px, AppContext, AsyncApp, Context, FontWeight, InteractiveElement, IntoElement, ParentElement, Render,
    SharedString, Styled, Window, WindowHandle,
};
use gpui_component::{
    button::{Button, ButtonVariants},
    ActiveTheme, Sizable,
};
use recorder::app::indicator::{Stop, StripFor, Surface};
use recorder::capture::RectPx;
use recorder::meeting::win::Rect;

use super::Call;
use crate::theme;

pub(super) const W: f32 = 400.;
pub(super) const H: f32 = 40.;
const TOP: i32 = 8;

pub struct Strip {
    pub text: SharedString,
    pub elapsed: SharedString,
    pub on_stop: Option<Rc<dyn Fn()>>,
    /// The language's font; empty: the theme's.
    pub(super) font: SharedString,
}

impl Strip {
    pub fn new(text: &str, elapsed: &str) -> Strip {
        Strip { text: text.to_string().into(), elapsed: elapsed.to_string().into(), on_stop: None, font: "".into() }
    }
}

impl Render for Strip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme::current(cx);
        let font = if self.font.is_empty() { cx.theme().font_family.clone() } else { self.font.clone() };
        div()
            .size_full()
            .flex()
            .items_center()
            .gap(px(8.))
            .pl(px(12.))
            .pr(px(6.))
            .py(px(6.))
            .bg(t.card)
            .border_1()
            .border_color(t.border_hairline_strong)
            .font_family(font)
            .text_size(px(14.))
            .text_color(t.foreground)
            .child(div().size(px(10.)).rounded(px(5.)).flex_none().bg(t.rec))
            .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(self.text.clone()))
            .child(div().flex_none().text_color(t.muted_foreground).child(self.elapsed.clone()))
            .child(
                div().flex_none().debug_selector(|| "strip-stop".into()).child(
                    Button::new("stop").danger().small().label(tr("Stop").into_owned()).on_click(cx.listener(|this, _, _, cx| {
                        // the closure reaches back into the app: run it once this click is done
                        if let Some(stop) = this.on_stop.clone() {
                            super::defer(cx.foreground_executor(), move || stop());
                        }
                    })),
                ),
            )
    }
}

#[derive(Clone)]
struct Prepared {
    view: WindowHandle<Strip>,
    hwnd: isize,
    excluded: bool,
    cx: AsyncApp,
}

thread_local! {
    static PREPARED: RefCell<Option<Prepared>> = const { RefCell::new(None) };
}

/// Opens the hidden strip window. Until that has happened `open` fails, so a meeting is never recorded without it.
pub fn prepare(cx: &mut gpui::App) {
    PREPARED.with(|p| p.borrow_mut().take());
    let open = cx.open_window(super::sized_options(W, H), |window, cx| {
        window.set_window_title(&tr("Recording"));
        // Stop is the way out: the user cannot close the strip
        window.on_window_should_close(cx, |_, _| false);
        cx.new(|_| Strip::new("", ""))
    });
    cx.spawn(async move |cx| {
        let view = match open.await {
            Ok(view) => view,
            Err(e) => return eprintln!("recording indicator: {e}"),
        };
        let Ok(Some(hwnd)) = view.update(cx, |_, window, _| super::hwnd_of(window)) else {
            return eprintln!("recording indicator: no native window");
        };
        // here gpui's App is not borrowed, so the messages these calls send can be handled
        super::run(hwnd, Call::Frame);
        super::run(hwnd, Call::ExStrip);
        let excluded = super::run(hwnd, Call::Exclude);
        PREPARED.with(|p| *p.borrow_mut() = Some(Prepared { view, hwnd, excluded, cx: cx.clone() }));
    })
    .detach();
}

struct Live {
    window: Prepared,
    rect: RectPx,
}

impl Live {
    fn update(&self, f: impl FnOnce(&mut Strip) + 'static) {
        let view = self.window.view;
        self.window
            .cx
            .spawn(async move |cx| {
                let _ = view.update(cx, |strip, _, cx| {
                    f(strip);
                    cx.notify();
                });
            })
            .detach();
    }
}

impl Surface for Live {
    fn set(&self, text: &str, elapsed: &str) {
        let (text, elapsed): (SharedString, SharedString) = (text.to_string().into(), elapsed.to_string().into());
        self.update(move |s| (s.text, s.elapsed) = (text, elapsed));
    }

    fn set_font(&self, font: &str) {
        let font: SharedString = font.to_string().into();
        self.update(move |s| s.font = font);
    }

    fn rect(&self) -> Option<Rect> {
        let r = self.rect;
        Some(Rect { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h })
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        let hwnd = self.window.hwnd;
        super::defer(self.window.cx.foreground_executor(), move || {
            super::run(hwnd, Call::Hide);
        });
    }
}

/// The `app::indicator` opener: top centre of the primary monitor, shown without activating.
pub fn open(_what: &StripFor, on_stop: Stop) -> Result<(Box<dyn Surface>, bool), String> {
    let window = PREPARED.with(|p| p.borrow().clone()).ok_or("recording indicator: cannot create the window")?;
    let scale = super::dpi(window.hwnd) as f32 / 96.;
    let (w, h) = ((W * scale).round() as i32, (H * scale).round() as i32);
    let screen = recorder::platform::primary_size().map_or(0, |s| s.0 as i32);
    let rect = RectPx { x: (screen - w).max(0) / 2, y: TOP, w, h };
    let (hwnd, excluded) = (window.hwnd, window.excluded);
    if !super::run(hwnd, Call::Exists) {
        return Err("recording indicator: cannot create the window".into());
    }
    let exec = window.cx.foreground_executor().clone();
    let live = Live { window, rect };
    let stop: Rc<dyn Fn()> = Rc::from(on_stop);
    let font = recorder::i18n::font_for(recorder::i18n::lang());
    let on_fail = stop.clone();
    live.update(move |s| (s.on_stop, s.font) = (Some(stop), font.into()));
    super::defer(&exec, move || {
        super::run(hwnd, Call::Place(rect));
        super::run(hwnd, Call::ShowNoActivate);
        // the show runs after `open` has answered, so a strip that is not there ends the recording
        if !super::run(hwnd, Call::Visible) {
            eprintln!("recording indicator: the window did not show; stopping the recording");
            on_fail();
        }
    });
    Ok((Box::new(live), excluded))
}
