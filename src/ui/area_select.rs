//! Area selector (T6): one dimmed, capture-excluded window per monitor; the drag picks a rectangle on one of them.
//! While an Area recording runs, a thin outline sits just outside the recorded area (also excluded from capture,
//! never shown when the OS refuses the exclusion). No hooks: the selector windows get the mouse and keys themselves.

#[cfg(any(windows, test))]
use super::indicator;
use crate::{App, AreaSelectWindow};
#[cfg(windows)]
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use recorder::capture::area::{self, Key, Monitor, SelOutcome, SelState};
use recorder::capture::RectPx;
use recorder::settings::AreaSel;
use slint::ComponentHandle;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
#[cfg(windows)]
use windows::Win32::Foundation::HWND;
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongPtrW, SetWindowDisplayAffinity, SetWindowLongPtrW, ShowWindow, GWL_EXSTYLE,
    SW_HIDE, WDA_EXCLUDEFROMCAPTURE, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Record,
    Shot,
}

/// (monitor device name, `HMONITOR`, area relative to that monitor in physical px), or `None` when cancelled.
pub type Done = Box<dyn FnOnce(Option<(String, u64, RectPx)>) + Send>;

thread_local! {
    static OPEN: Cell<fn(Purpose, Done)> = const { Cell::new(open_real) };
    static OUTLINE: RefCell<Option<Box<dyn std::any::Any>>> = const { RefCell::new(None) };
    static MONITORS: Cell<fn() -> Vec<Monitor>> = const { Cell::new(area::monitors) };
}

/// Opens the selector on every monitor (UI thread, returns at once); `done` runs once on the UI thread.
pub fn open(purpose: Purpose, done: Done) {
    OPEN.with(Cell::get)(purpose, done)
}

#[cfg(test)]
pub fn use_opener(f: fn(Purpose, Done)) {
    OPEN.with(|c| c.set(f));
}

/// The attached monitors (tests swap the source).
pub fn monitors() -> Vec<Monitor> {
    MONITORS.with(Cell::get)()
}

#[cfg(test)]
pub fn use_monitors(f: fn() -> Vec<Monitor>) {
    MONITORS.with(|c| c.set(f));
}

/// Area tile and the "Change area" link: choose, save. `record`: then start the recording (REC with no saved area).
pub fn pick(ui: &App, record: Option<super::record::Ctx>) {
    let weak = ui.as_weak();
    open(
        Purpose::Record,
        Box::new(move |sel| {
            let Some((monitor, _, r)) = sel else { return };
            let size = monitors().iter().find(|m| m.name == monitor).map_or((0, 0), |m| (m.rect.w, m.rect.h));
            let _ = weak.upgrade_in_event_loop(move |ui| {
                super::settings::stash_mut(|s| s.area = Some(AreaSel { monitor, x: r.x, y: r.y, w: r.w, h: r.h, mon_w: size.0, mon_h: size.1 }));
                super::settings::refresh_summary_now(&ui);
                if let Some(c) = record {
                    let _ = super::record::start_from(&ui, &c, recorder::control::policy::Origin::User, None, None, None);
                } else if let Err(e) = c_persist(&ui) {
                    super::set_status(&ui, e);
                }
            });
        }),
    );
}

fn c_persist(ui: &App) -> Result<bool, String> {
    if cfg!(test) {
        return Ok(false); // tests never write settings.json
    }
    super::settings::persist_settings(ui)
}

/// The saved area in desktop px, when its monitor is still there and it fits.
pub fn saved_rect(a: &AreaSel) -> Option<(u64, RectPx, RectPx)> {
    let mons = monitors();
    let list: Vec<(String, RectPx)> = mons.iter().map(|m| (m.name.clone(), m.rect)).collect();
    let (i, r) = area::validate_saved(a, &list)?;
    Some((mons[i].handle, mons[i].rect, r))
}

/// Shows the outline around desktop rect `r`; false (nothing shown) when it cannot be left out of the recording.
pub fn show_outline(r: RectPx) -> bool {
    hide_outline();
    let Some((w, excluded)) = outline_real(r) else { return false };
    if !excluded {
        return false; // `w` dropped: an outline inside the video would be worse than none
    }
    OUTLINE.with(|o| *o.borrow_mut() = Some(w));
    true
}

