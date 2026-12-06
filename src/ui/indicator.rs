//! The always-visible "recording a meeting" strip: one per UI thread, shown for every `Origin::Meeting` recording
//! (auto-started or prompted) and hidden on every stop path (`record::finish_stop`, a failed start, shutdown).
//! The window itself sits behind `Surface`/`Open`, so tests never create a real one.

#[cfg(windows)]
use crate::IndicatorWindow;
#[cfg(windows)]
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use recorder::meeting::win::Rect;
use recorder::meeting::MeetingApp;
use slint::CloseRequestResponse;
#[cfg(windows)]
use slint::ComponentHandle;
use std::cell::{Cell, RefCell};
#[cfg(windows)]
use windows::Win32::Foundation::HWND;
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetSystemMetrics, GetWindowLongPtrW, SetForegroundWindow, SetWindowDisplayAffinity, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, GWL_EXSTYLE, HWND_TOPMOST, SM_CXSCREEN, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SW_HIDE, SW_SHOWNOACTIVATE, WDA_EXCLUDEFROMCAPTURE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};

/// (title, elapsed) for the strip; hours are not wrapped.
pub fn indicator_text(elapsed_secs: u64, app: MeetingApp, paused: bool) -> (String, String) {
    let s = elapsed_secs;
    let t = if paused { recorder::i18n::tr("Paused").into_owned() } else { format!("Recording meeting ({})", app.label()) };
    (t, format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60))
}

/// A shown strip; dropping it hides the window.
pub trait Surface {
    fn set(&self, text: &str, elapsed: &str);
    /// Where the strip is on screen (physical pixels), if known.
    fn rect(&self) -> Option<Rect>;
    /// The language font (`Lang.font`); fakes ignore it.
    fn set_font(&self, _font: &str) {}
}

pub type Stop = Box<dyn Fn()>;
/// The surface and whether it is excluded from capture.
pub type Open = fn(MeetingApp, Stop) -> Result<(Box<dyn Surface>, bool), String>;

thread_local! {
    static OPEN: Cell<Open> = const { Cell::new(open_real) };
    static SHOWN: RefCell<Option<(MeetingApp, Box<dyn Surface>)>> = const { RefCell::new(None) };
}

/// Shows the strip (replacing a stale one); `Err` when the window cannot be created. `Ok(false)`: it is shown but
/// the OS would not leave it out of the recording (logged; the strip is never hidden for that).
pub fn show(app: MeetingApp, on_stop: Stop) -> Result<bool, String> {
    hide();
    let (s, excluded) = OPEN.with(Cell::get)(app, on_stop)?;
    if !excluded {
        eprintln!("recording indicator: cannot be excluded from capture; it may appear in the video");
    }
    let (t, e) = indicator_text(0, app, false);
    s.set(&t, &e);
    SHOWN.with(|c| *c.borrow_mut() = Some((app, s)));
    Ok(excluded)
}

/// The strip cannot be closed by the user while a meeting is being recorded: Stop is the way out.
#[cfg_attr(not(windows), allow(dead_code))] // the window that uses it is Windows-only
pub fn close_policy() -> CloseRequestResponse {
    CloseRequestResponse::KeepWindowShown
}

/// The Slint side of the strip, not yet shown.
#[cfg(windows)]
fn build(app: MeetingApp, on_stop: Stop) -> Result<IndicatorWindow, String> {
    let w = IndicatorWindow::new().map_err(|e| format!("recording indicator: {e}"))?;
    w.global::<crate::Lang>().set_font(recorder::i18n::font_for(recorder::i18n::lang()).into());
    let (t, e) = indicator_text(0, app, false);
    w.set_text(t.into());
    w.set_elapsed(e.into());
    w.on_stop(move || on_stop());
    w.window().on_close_requested(close_policy);
    let x = (unsafe { GetSystemMetrics(SM_CXSCREEN) } - w.window().size().width as i32) / 2;
    w.window().set_position(slint::PhysicalPosition::new(x.max(0), 8));
    Ok(w)
}

