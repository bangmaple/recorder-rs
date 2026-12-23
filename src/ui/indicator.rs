//! The Slint window of the meeting strip; the logic is `recorder::app::indicator` (re-exported here).

pub use recorder::app::indicator::*;
#[cfg(windows)]
use crate::IndicatorWindow;
#[cfg(windows)]
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
#[cfg(windows)]
use recorder::meeting::win::Rect;
#[cfg(windows)]
#[cfg(windows)]
use recorder::platform::win_overlay;
#[cfg(windows)]
use slint::{CloseRequestResponse, ComponentHandle};
#[cfg(windows)]
use windows::Win32::Foundation::HWND;
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetSystemMetrics, SetForegroundWindow, SM_CXSCREEN};

/// Startup: the strip is this crate's Slint window (off Windows the default refuses with the reason).
pub fn install() {
    #[cfg(windows)]
    use_opener(open_real);
}

/// The strip cannot be closed by the user while a meeting is being recorded: Stop is the way out.
#[cfg(windows)]
pub fn close_policy() -> CloseRequestResponse {
    CloseRequestResponse::KeepWindowShown
}

/// The Slint side of the strip, not yet shown.
#[cfg(windows)]
fn build(what: &StripFor, on_stop: Stop) -> Result<IndicatorWindow, String> {
    let w = IndicatorWindow::new().map_err(|e| format!("recording indicator: {e}"))?;
    w.global::<crate::Lang>().set_font(recorder::i18n::font_for(recorder::i18n::lang()).into());
    let (t, e) = indicator_text(0, what, false);
    w.set_text(t.into());
    w.set_elapsed(e.into());
    w.on_stop(move || on_stop());
    w.window().on_close_requested(close_policy);
    let x = (unsafe { GetSystemMetrics(SM_CXSCREEN) } - w.window().size().width as i32) / 2;
    w.window().set_position(slint::PhysicalPosition::new(x.max(0), 8));
    Ok(w)
}

#[cfg(windows)]
struct Real(IndicatorWindow);

#[cfg(windows)]
impl Surface for Real {
    fn set_font(&self, font: &str) {
        self.0.global::<crate::Lang>().set_font(font.into());
    }
    fn set(&self, text: &str, elapsed: &str) {
        self.0.set_text(text.into());
        self.0.set_elapsed(elapsed.into());
    }
    fn rect(&self) -> Option<Rect> {
        let (p, s) = (self.0.window().position(), self.0.window().size());
        Some(Rect { left: p.x, top: p.y, right: p.x + s.width as i32, bottom: p.y + s.height as i32 })
    }
}

#[cfg(windows)]
impl Drop for Real {
    fn drop(&mut self) {
        let _ = self.0.hide();
    }
}

#[cfg(windows)]
fn open_real(what: &StripFor, on_stop: Stop) -> Result<(Box<dyn Surface>, bool), String> {
    let w = build(what, on_stop)?;
    let before = unsafe { GetForegroundWindow() };
    w.show().map_err(|e| format!("recording indicator: {e}"))?;
    let hwnd = match w.window().window_handle().window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => HWND(h.hwnd.get() as _),
        _ => return Err("recording indicator: no native window".into()),
    };
    let excluded = harden(hwnd);
    // the first show may have activated it: hand the keyboard back
    if !before.is_invalid() && unsafe { GetForegroundWindow() } == hwnd {
        unsafe {
            let _ = SetForegroundWindow(before);
        }
    }
    Ok((Box::new(Real(w)), excluded))
}

/// Hide, restyle (no taskbar button, never activated, topmost, left out of the recording), show without activating.
/// Excluding from capture needs Windows 10 2004+; returns false when it fails (the strip is then visible in the video).
#[cfg(windows)]
pub(crate) fn harden(hwnd: HWND) -> bool {
    harden_with(hwnd, |ex| ex | win_overlay::STRIP_EX as isize)
}

/// `harden` with the extended style computed by `style` (the outline adds click-through).
#[cfg(windows)]
pub(crate) fn harden_with(hwnd: HWND, style: fn(isize) -> isize) -> bool {
    let h = hwnd.0 as isize;
    win_overlay::hide(h);
    win_overlay::add_ex_style(h, style);
    let excluded = win_overlay::exclude_from_capture(h);
    win_overlay::raise_topmost(h);
    win_overlay::show_no_activate(h);
    excluded
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    // builds the real strip window
    fn the_user_cannot_close_the_strip_and_stop_still_works() {
        use slint::platform::WindowEvent;
        crate::ui::test_support::install_platform();
        let fired = std::rc::Rc::new(Cell::new(0));
        let f = fired.clone();
        let w = build(&StripFor::Meeting(recorder::meeting::MeetingApp::Zoom), Box::new(move || f.set(f.get() + 1))).unwrap();
        w.show().unwrap();
        assert_eq!(close_policy(), CloseRequestResponse::KeepWindowShown);
        w.window().dispatch_event(WindowEvent::CloseRequested);
        assert!(w.window().is_visible(), "Alt+F4 / close closed the strip while recording");
        w.invoke_stop();
        assert_eq!(fired.get(), 1);
        w.hide().unwrap();
    }
}