pub fn hide_outline() {
    // try_with: also safe from the exit path, after thread-local destruction has begun
    let w = OUTLINE.try_with(|o| o.borrow_mut().take()).ok().flatten();
    drop(w);
}

#[cfg(test)]
pub fn outline_shown() -> bool {
    OUTLINE.with(|o| o.borrow().is_some())
}

/// The outline's extended style: never activated, topmost, no taskbar button, and click-through (TRANSPARENT needs
/// LAYERED) so the mouse reaches the recorded area underneath. Real click-through is manual check M-1.
#[cfg(windows)]
pub(crate) fn outline_ex_style(ex: isize) -> isize {
    ex | (WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0 | WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0) as isize
}

#[cfg(windows)]
fn hwnd_of(w: &slint::Window) -> Option<HWND> {
    match w.window_handle().window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => Some(HWND(h.hwnd.get() as _)),
        _ => None,
    }
}

fn place(w: &slint::Window, r: RectPx) {
    w.set_position(slint::PhysicalPosition::new(r.x, r.y));
    w.set_size(slint::PhysicalSize::new(r.w.max(1) as u32, r.h.max(1) as u32));
}

#[cfg(all(not(test), windows))]
struct Outline(crate::AreaOutlineWindow);
#[cfg(all(not(test), windows))]
impl Drop for Outline {
    fn drop(&mut self) {
        let _ = self.0.hide();
    }
}

fn outline_real(r: RectPx) -> Option<(Box<dyn std::any::Any>, bool)> {
    #[cfg(test)]
    return Some((Box::new(r), !indicator::fake::refused()));
    #[cfg(not(test))]
    outline_win(r)
}

/// Off Windows there is no capture-excluded outline (`caps::Capability::AreaCapture`): none is shown.
#[cfg(all(not(test), not(windows)))]
fn outline_win(_r: RectPx) -> Option<(Box<dyn std::any::Any>, bool)> {
    None
}

#[cfg(all(not(test), windows))]
fn outline_win(r: RectPx) -> Option<(Box<dyn std::any::Any>, bool)> {
    let w = crate::AreaOutlineWindow::new().ok()?;
    // 2 px band just outside the area: the recorded pixels stay untouched
    place(w.window(), RectPx { x: r.x - 2, y: r.y - 2, w: r.w + 4, h: r.h + 4 });
    w.show().ok()?;
    let h = hwnd_of(w.window())?;
    let excluded = indicator::harden_with(h, outline_ex_style);
    // fully opaque layered alpha: Slint keeps painting, the window stays click-through
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SetLayeredWindowAttributes(h, Default::default(), 255, windows::Win32::UI::WindowsAndMessaging::LWA_ALPHA);
    }
    Some((Box::new(Outline(w)), excluded))
}

struct Sel {
    wins: Vec<(Monitor, AreaSelectWindow, SelState)>,
    active: Option<usize>,
    done: Option<Done>,
}

/// Hides every selector window and answers once; the windows are dropped after the current callback returns.
fn finish(st: &Rc<RefCell<Sel>>, out: Option<(String, u64, RectPx)>) {
    let (wins, done) = {
        let mut s = st.borrow_mut();
        (std::mem::take(&mut s.wins), s.done.take())
    };
    for (_, w, _) in &wins {
        let _ = w.hide();
    }
    slint::Timer::single_shot(std::time::Duration::ZERO, move || drop(wins));
    if let Some(d) = done {
        d(out);
    }
}

