//! The recording strip on macOS: the view of `indicator` in a non-activating panel above every window, on every Space
//! and over full-screen apps. It is named to the capture as the window to leave out, and `open` fails unless the window
//! server lists it on an unlocked, awake screen, so nothing is recorded unseen.

use std::{cell::Cell, cell::RefCell, rc::Rc};

use gpui::{App, AppContext, AsyncApp, ForegroundExecutor, Window, WindowHandle};
use objc2::msg_send;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use recorder::app::indicator::{Stop, StripFor, Surface};
use recorder::i18n::tr;
use recorder::meeting::win::Rect;
use recorder::platform::macos::{display, windows};

use super::indicator::{Strip, H, W};

/// Below the menu bar.
const GAP: f64 = 8.;

#[derive(Clone)]
struct Prepared {
    view: WindowHandle<Strip>,
    /// The `NSWindow`, used on the main thread only; gpui keeps it alive because the window is never closed.
    window: *mut AnyObject,
    number: u32,
    cx: AsyncApp,
}

thread_local! {
    static PREPARED: RefCell<Option<Prepared>> = const { RefCell::new(None) };
    /// Which strip is up: a replaced one's late hide must not take down its successor.
    static SHOWING: Cell<u64> = const { Cell::new(0) };
}

fn ns_window(window: &Window) -> Option<*mut AnyObject> {
    let Ok(RawWindowHandle::AppKit(h)) = HasWindowHandle::window_handle(window).map(|h| h.as_raw()) else { return None };
    let view = h.ns_view.as_ptr().cast::<AnyObject>();
    // SAFETY: the handle's view is a live NSView for as long as the window is.
    let w: *mut AnyObject = unsafe { msg_send![view, window] };
    (!w.is_null()).then_some(w)
}

/// Top centre of the primary screen. Deferred by the callers: it sends the move and resize gpui handles by borrowing
/// its `App`.
fn place(exec: &ForegroundExecutor, window: *mut AnyObject) {
    super::defer(exec, move || {
        let Some(class) = AnyClass::get(c"NSScreen") else { return };
        // SAFETY: plain AppKit reads and a frame change on the main thread; `window` is live.
        unsafe {
            let screens: *mut AnyObject = msg_send![class, screens];
            let screen: *mut AnyObject = msg_send![screens, firstObject];
            if screen.is_null() {
                return;
            }
            let area: CGRect = msg_send![screen, visibleFrame];
            let (w, h) = (f64::from(W), f64::from(H));
            let origin = CGPoint::new(area.origin.x + (area.size.width - w) / 2., area.origin.y + area.size.height - h - GAP);
            let _: () = msg_send![window, setFrame: CGRect::new(origin, CGSize::new(w, h)), display: true];
        }
    });
}

/// Opens the hidden strip window. Until that has happened `open` fails.
pub fn prepare(cx: &mut App) {
    PREPARED.with(|p| p.borrow_mut().take());
    let open = cx.open_window(super::sized_options(W, H), |window, cx| {
        window.set_window_title(&tr("Recording"));
        window.on_window_should_close(cx, |_, _| false);
        cx.new(|_| Strip::new("", ""))
    });
    cx.spawn(async move |cx| {
        let view = match open.await {
            Ok(view) => view,
            Err(e) => return eprintln!("recording indicator: {e}"),
        };
        let Ok(Some(window)) = view.update(cx, |_, window, _| ns_window(window)) else {
            return eprintln!("recording indicator: no native window");
        };
        let (exec, cx) = (cx.foreground_executor().clone(), cx.clone());
        // gpui's App is not borrowed in here, so what these send can be handled
        super::defer(&exec.clone(), move || {
            // SAFETY: plain NSWindow setters and a getter on the main thread.
            let number: isize = unsafe {
                // borderless and non-activating: a click on Stop leaves the user's app in front
                let _: () = msg_send![window, setStyleMask: 1usize << 7];
                // a panel hides with its app unless told not to
                let _: () = msg_send![window, setHidesOnDeactivate: false];
                let _: () = msg_send![window, setCanHide: false];
                // every space, stationary, not in the window cycle, also over a full-screen app
                let _: () = msg_send![window, setCollectionBehavior: (1usize << 0) | (1usize << 4) | (1usize << 6) | (1usize << 8)];
                msg_send![window, windowNumber]
            };
            let Ok(number) = u32::try_from(number) else { return eprintln!("recording indicator: no native window") };
            windows::leave_out(number);
            place(&exec, window);
            PREPARED.with(|p| *p.borrow_mut() = Some(Prepared { view, window, number, cx }));
        });
    })
    .detach();
}

struct Live {
    window: Prepared,
    showing: u64,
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

fn order_out(window: *mut AnyObject) {
    // SAFETY: a live NSWindow, on the main thread.
    unsafe {
        let _: () = msg_send![window, orderOut: std::ptr::null::<AnyObject>()];
    }
}

impl Surface for Live {
    fn set(&self, text: &str, elapsed: &str) {
        let (text, elapsed) = (text.to_string(), elapsed.to_string());
        self.update(move |s| (s.text, s.elapsed) = (text.into(), elapsed.into()));
    }

    fn set_font(&self, font: &str) {
        let font = font.to_string();
        self.update(move |s| s.font = font.into());
    }

    fn rect(&self) -> Option<Rect> {
        // SAFETY: a live NSWindow, on the main thread.
        let f: CGRect = unsafe { msg_send![self.window.window, frame] };
        let (main, scale) = display::geometry(display::main_id());
        let px = |v: f64| (v * scale).round() as i32;
        // AppKit counts from the bottom of the primary screen
        let top = main.h - px(f.origin.y + f.size.height);
        Some(Rect { left: px(f.origin.x), top, right: px(f.origin.x + f.size.width), bottom: top + px(f.size.height) })
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        let (window, showing) = (self.window.window, self.showing);
        super::defer(self.window.cx.foreground_executor(), move || {
            if SHOWING.with(Cell::get) == showing {
                order_out(window);
            }
        });
    }
}

/// The `app::indicator` opener: shown without activating, and an error unless it can be seen.
pub fn open(_what: &StripFor, on_stop: Stop) -> Result<(Box<dyn Surface>, bool), String> {
    let window = PREPARED.with(|p| p.borrow().clone()).ok_or("recording indicator: cannot create the window")?;
    let showing = SHOWING.with(|s| {
        s.set(s.get() + 1);
        s.get()
    });
    // ordering sends nothing gpui answers by borrowing its `App`, so it can be done, and checked, right here
    // SAFETY: a live NSWindow, on the main thread.
    unsafe {
        let _: () = msg_send![window.window, orderFrontRegardless];
        // the window server only hears of it when the transaction commits, which is after this turn unless forced
        if let Some(class) = AnyClass::get(c"CATransaction") {
            let _: () = msg_send![class, flush];
        }
    }
    // the window server lists a window a few ms after it is ordered in: ask again before refusing (half a second)
    let mut why = windows::unseen(window.number);
    for _ in 0..50 {
        if why.is_none() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        why = windows::unseen(window.number);
    }
    if let Some(why) = why {
        order_out(window.window);
        return Err(format!("recording indicator: {why}"));
    }
    place(window.cx.foreground_executor(), window.window);
    let live = Live { window, showing };
    let stop: Rc<dyn Fn()> = Rc::from(on_stop);
    let font = recorder::i18n::font_for(recorder::i18n::lang());
    live.update(move |s| (s.on_stop, s.font) = (Some(stop), font.into()));
    Ok((Box::new(live), true))
}