/// Re-applies the language font to the strip if it is open (language switched while recording).
pub fn set_font(font: &str) {
    SHOWN.with(|c| if let Some((_, s)) = &*c.borrow() { s.set_font(font) });
}

pub fn hide() {
    let s = SHOWN.with(|c| c.borrow_mut().take()); // dropped outside the borrow
    drop(s);
}

/// The shown strip's screen rectangle, so a capture check can leave it out.
pub fn rect() -> Option<Rect> {
    SHOWN.with(|c| c.borrow().as_ref().and_then(|(_, s)| s.rect()))
}

pub fn is_shown() -> bool {
    SHOWN.with(|c| c.borrow().is_some())
}

/// Refreshes the elapsed time of the shown strip (no-op when none).
pub fn tick(elapsed_secs: u64, paused: bool) {
    SHOWN.with(|c| {
        if let Some((app, s)) = c.borrow().as_ref() {
            let (t, e) = indicator_text(elapsed_secs, *app, paused);
            s.set(&t, &e);
        }
    });
}

#[cfg(test)]
pub fn use_opener(o: Open) {
    OPEN.with(|c| c.set(o));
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
fn open_real(app: MeetingApp, on_stop: Stop) -> Result<(Box<dyn Surface>, bool), String> {
    let w = build(app, on_stop)?;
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
    harden_with(hwnd, |ex| ex | (WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0) as isize)
}

/// `harden` with the extended style computed by `style` (the outline adds click-through).
#[cfg(windows)]
pub(crate) fn harden_with(hwnd: HWND, style: fn(isize) -> isize) -> bool {
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style(ex));
        let excluded = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_ok();
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        excluded
    }
}

/// Off Windows the strip is a capability that is turned off (`caps::Capability::RecIndicator`): the reason is the error.
#[cfg(not(windows))]
fn open_real(_app: MeetingApp, _on_stop: Stop) -> Result<(Box<dyn Surface>, bool), String> {
    use recorder::platform::caps::{support, Capability, Support};
    match support(Capability::RecIndicator) {
        Support::Yes => Err("recording indicator: no native window".into()),
        Support::No(why) => Err(recorder::i18n::tr_known(why).into_owned()),
    }
}

/// A strip that only logs; tests never create a real window. State is per thread (one test = one thread).
#[cfg(test)]
pub mod fake {
    use super::*;

    thread_local! {
        static LOG: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        static SETS: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
        static STOP: RefCell<Option<Stop>> = const { RefCell::new(None) };
        static FAIL: Cell<bool> = const { Cell::new(false) };
        static UNEXCLUDED: Cell<bool> = const { Cell::new(false) };
    }

    struct S;
    impl Surface for S {
        fn set(&self, text: &str, elapsed: &str) {
            SETS.with(|l| l.borrow_mut().push((text.into(), elapsed.into())));
        }
        fn rect(&self) -> Option<Rect> {
            Some(STRIP)
        }
    }

    /// Where the fake strip "is": top-centre of a 1920 screen.
    pub const STRIP: Rect = Rect { left: 760, top: 8, right: 1160, bottom: 48 };
    impl Drop for S {
        fn drop(&mut self) {
            let _ = LOG.try_with(|l| l.borrow_mut().push("hide".into())); // may run at thread exit
        }
    }

    fn open(app: MeetingApp, stop: Stop) -> Result<(Box<dyn Surface>, bool), String> {
        if FAIL.with(Cell::get) {
            return Err("recording indicator: cannot create the window".into());
        }
        LOG.with(|l| l.borrow_mut().push(format!("open {}", app.label())));
        STOP.with(|s| *s.borrow_mut() = Some(stop));
        Ok((Box::new(S), !UNEXCLUDED.with(Cell::get)))
    }

    /// The fake OS refuses to leave the strip out of the recording.
    pub fn refuse_exclusion(on: bool) {
        UNEXCLUDED.with(|f| f.set(on));
    }

    pub fn refused() -> bool {
        UNEXCLUDED.with(Cell::get)
    }