fn open_real(_purpose: Purpose, done: Done) {
    let st = Rc::new(RefCell::new(Sel { wins: Vec::new(), active: None, done: Some(done) }));
    for m in monitors() {
        let Ok(w) = AreaSelectWindow::new() else { continue };
        w.global::<crate::Lang>().set_font(recorder::i18n::font_for(recorder::i18n::lang()).into());
        place(w.window(), m.rect);
        let i = st.borrow().wins.len();
        let s2 = st.clone();
        w.on_dragged(move |ax, ay, bx, by| drag(&s2, i, (ax, ay), (bx, by)));
        let s2 = st.clone();
        w.on_key(move |k, shift| key(&s2, i, k, shift));
        let s2 = st.clone();
        w.window().on_close_requested(move || {
            finish(&s2, None);
            slint::CloseRequestResponse::HideWindow
        });
        st.borrow_mut().wins.push((m.clone(), w, SelState { mon: m.rect, rect: None }));
    }
    let ok = {
        let s = st.borrow();
        let n = s.wins.len();
        n > 0 && bring_up_all(n, &mut |i, op| real_op(&s.wins[i].1, op))
    };
    if !ok {
        finish(&st, None); // no monitor, a window missing or not excludable: never record a dimmed screen
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    /// Create the native window and keep it hidden (no taskbar button).
    Create,
    Exclude,
    Show,
}

/// Every window is created hidden, excluded from capture, then shown; false as soon as one step fails (the caller
/// cancels and hides them all, so a dimmed window that could end up in the video never stays).
fn bring_up_all(n: usize, op: &mut dyn FnMut(usize, Op) -> bool) -> bool {
    (0..n).all(|i| op(i, Op::Create) && op(i, Op::Exclude)) && (0..n).all(|i| op(i, Op::Show))
}

#[cfg(windows)]
fn real_op(w: &AreaSelectWindow, op: Op) -> bool {
    match op {
        Op::Create => {
            // Slint creates the native window on the first show: hide it again before anything is painted
            let Some(h) = w.show().ok().and_then(|_| hwnd_of(w.window())) else { return false };
            unsafe {
                let _ = ShowWindow(h, SW_HIDE);
                SetWindowLongPtrW(h, GWL_EXSTYLE, GetWindowLongPtrW(h, GWL_EXSTYLE) | WS_EX_TOOLWINDOW.0 as isize);
            }
            true
        }
        Op::Exclude => hwnd_of(w.window()).is_some_and(exclude),
        Op::Show => w.show().is_ok(),
    }
}

/// Off Windows no selector window can be left out of the recording, so none is ever shown (the caller cancels).
#[cfg(not(windows))]
fn real_op(_w: &AreaSelectWindow, _op: Op) -> bool {
    false
}

#[cfg(windows)]
fn exclude(h: HWND) -> bool {
    unsafe { SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE).is_ok() }
}

fn drag(st: &Rc<RefCell<Sel>>, i: usize, a: (f32, f32), b: (f32, f32)) {
    let mut s = st.borrow_mut();
    s.active = Some(i);
    for (j, (m, w, sel)) in s.wins.iter_mut().enumerate() {
        if j != i {
            sel.rect = None;
            w.set_has_sel(false);
            continue;
        }
        let scale = w.window().scale_factor();
        sel.rect = area::normalize(area::to_physical(m.rect, scale, a.0, a.1), area::to_physical(m.rect, scale, b.0, b.1), m.rect);
        show_sel(w, m.rect, sel.rect);
    }
}

fn show_sel(w: &AreaSelectWindow, mon: RectPx, r: Option<RectPx>) {
    w.set_has_sel(r.is_some());
    if let Some(r) = r {
        let s = w.window().scale_factor();
        let l = |v: i32| v as f32 / s;
        w.set_sel_x(l(r.x - mon.x));
        w.set_sel_y(l(r.y - mon.y));
        w.set_sel_w(l(r.w));
        w.set_sel_h(l(r.h));
        w.set_size_label(format!("{} × {}", r.w, r.h).into());
    }
}

fn key(st: &Rc<RefCell<Sel>>, i: usize, k: i32, shift: bool) {
    let k = match k {
        0 => Key::Esc,
        1 => Key::Enter,
        2 => Key::Left,
        3 => Key::Right,
        4 => Key::Up,
        _ => Key::Down,
    };
    let idx = st.borrow().active.unwrap_or(i);
    let out = {
        let mut s = st.borrow_mut();
        let Some((m, w, sel)) = s.wins.get_mut(idx) else { return };
        let o = sel.key(k, shift);
        show_sel(w, m.rect, sel.rect);
        o.map_confirm(|r| (m.name.clone(), m.handle, RectPx { x: r.x - m.rect.x, y: r.y - m.rect.y, w: r.w, h: r.h }))
    };
    match out {
        Some(Some(v)) => finish(st, Some(v)),
        Some(None) => finish(st, None),
        None => {}
    }
}

