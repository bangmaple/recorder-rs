//! The thin frame around the recorded area (`ui/area-select.slint` `AreaOutlineWindow`): one hidden window prepared
//! at startup, click-through, shown through `recorder::app::area_select::show_outline`.

use std::{any::Any, cell::RefCell};

use gpui::{div, px, App, AppContext, Context, ForegroundExecutor, IntoElement, Render, Styled, Window};
use recorder::capture::RectPx;

use super::Call;
use crate::theme;

/// The band just outside the area, so the recorded pixels stay untouched.
const BAND: i32 = 2;

pub struct Outline;

impl Render for Outline {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().border_color(theme::current(cx).rec).border(px(BAND as f32))
    }
}

#[derive(Clone)]
struct Prepared {
    hwnd: isize,
    excluded: bool,
    exec: ForegroundExecutor,
}

thread_local! {
    static PREPARED: RefCell<Option<Prepared>> = const { RefCell::new(None) };
}

/// Opens the hidden outline window; until that has happened there is no outline.
pub fn prepare(cx: &mut App) {
    PREPARED.with(|p| p.borrow_mut().take());
    let open = cx.open_window(super::options(None), |window, cx| {
        window.set_window_title(&recorder::i18n::tr("Recording area"));
        window.on_window_should_close(cx, |_, _| false);
        cx.new(|_| Outline)
    });
    cx.spawn(async move |cx| {
        let view = match open.await {
            Ok(view) => view,
            Err(e) => return eprintln!("area outline: {e}"),
        };
        let Ok(Some(hwnd)) = view.update(cx, |_, window, _| super::hwnd_of(window)) else {
            return eprintln!("area outline: no native window");
        };
        super::run(hwnd, Call::Frame);
        // not layered yet: see `open`
        let excluded = super::run(hwnd, Call::Exclude);
        let exec = cx.foreground_executor().clone();
        PREPARED.with(|p| *p.borrow_mut() = Some(Prepared { hwnd, excluded, exec }));
    })
    .detach();
}

struct Shown(Prepared);

impl Drop for Shown {
    fn drop(&mut self) {
        let hwnd = self.0.hwnd;
        super::defer(&self.0.exec, move || {
            super::run(hwnd, Call::Hide);
        });
    }
}

/// The `app::area_select` outline opener around desktop rect `r`. A window that could end up in the video is never
/// shown (the caller drops the guard).
pub fn open(r: RectPx) -> Option<(Box<dyn Any>, bool)> {
    let p = PREPARED.with(|p| p.borrow().clone())?;
    if p.excluded {
        let (hwnd, around) = (p.hwnd, RectPx { x: r.x - BAND, y: r.y - BAND, w: r.w + 2 * BAND, h: r.h + 2 * BAND });
        super::defer(&p.exec, move || {
            // only now: a layered window that was never shown gets WM_PAINT without end (a whole core at idle);
            // once it has been shown it stays quiet when hidden again
            super::run(hwnd, Call::ExOutline);
            super::run(hwnd, Call::Opaque);
            super::run(hwnd, Call::Place(around));
            super::run(hwnd, Call::ShowNoActivate);
        });
    }
    let excluded = p.excluded;
    Some((Box::new(Shown(p)), excluded))
}