    /// Fresh fake for this thread; no strip is shown.
    pub fn install() {
        hide();
        use_opener(open);
        LOG.with(|l| l.borrow_mut().clear());
        SETS.with(|l| l.borrow_mut().clear());
        STOP.with(|s| s.borrow_mut().take());
        FAIL.with(|f| f.set(false));
        UNEXCLUDED.with(|f| f.set(false));
    }

    pub fn fail_to_open(on: bool) {
        FAIL.with(|f| f.set(on));
    }

    /// "open <app>" / "hide" in order.
    pub fn log() -> Vec<String> {
        LOG.with(|l| l.borrow().clone())
    }

    pub fn last_set() -> Option<(String, String)> {
        SETS.with(|l| l.borrow().last().cloned())
    }

    /// Clicks Stop on the last strip.
    pub fn press_stop() {
        let f = STOP.with(|s| s.borrow_mut().take()).expect("no strip was opened");
        f();
        STOP.with(|s| *s.borrow_mut() = Some(f));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_names_the_app_and_formats_hours() {
        assert_eq!(indicator_text(0, MeetingApp::Teams, false), ("Recording meeting (Teams)".into(), "00:00:00".into()));
        assert_eq!(indicator_text(59, MeetingApp::Zoom, false).1, "00:00:59");
        assert_eq!(indicator_text(3_661, MeetingApp::Meet, false), ("Recording meeting (Google Meet)".into(), "01:01:01".into()));
        assert_eq!(indicator_text(100 * 3600 + 5, MeetingApp::Zoom, false).1, "100:00:05");
    }

    #[test]
    fn indicator_text_paused() {
        assert_eq!(indicator_text(61, MeetingApp::Teams, true), ("Paused".into(), "00:01:01".into()));
    }

    #[test]
    fn show_tick_hide_drive_the_surface_and_replace_a_stale_strip() {
        fake::install();
        assert!(!is_shown());
        show(MeetingApp::Zoom, Box::new(|| {})).unwrap();
        assert!(is_shown());
        assert_eq!(fake::last_set(), Some(("Recording meeting (Zoom)".into(), "00:00:00".into())));
        tick(3725, false);
        assert_eq!(fake::last_set(), Some(("Recording meeting (Zoom)".into(), "01:02:05".into())));
        show(MeetingApp::Teams, Box::new(|| {})).unwrap(); // replaces, never two strips
        assert_eq!(fake::log(), ["open Zoom", "hide", "open Teams"]);
        hide();
        hide();
        tick(9, false);
        assert!(!is_shown());
        assert_eq!(fake::log(), ["open Zoom", "hide", "open Teams", "hide"]);
    }

    #[test]
    fn exclusion_failure_is_reported_but_the_strip_stays() {
        fake::install();
        assert_eq!(show(MeetingApp::Zoom, Box::new(|| {})), Ok(true));
        fake::refuse_exclusion(true);
        assert_eq!(show(MeetingApp::Zoom, Box::new(|| {})), Ok(false));
        assert!(is_shown());
        hide();
    }

    #[test]
    #[cfg(windows)] // builds the real strip window
    fn the_user_cannot_close_the_strip_and_stop_still_works() {
        use slint::platform::WindowEvent;
        crate::ui::test_support::install_platform();
        let fired = std::rc::Rc::new(Cell::new(0));
        let f = fired.clone();
        let w = build(MeetingApp::Zoom, Box::new(move || f.set(f.get() + 1))).unwrap();
        w.show().unwrap();
        assert_eq!(close_policy(), CloseRequestResponse::KeepWindowShown);
        w.window().dispatch_event(WindowEvent::CloseRequested);
        assert!(w.window().is_visible(), "Alt+F4 / close closed the strip while recording");
        w.invoke_stop();
        assert_eq!(fired.get(), 1);
        w.hide().unwrap();
    }

    #[test]
    fn a_window_that_cannot_be_created_is_an_error_and_nothing_is_shown() {
        fake::install();
        fake::fail_to_open(true);
        assert!(show(MeetingApp::Zoom, Box::new(|| {})).is_err());
        assert!(!is_shown());
    }
}