trait MapConfirm {
    /// None: keep going; Some(None): cancel; Some(Some(v)): confirmed.
    fn map_confirm<T>(self, f: impl FnOnce(RectPx) -> T) -> Option<Option<T>>;
}
impl MapConfirm for SelOutcome {
    fn map_confirm<T>(self, f: impl FnOnce(RectPx) -> T) -> Option<Option<T>> {
        match self {
            SelOutcome::Continue => None,
            SelOutcome::Cancel => Some(None),
            SelOutcome::Confirm(r) => Some(Some(f(r))),
        }
    }
}

#[cfg(test)]
pub mod fake {
    use super::*;

    thread_local! {
        /// What the fake selector answers, and the purposes it was opened with.
        static ANSWER: RefCell<Option<(String, u64, RectPx)>> = const { RefCell::new(None) };
        pub static OPENED: RefCell<Vec<Purpose>> = const { RefCell::new(Vec::new()) };
    }

    fn open(p: Purpose, done: Done) {
        OPENED.with(|o| o.borrow_mut().push(p));
        done(ANSWER.with(|a| a.borrow().clone()));
    }

    fn mons() -> Vec<Monitor> {
        vec![Monitor { name: r"\\.\DISPLAY1".into(), rect: RectPx { x: 0, y: 0, w: 1920, h: 1080 }, handle: 65537 }]
    }

    pub fn install(answer: Option<(String, u64, RectPx)>) {
        use_opener(open);
        use_monitors(mons);
        OPENED.with(|o| o.borrow_mut().clear());
        ANSWER.with(|a| *a.borrow_mut() = answer);
    }
}

#[cfg(test)]
mod tests {
    use super::super::record::{fake as rfake, Ctx, StartFn};
    use super::super::test_support;
    use super::*;
    use recorder::engine::{CaptureSource, Recorder};
    use recorder::settings::{RecordMode, Settings};
    use std::sync::{Arc, Mutex};

    struct Nop;
    impl Recorder for Nop {
        fn stop(self: Box<Self>) -> Result<(), String> {
            Ok(())
        }
        fn alive(&self) -> bool {
            true
        }
        fn info(&self) -> String {
            "fake".into()
        }
    }

    fn rig() -> (App, Ctx, Arc<Mutex<Vec<Settings>>>) {
        let (ui, _, _) = rfake::app();
        let log: Arc<Mutex<Vec<Settings>>> = Default::default();
        let l2 = log.clone();
        let start: StartFn = Arc::new(move |s, _| {
            l2.lock().unwrap().push(s.clone());
            Ok(Box::new(Nop) as Box<dyn Recorder>)
        });
        super::super::settings::stash_mut(|s| s.area = None);
        ui.set_record_mode(0);
        (ui, Ctx::with_engine(start, |_| Ok(false)), log)
    }

    #[test]
    fn rec_in_area_mode_without_saved_area_opens_selector_then_records() {
        let _g = test_support::pump_lock();
        let (ui, c, log) = rig();
        fake::install(Some((r"\\.\DISPLAY1".into(), 65537, RectPx { x: 100, y: 50, w: 400, h: 300 })));
        assert_eq!(super::super::record::start_from(&ui, &c, recorder::control::policy::Origin::User, None, None, None), Ok(()));
        rfake::pump_until(|| ui.get_recording());
        assert_eq!(fake::OPENED.with(|o| o.borrow().clone()), vec![Purpose::Record]);
        let s = log.lock().unwrap()[0].clone();
        assert_eq!(s.record_mode, RecordMode::Area);
        assert_eq!(s.source, CaptureSource::Area { hmonitor: 65537, crop: [100, 50, 1420, 730] });
        assert!(outline_shown(), "outline shown while recording an area");
        assert_eq!(super::super::record::stop_from(&ui, &c), Ok(()));
        rfake::pump_until(|| !ui.get_recording() && !ui.get_busy());
        assert!(!outline_shown(), "outline hidden after stop");
    }

    #[test]
    fn selector_windows_are_excluded_before_they_are_shown() {
        let mut log = Vec::new();
        assert!(bring_up_all(2, &mut |i, op| {
            log.push((i, op));
            true
        }));
        let pos = |i, o| log.iter().position(|e| *e == (i, o)).unwrap();
        for i in 0..2 {
            assert!(pos(i, Op::Create) < pos(i, Op::Exclude) && pos(i, Op::Exclude) < pos(i, Op::Show), "{log:?}");
        }
        assert!(pos(1, Op::Exclude) < pos(0, Op::Show), "no window is shown before every one is excluded");
    }

