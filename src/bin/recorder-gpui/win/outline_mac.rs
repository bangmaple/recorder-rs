//! The frame around the recorded area on macOS: a click-through window prepared at startup, placed just outside the
//! area. Only the area's own rect is captured (`SCStreamConfiguration.sourceRect`), so what lies outside it is never in
//! the video.

use std::{any::Any, cell::RefCell};

use gpui::{div, px, App, AppContext, Context, ForegroundExecutor, IntoElement, Render, Styled, Window};
use objc2::msg_send;
use objc2::runtime::AnyObject;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use recorder::capture::RectPx;
use recorder::platform::macos::{display, pure};

use crate::theme;

pub struct Outline;

impl Render for Outline {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().border_color(theme::current(cx).rec).border(px(pure::OUTLINE_BAND as f32))
    }
}

/// The `NSWindow`, used on the main thread only; gpui keeps it alive because the window is never closed.
#[derive(Clone)]
struct Prepared {
    window: *mut AnyObject,
    exec: ForegroundExecutor,
}

thread_local! {
    static PREPARED: RefCell<Option<Prepared>> = const { RefCell::new(None) };
}

fn ns_window(window: &Window) -> Option<*mut AnyObject> {
    let Ok(RawWindowHandle::AppKit(h)) = HasWindowHandle::window_handle(window).map(|h| h.as_raw()) else { return None };
    let view = h.ns_view.as_ptr().cast::<AnyObject>();
    // SAFETY: the handle's view is a live NSView for as long as the window is.
    let w: *mut AnyObject = unsafe { msg_send![view, window] };
    (!w.is_null()).then_some(w)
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
        let Ok(Some(window)) = view.update(cx, |_, window, _| ns_window(window)) else {
            return eprintln!("area outline: no native window");
        };
        let exec = cx.foreground_executor().clone();
        let prepared = Prepared { window, exec: exec.clone() };
        // gpui's App is not borrowed in here, so the resize these send can be handled
        super::defer(&exec, move || {
            // SAFETY: plain NSWindow setters on the main thread.
            unsafe {
                // borderless and non-activating: no title bar to push it off the menu bar, no rounded corners
                let _: () = msg_send![window, setStyleMask: 1usize << 7];
                // a shadow would fall into the area
                let _: () = msg_send![window, setHasShadow: false];
                let _: () = msg_send![window, setIgnoresMouseEvents: true];
                // every space, stays put in Mission Control, also above a full-screen app
                let _: () = msg_send![window, setCollectionBehavior: (1usize << 0) | (1usize << 4) | (1usize << 8)];
            }
            PREPARED.with(|p| *p.borrow_mut() = Some(prepared));
        });
    })
    .detach();
}

struct Shown(Prepared);

impl Drop for Shown {
    fn drop(&mut self) {
        let window = self.0.window;
        // SAFETY: a live NSWindow, on the main thread.
        super::defer(&self.0.exec, move || unsafe {
            let _: () = msg_send![window, orderOut: std::ptr::null::<AnyObject>()];
        });
    }
}

/// The `app::area_select` outline opener around desktop rect `r`.
pub fn open(r: RectPx) -> Option<(Box<dyn Any>, bool)> {
    let p = PREPARED.with(|p| p.borrow().clone())?;
    let displays: Vec<(RectPx, f64)> = display::monitors().iter().map(|m| display::geometry(m.handle as u32)).collect();
    let (main, scale) = display::geometry(display::main_id());
    let (x, y, w, h) = pure::outline_frame(r, &displays, f64::from(main.h) / scale)?;
    let want = CGRect::new(CGPoint::new(x, y), CGSize::new(w, h));
    let window = p.window;
    // SAFETY: a live NSWindow, on the main thread.
    super::defer(&p.exec, move || unsafe {
        let _: () = msg_send![window, setFrame: want, display: true];
        let got: CGRect = msg_send![window, frame];
        // moved or resized by the system: it could reach into the area, so it stays away
        if got != want {
            return eprintln!("area outline: the system moved it; not shown");
        }
        let _: () = msg_send![window, orderFrontRegardless];
    });
    Some((Box::new(Shown(p)), true))
}
