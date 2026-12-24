//! The base of the GPUI overlay windows (recording strip, area outline, area selector): hidden `PopUp` windows whose
//! `HWND` is handed to `recorder::platform::win_overlay`. Tests record the calls instead of making them.
// macOS uses the selector and its own outline (AppKit calls): the Win32-call helpers stay unused there
#![cfg_attr(target_os = "macos", allow(dead_code, unused_imports))]

pub mod indicator;
#[cfg(target_os = "macos")]
pub mod indicator_mac;
#[cfg_attr(target_os = "macos", path = "outline_mac.rs")]
pub mod outline;
pub mod select;

use gpui::{size, App, Bounds, DisplayId, ForegroundExecutor, QuitMode, Window, WindowBackgroundAppearance, WindowBounds, WindowId, WindowKind, WindowOptions};
use recorder::capture::RectPx;

/// Startup (Windows): prepares the hidden windows and installs this front end's openers.
#[cfg(windows)]
pub fn install(cx: &mut App) {
    indicator::prepare(cx);
    outline::prepare(cx);
    select::install(cx);
    recorder::app::indicator::use_opener(indicator::open);
    recorder::app::area_select::use_outline(outline::open);
    recorder::app::area_select::use_opener(select::open);
}

/// Startup (macOS): the recording strip, the area selector and the outline.
#[cfg(target_os = "macos")]
pub fn install(cx: &mut App) {
    indicator_mac::prepare(cx);
    outline::prepare(cx);
    select::install(cx);
    recorder::app::indicator::use_opener(indicator_mac::open);
    recorder::app::area_select::use_outline(outline::open);
    recorder::app::area_select::use_opener(select::open);
}

/// A hidden, frameless, never-focused popup; `win_overlay` styles, places and shows it.
pub fn options(display: Option<DisplayId>) -> WindowOptions {
    WindowOptions {
        titlebar: None,
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        display_id: display,
        ..Default::default()
    }
}

/// `options` with a logical size (a placed window is resized in physical px afterwards).
pub fn sized_options(width: f32, height: f32) -> WindowOptions {
    let bounds = Bounds { origin: Default::default(), size: size(gpui::px(width), gpui::px(height)) };
    WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..options(None) }
}

/// The window's `HWND`; None off Windows.
#[cfg(windows)]
pub fn hwnd_of(w: &Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(w).map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => Some(h.hwnd.get()),
        _ => None,
    }
}

/// Tests: the window's id stands in for the handle.
#[cfg(not(windows))]
pub fn hwnd_of(w: &Window) -> Option<isize> {
    Some(w.window_handle().window_id().as_u64() as isize)
}

/// Runs `f` on a later turn of the UI thread, in the order queued. For Win32 calls that send `WM_SIZE`, `WM_MOVE` or
/// `WM_ACTIVATE`: gpui handles those by borrowing its `App`, which the caller may be holding.
pub fn defer(exec: &ForegroundExecutor, f: impl FnOnce() + 'static) {
    exec.spawn(async move { f() }).detach();
}

/// Hidden overlay windows must not keep the app alive: quit when the main window closes instead, unless a tray
/// keeps the app running.
pub fn quit_with_main_window(main: WindowId, has_tray: impl Fn(&App) -> bool + 'static, quit: impl Fn(&mut App) + 'static, cx: &mut App) {
    cx.set_quit_mode(QuitMode::Explicit);
    cx.on_window_closed(move |cx, id| {
        if id == main && !has_tray(cx) {
            quit(cx)
        }
    })
    .detach();
}

/// One Win32 call on an overlay window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Call {
    /// Bare popup frame: no caption, border or shadow.
    Frame,
    ExStrip,
    ExOutline,
    ExSelector,
    Opaque,
    Exclude,
    Place(RectPx),
    ShowNoActivate,
    ShowAndFocus,
    Hide,
    /// Asks whether the window still exists.
    Exists,
    /// Asks whether the window is shown.
    Visible,
}

/// Makes the call; false only when the OS refuses `Exclude`, or the answer to `Exists`/`Visible` is no.
#[cfg(windows)]
pub fn run(h: isize, call: Call) -> bool {
    use recorder::platform::win_overlay as os;
    use windows::Win32::UI::WindowsAndMessaging::{WS_EX_TOOLWINDOW, WS_EX_TOPMOST};
    match call {
        Call::Frame => os::strip_frame(h),
        Call::ExStrip => os::add_ex_style(h, |ex| ex | os::STRIP_EX as isize),
        Call::ExOutline => os::add_ex_style(h, os::outline_ex_style),
        Call::ExSelector => os::add_ex_style(h, |ex| ex | (WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0) as isize),
        Call::Opaque => os::make_opaque_layered(h),
        Call::Exclude => return os::exclude_from_capture(h),
        Call::Place(r) => {
            // twice: a move to a monitor with another DPI makes gpui resize the window to Windows' suggestion
            os::place(h, r);
            os::place(h, r);
        }
        Call::ShowNoActivate => os::show_no_activate(h),
        Call::ShowAndFocus => os::show_and_focus(h),
        Call::Hide => os::hide(h),
        Call::Exists => return os::is_window(h),
        Call::Visible => return os::is_visible(h),
    }
    true
}

#[cfg(windows)]
pub fn dpi(h: isize) -> u32 {
    recorder::platform::win_overlay::dpi(h)
}

#[cfg(windows)]
pub fn cursor() -> Option<(i32, i32)> {
    recorder::platform::win_overlay::cursor_pos()
}

#[cfg(not(windows))]
pub use fake::{cursor, dpi, run};

/// The recorded calls of this test thread.
#[cfg(not(windows))]
pub mod fake {
    use super::Call;
    use std::cell::{Cell, RefCell};

    thread_local! {
        static LOG: RefCell<Vec<(isize, Call)>> = const { RefCell::new(Vec::new()) };
        static REFUSE: Cell<bool> = const { Cell::new(false) };
        static FAIL: Cell<Option<Call>> = const { Cell::new(None) };
    }

    pub fn run(h: isize, call: Call) -> bool {
        LOG.with(|l| l.borrow_mut().push((h, call)));
        !(call == Call::Exclude && REFUSE.with(Cell::get) || FAIL.with(Cell::get) == Some(call))
    }

    pub fn dpi(_h: isize) -> u32 {
        144
    }

    pub fn cursor() -> Option<(i32, i32)> {
        None
    }

    /// Empties the log; `refuse`: the OS will not leave a window out of captures.
    pub fn reset(refuse: bool) {
        LOG.with(|l| l.borrow_mut().clear());
        REFUSE.with(|r| r.set(refuse));
        FAIL.with(|f| f.set(None));
    }

    /// This call answers no from now on.
    pub fn fail(call: Option<Call>) {
        FAIL.with(|f| f.set(call));
    }

    pub fn log() -> Vec<(isize, Call)> {
        LOG.with(|l| l.borrow().clone())
    }
}