    #[test]
    fn selector_cancels_unless_every_window_is_up_and_excluded() {
        let mut shown = 0;
        assert!(!bring_up_all(2, &mut |i, op| {
            shown += (op == Op::Show) as u32;
            !(i == 1 && op == Op::Exclude)
        }));
        assert_eq!(shown, 0, "nothing shown when one window cannot be excluded");
        assert!(!bring_up_all(1, &mut |_, op| op != Op::Show));
    }

    #[test]
    #[cfg(windows)]
    fn outline_is_click_through_and_stays_a_tool_window() {
        let ex = outline_ex_style(0);
        for (f, n) in [(WS_EX_TRANSPARENT, "TRANSPARENT"), (WS_EX_LAYERED, "LAYERED"), (WS_EX_TOOLWINDOW, "TOOLWINDOW"), (WS_EX_NOACTIVATE, "NOACTIVATE"), (WS_EX_TOPMOST, "TOPMOST")] {
            assert!(ex & f.0 as isize != 0, "{n} missing");
        }
    }

    thread_local! {
        static PERSISTED: RefCell<Option<Option<AreaSel>>> = const { RefCell::new(None) };
    }
    fn persist_probe(ui: &App) -> Result<bool, String> {
        PERSISTED.with(|p| *p.borrow_mut() = Some(super::super::settings::read_settings(ui).area));
        Ok(false)
    }

    #[test]
    fn area_chosen_through_rec_is_persisted_with_the_monitor_size() {
        let _g = test_support::pump_lock();
        let (ui, _c, _log) = rig();
        let c = Ctx::with_engine(Arc::new(|_, _| Ok(Box::new(Nop) as Box<dyn Recorder>)), persist_probe);
        fake::install(Some((r"\\.\DISPLAY1".into(), 65537, RectPx { x: 100, y: 50, w: 400, h: 300 })));
        PERSISTED.with(|p| *p.borrow_mut() = None);
        assert_eq!(super::super::record::start_from(&ui, &c, recorder::control::policy::Origin::User, None, None, None), Ok(()));
        rfake::pump_until(|| ui.get_recording());
        let a = PERSISTED.with(|p| p.borrow().clone()).expect("persist ran").expect("area saved");
        assert_eq!((a.x, a.w, a.mon_w, a.mon_h), (100, 400, 1920, 1080));
    }

    #[test]
    fn selector_cancel_records_nothing() {
        let _g = test_support::pump_lock();
        let (ui, c, log) = rig();
        fake::install(None);
        assert_eq!(super::super::record::start_from(&ui, &c, recorder::control::policy::Origin::User, None, None, None), Ok(()));
        for _ in 0..20 {
            test_support::pump();
        }
        assert!(!ui.get_recording() && !ui.get_busy());
        assert!(log.lock().unwrap().is_empty());
        assert_eq!(super::super::settings::stash().area, None);
    }

    #[test]
    fn outline_hidden_when_exclusion_unavailable() {
        indicator::fake::install();
        indicator::fake::refuse_exclusion(true);
        assert!(!show_outline(RectPx { x: 0, y: 0, w: 640, h: 360 }));
        assert!(!outline_shown());
        indicator::fake::refuse_exclusion(false);
        assert!(show_outline(RectPx { x: 0, y: 0, w: 640, h: 360 }));
        assert!(outline_shown());
        hide_outline();
        assert!(!outline_shown());
    }

    #[test]
    #[cfg(windows)]
    #[ignore = "creates the real winit backend; run alone with --exact"]
    fn dpi_awareness_after_real_app_new() {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn GetThreadDpiAwarenessContext() -> isize;
            fn GetAwarenessFromDpiAwarenessContext(c: isize) -> i32;
        }
        let _ui = App::new().expect("app");
        let a = unsafe { GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext()) };
        eprintln!("DPI awareness after App::new: {a} (2 = per-monitor)");
        assert_eq!(a, 2, "DPI_AWARENESS_PER_MONITOR_AWARE");
    }
}
