//! The Slint selector and outline windows; the logic is `recorder::app::area_select` (re-exported here).
//! No hooks: the selector windows get the mouse and keys themselves.

pub use recorder::app::area_select::*;

#[cfg(windows)]
use super::indicator;
use crate::{App, AreaSelectWindow};
#[cfg(windows)]
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use recorder::capture::area::{Key, Monitor};
use recorder::capture::RectPx;
#[cfg(windows)]
use recorder::platform::win_overlay;
use recorder::settings::AreaSel;
use slint::ComponentHandle;
use std::cell::RefCell;
use std::rc::Rc;
#[cfg(windows)]
use windows::Win32::Foundation::HWND;

/// Startup: the selector and the outline are this crate's Slint windows (off Windows there is no outline).
pub fn install() {
    use_opener(open_real);
    #[cfg(windows)]
    use_outline(outline_win);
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

#[cfg(windows)]
struct Outline(crate::AreaOutlineWindow);
#[cfg(windows)]
impl Drop for Outline {
    fn drop(&mut self) {
        let _ = self.0.hide();
    }
}

#[cfg(windows)]
fn outline_win(r: RectPx) -> Option<(Box<dyn std::any::Any>, bool)> {
    let w = crate::AreaOutlineWindow::new().ok()?;
    // 2 px band just outside the area: the recorded pixels stay untouched
    place(w.window(), RectPx { x: r.x - 2, y: r.y - 2, w: r.w + 4, h: r.h + 4 });
    w.show().ok()?;
    let h = hwnd_of(w.window())?;
    let excluded = indicator::harden_with(h, win_overlay::outline_ex_style);
    // fully opaque layered alpha: Slint keeps painting, the window stays click-through
    win_overlay::make_opaque_layered(h.0 as isize);
    Some((Box::new(Outline(w)), excluded))
}

struct Sel {
    wins: Vec<AreaSelectWindow>,
    sel: Selection,
    done: Option<Done>,
}

/// Hides every selector window and answers once; the windows are dropped after the current callback returns.
fn finish(st: &Rc<RefCell<Sel>>, out: Picked) {
    let (wins, done) = {
        let mut s = st.borrow_mut();
        (std::mem::take(&mut s.wins), s.done.take())
    };
    for w in &wins {
        let _ = w.hide();
    }
    slint::Timer::single_shot(std::time::Duration::ZERO, move || drop(wins));
    if let Some(d) = done {
        d(out);
    }
}

fn open_real(_purpose: Purpose, done: Done) {
    let st = Rc::new(RefCell::new(Sel { wins: Vec::new(), sel: Selection::new(Vec::new()), done: Some(done) }));
    let mut up: Vec<Monitor> = Vec::new();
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
        st.borrow_mut().wins.push(w);
        up.push(m);
    }
    st.borrow_mut().sel = Selection::new(up);
    let ok = {
        let s = st.borrow();
        let n = s.wins.len();
        n > 0 && bring_up_all(n, &mut |i, op| real_op(&s.wins[i], op))
    };
    if !ok {
        finish(&st, None); // no monitor, a window missing or not excludable: never record a dimmed screen
    }
}

#[cfg(windows)]
fn real_op(w: &AreaSelectWindow, op: Op) -> bool {
    match op {
        Op::Create => {
            // Slint creates the native window on the first show: hide it again before anything is painted
            let Some(h) = w.show().ok().and_then(|_| hwnd_of(w.window())) else { return false };
            win_overlay::hide(h.0 as isize);
            win_overlay::add_ex_style(h.0 as isize, |ex| ex | windows::Win32::UI::WindowsAndMessaging::WS_EX_TOOLWINDOW.0 as isize);
            true
        }
        Op::Exclude => hwnd_of(w.window()).is_some_and(|h| win_overlay::exclude_from_capture(h.0 as isize)),
        Op::Show => w.show().is_ok(),
    }
}

/// Off Windows no selector window can be left out of the recording, so none is ever shown (the caller cancels).
#[cfg(not(windows))]
fn real_op(_w: &AreaSelectWindow, _op: Op) -> bool {
    false
}

fn drag(st: &Rc<RefCell<Sel>>, i: usize, a: (f32, f32), b: (f32, f32)) {
    let mut s = st.borrow_mut();
    let Some(scale) = s.wins.get(i).map(|w| w.window().scale_factor()) else { return };
    s.sel.drag(i, a, b, scale);
    show_sel(&s);
}

fn show_sel(s: &Sel) {
    for (i, w) in s.wins.iter().enumerate() {
        let local = s.sel.local(i, w.window().scale_factor());
        w.set_has_sel(local.is_some());
        if let Some([x, y, width, height]) = local {
            w.set_sel_x(x);
            w.set_sel_y(y);
            w.set_sel_w(width);
            w.set_sel_h(height);
            w.set_size_label(s.sel.label(i).unwrap_or_default().into());
        }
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
    let out = {
        let mut s = st.borrow_mut();
        let out = s.sel.key(i, k, shift);
        show_sel(&s);
        out
    };
    if let Some(v) = out {
        finish(st, v);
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



    thread_local! {
        static PERSISTED: RefCell<Option<Option<AreaSel>>> = const { RefCell::new(None) };
    }
    fn persist_probe(h: &dyn super::super::record::Host) -> Result<bool, String> {
        PERSISTED.with(|p| *p.borrow_mut() = Some(h.settings().area));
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
