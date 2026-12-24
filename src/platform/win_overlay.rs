//! The raw Win32 calls behind the recording strip, the area outline and the area selector (both front ends).
//! Every `h` is an `HWND` as `isize`, so callers need no `windows` types.

use crate::capture::RectPx;
use windows::Win32::Foundation::{COLORREF, HWND, POINT};
use windows::core::PWSTR;
use windows::Win32::System::RemoteDesktop::{
    WTSFreeMemory, WTSQuerySessionInformationW, WTSSessionInfoEx, WTSINFOEXW, WTS_CURRENT_SESSION, WTS_SESSIONSTATE_UNLOCK,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowLongPtrW, IsWindow, IsWindowVisible, SetForegroundWindow, SetLayeredWindowAttributes, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, GWL_EXSTYLE, GWL_STYLE, HWND_TOPMOST, LWA_ALPHA, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE, WDA_EXCLUDEFROMCAPTURE, WS_CLIPSIBLINGS, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
};

/// Never activated, no taskbar button, topmost.
pub const STRIP_EX: u32 = WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0;

fn hwnd(h: isize) -> HWND {
    HWND(h as _)
}

/// The outline's extended style: never activated, topmost, no taskbar button, and click-through (TRANSPARENT needs
/// LAYERED) so the mouse reaches the recorded area underneath. Real click-through is manual check M-1.
pub fn outline_ex_style(ex: isize) -> isize {
    ex | (STRIP_EX | WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0) as isize
}

/// A bare popup frame (no caption, border or shadow), keeping the window's visibility.
pub fn strip_frame(h: isize) {
    unsafe {
        let visible = GetWindowLongPtrW(hwnd(h), GWL_STYLE) & WS_VISIBLE.0 as isize;
        SetWindowLongPtrW(hwnd(h), GWL_STYLE, (WS_POPUP.0 | WS_CLIPSIBLINGS.0) as isize | visible);
        let _ = SetWindowPos(hwnd(h), None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
    }
}

/// Replaces the extended style with `f(current)`.
pub fn add_ex_style(h: isize, f: fn(isize) -> isize) {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd(h), GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd(h), GWL_EXSTYLE, f(ex));
    }
}

/// Fully opaque layered alpha: the toolkit keeps painting, a click-through window stays click-through.
pub fn make_opaque_layered(h: isize) {
    unsafe {
        let _ = SetLayeredWindowAttributes(hwnd(h), COLORREF(0), 255, LWA_ALPHA);
    }
}

/// Leaves the window out of screen captures (Windows 10 2004+); false when the OS refuses.
pub fn exclude_from_capture(h: isize) -> bool {
    unsafe { SetWindowDisplayAffinity(hwnd(h), WDA_EXCLUDEFROMCAPTURE).is_ok() }
}

/// Topmost at `r` (physical px), without activating.
pub fn place(h: isize, r: RectPx) {
    unsafe {
        let _ = SetWindowPos(hwnd(h), Some(HWND_TOPMOST), r.x, r.y, r.w.max(1), r.h.max(1), SWP_NOACTIVATE);
    }
}

/// Topmost where it is, without activating; also applies a changed frame or extended style.
pub fn raise_topmost(h: isize) {
    unsafe {
        let _ = SetWindowPos(hwnd(h), Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED);
    }
}

pub fn show_no_activate(h: isize) {
    unsafe {
        let _ = ShowWindow(hwnd(h), SW_SHOWNOACTIVATE);
    }
}

pub fn show_and_focus(h: isize) {
    unsafe {
        let _ = ShowWindow(hwnd(h), SW_SHOW);
        let _ = SetForegroundWindow(hwnd(h));
    }
}

pub fn hide(h: isize) {
    unsafe {
        let _ = ShowWindow(hwnd(h), SW_HIDE);
    }
}

pub fn is_window(h: isize) -> bool {
    unsafe { IsWindow(Some(hwnd(h))) }.as_bool()
}

/// Shown (`WS_VISIBLE`); false for a destroyed window too.
pub fn is_visible(h: isize) -> bool {
    unsafe { IsWindowVisible(hwnd(h)) }.as_bool()
}

/// The session's screen is locked, so no window of ours can be seen. Fails closed: a failed query counts as locked.
pub fn session_locked() -> bool {
    let (mut buf, mut len) = (PWSTR::null(), 0u32);
    unsafe {
        if WTSQuerySessionInformationW(None, WTS_CURRENT_SESSION, WTSSessionInfoEx, &mut buf, &mut len).is_err() {
            return true;
        }
        let info = buf.0 as *const WTSINFOEXW;
        let unlocked = len as usize >= std::mem::size_of::<WTSINFOEXW>()
            && (*info).Level == 1
            && (*info).Data.WTSInfoExLevel1.SessionFlags == WTS_SESSIONSTATE_UNLOCK as i32;
        WTSFreeMemory(buf.0 as _);
        !unlocked
    }
}

/// The mouse position in desktop px.
pub fn cursor_pos() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) }.ok().map(|_| (p.x, p.y))
}

/// The window's DPI (96 when the handle is bad).
pub fn dpi(h: isize) -> u32 {
    match unsafe { GetDpiForWindow(hwnd(h)) } {
        0 => 96,
        d => d,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outline_is_click_through_and_stays_a_tool_window() {
        let ex = outline_ex_style(0);
        for (f, n) in [(WS_EX_TRANSPARENT, "TRANSPARENT"), (WS_EX_LAYERED, "LAYERED"), (WS_EX_TOOLWINDOW, "TOOLWINDOW"), (WS_EX_NOACTIVATE, "NOACTIVATE"), (WS_EX_TOPMOST, "TOPMOST")] {
            assert!(ex & f.0 as isize != 0, "{n} missing");
        }
    }

    #[test]
    fn strip_ex_is_never_activated() {
        for (f, n) in [(WS_EX_NOACTIVATE, "NOACTIVATE"), (WS_EX_TOOLWINDOW, "TOOLWINDOW"), (WS_EX_TOPMOST, "TOPMOST")] {
            assert!(STRIP_EX & f.0 != 0, "{n} missing");
        }
        assert_eq!(STRIP_EX & WS_EX_TRANSPARENT.0, 0, "the strip's Stop button takes clicks");
    }
}
