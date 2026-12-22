//! Screenshot and region screenshot, shared by the front ends. The blit, encode, write and clipboard payload run on a
//! worker; only the clipboard call and the status run on the UI thread.

use crate::app::record::Host;
use crate::app::settings::effective_dir;
use crate::capture::area::Monitor;
use crate::capture::screenshot::{self as shot, Target};
use crate::capture::RectPx;
use crate::i18n::{tr, trf};
use crate::settings::{ensure_output_dir, AreaSel, RecordMode};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// The machine facts a shot needs; tests replace them.
#[derive(Clone, Copy)]
pub struct ShotSys {
    pub grab: fn(RectPx) -> Result<Vec<u8>, String>,
    pub settle: fn(Duration),
    /// Take whole-screen shots through the desktop portal (Linux only).
    pub portal: bool,
}

/// Work for the UI thread that needs the screenshot side of the front end.
pub type ShotJob = Box<dyn FnOnce(&dyn ShotHost) + Send>;
/// Queues a `ShotJob` on the UI thread; false: the UI is gone.
pub type ShotPost = Arc<dyn Fn(ShotJob) -> bool + Send + Sync>;

/// What a screenshot asks of the front end. Every method is called on the UI thread.
pub trait ShotHost: Host {
    /// The output folder as the user set it (blank: the default one is used).
    fn out_dir(&self) -> PathBuf;
    fn screenshot_copy(&self) -> bool;
    fn monitors(&self) -> Vec<Monitor> {
        crate::capture::area::monitors()
    }
    /// The saved area in desktop pixels, if its monitor is still there.
    fn saved_area(&self, _a: &AreaSel) -> Option<RectPx> {
        None
    }
    /// The chosen window of Window mode.
    fn chosen_window(&self, _exe: &str) -> Option<u64> {
        None
    }
    /// Lets the user pick a region; `done` gets it in desktop pixels, None on cancel.
    fn select_region(&self, done: Box<dyn FnOnce(Option<RectPx>) + Send>) {
        self.set_status(tr("Screenshot failed").into_owned());
        done(None);
    }
    fn put_on_clipboard(&self, payload: &[u8]) -> Result<(), String>;
    fn shot_post(&self) -> ShotPost;
}

/// Where the cursor is, in virtual-screen pixels. Off Windows no portable global cursor query exists (Wayland has
/// none): a point outside every monitor, so the first monitor is used.
#[cfg(windows)]
fn cursor_pos() -> windows::Win32::Foundation::POINT {
    let mut p = windows::Win32::Foundation::POINT::default();
    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) };
    p
}

#[cfg(not(windows))]
fn cursor_pos() -> Pt {
    Pt { x: i32::MIN, y: i32::MIN }
}

#[cfg(not(windows))]
struct Pt {
    x: i32,
    y: i32,
}

/// The monitor under the cursor, else the first one.
fn cursor_monitor(mons: &[Monitor]) -> Option<RectPx> {
    let p = cursor_pos();
    let hit = mons.iter().find(|m| p.x >= m.rect.x && p.x < m.rect.x + m.rect.w && p.y >= m.rect.y && p.y < m.rect.y + m.rect.h);
    hit.or(mons.first()).map(|m| m.rect)
}

/// The window's visible frame (no invisible DWM borders) and whether it is minimised. Off Windows a window handle is
/// not a `u64` the app can query: nothing is known.
#[cfg(not(windows))]
fn window_frame(_hwnd: u64) -> (Option<RectPx>, bool) {
    (None, false)
}

#[cfg(windows)]
fn window_frame(hwnd: u64) -> (Option<RectPx>, bool) {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsIconic};
    let h = HWND(hwnd as *mut _);
    let mut r = RECT::default();
    // SAFETY: `r` is a valid RECT of the size DWM is told.
    let dwm = unsafe { DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, std::mem::size_of::<RECT>() as u32) }.is_ok();
    if !dwm && unsafe { GetWindowRect(h, &mut r) }.is_err() {
        return (None, false);
    }
    let rect = (r.right > r.left && r.bottom > r.top).then_some(RectPx { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top });
    (rect, unsafe { IsIconic(h) }.as_bool())
}

/// Ctrl+F12, the camera button (`region` false) and Ctrl+Shift+F12 / Shift+click (`region` true). UI thread.
pub fn take(h: &dyn ShotHost, region: bool, sys: ShotSys) {
    if region {
        return pick_region(h, sys);
    }
    let s = h.settings();
    #[cfg(target_os = "linux")]
    if sys.portal {
        return take_portal(h);
    }
    let mons = h.monitors();
    let Some(mon) = cursor_monitor(&mons) else { return h.set_status(tr("No display found").into_owned()) };
    let area = s.area.as_ref().and_then(|a| h.saved_area(a));
    let mut fallback = false;
    let window = (s.record_mode == RecordMode::Window).then(|| s.window_exe.as_deref().and_then(|e| h.chosen_window(e))).flatten().map(|w| {
        let (rect, iconic) = window_frame(w);
        let rects: Vec<RectPx> = mons.iter().map(|m| m.rect).collect();
        let (r, fb) = shot::window_target(iconic, rect, &rects, mon);
        fallback = fb;
        r
    });
    match shot::target_for(s.record_mode, mon, area, window) {
        Target::Rect(r) => start(h, r, false, fallback, sys),
        Target::OpenSelector => pick_region(h, sys),
    }
}

/// Linux: the desktop portal takes the whole-screen shot; it is filed in the output folder under the usual name.
#[cfg(target_os = "linux")]
fn take_portal(h: &dyn ShotHost) {
    let dir = effective_dir(h.out_dir());
    let post = h.shot_post();
    let ok = crate::videos_state::run_off_thread(
        "screenshot",
        move || {
            ensure_output_dir(&dir)?;
            shot::take_via_portal(&mut crate::platform::linux::portal::AshpdClient::new(), &dir, SystemTime::now())
        },
        move |res| {
            let _ = post(Box::new(move |h| match res {
                Err(e) => h.set_status(e),
                Ok(p) => {
                    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    h.set_status(trf("Screenshot saved {0}", &[&name]));
                    h.refresh_videos(None);
                }
            }));
        },
    );
    if !ok {
        h.set_status(tr("Screenshot failed").into_owned());
    }
}

/// A second request while the selector is open does nothing.
static SELECTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// One compose tick: the selector windows are hidden before `done` runs, the desktop needs a frame to repaint.
#[doc(hidden)]
pub const SETTLE: std::time::Duration = std::time::Duration::from_millis(50);

/// The selector (capture-excluded, hidden before `done` runs) picks the rect; the worker waits one compose tick
/// before the blit. Cancel does nothing.
fn pick_region(h: &dyn ShotHost, sys: ShotSys) {
    use std::sync::atomic::Ordering::SeqCst;
    if SELECTING.swap(true, SeqCst) {
        return;
    }
    let post = h.shot_post();
    h.select_region(Box::new(move |sel| {
        SELECTING.store(false, SeqCst);
        let Some(r) = sel else { return };
        let _ = post(Box::new(move |h| start(h, r, true, false, sys)));
    }));
}

struct Shot {
    path: PathBuf,
    dib: Option<Vec<u8>>,
    black: bool,
    fallback: bool,
}

fn work(r: RectPx, dir: PathBuf, copy: bool, wait: bool, fallback: bool, sys: ShotSys) -> Result<Shot, String> {
    if wait {
        (sys.settle)(SETTLE);
    }
    let mut px = (sys.grab)(r)?;
    let black = crate::meeting::win::mean_luma_bgra(&px).is_some_and(|l| l < 2.0);
    // the clipboard payload is built from the BGRA first; encode_png then swizzles the same buffer in place
    let dib = copy.then(|| crate::platform::clipboard::image_payload(r.w as u32, r.h as u32, &px));
    let png = shot::encode_png(r.w as u32, r.h as u32, &mut px);
    drop(px);
    if png.is_empty() {
        return Err(tr("Screenshot failed").into_owned()); // tr
    }
    ensure_output_dir(&dir)?;
    let path = shot::write_new(&dir, &shot::shot_name(SystemTime::now()), &png)?;
    Ok(Shot { path, dib, black, fallback })
}

fn start(h: &dyn ShotHost, r: RectPx, wait: bool, fallback: bool, sys: ShotSys) {
    let dir = effective_dir(h.out_dir());
    let copy = h.screenshot_copy();
    let post = h.shot_post();
    let ok = crate::videos_state::run_off_thread("screenshot", move || work(r, dir, copy, wait, fallback, sys), move |res| {
        let _ = post(Box::new(move |h| match res {
            Err(e) => h.set_status(e),
            Ok(s) => {
                let copied = s.dib.is_some_and(|d| h.put_on_clipboard(&d).is_ok());
                let name = s.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let mut msg = if copied { trf("Screenshot saved {0} (copied)", &[&name]) } else { trf("Screenshot saved {0}", &[&name]) };
                if s.black {
                    msg = format!("{msg} · {}", tr(shot::SHOT_BLACK));
                }
                if s.fallback {
                    msg = format!("{msg} · {}", tr(shot::WINDOW_FALLBACK));
                }
                h.set_status(msg);
                h.refresh_videos(None);
            }
        }));
    });
    if !ok {
        h.set_status(tr("Screenshot failed").into_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::record::host_tests::Mem;
    use std::cell::{Cell, RefCell};
    use std::sync::Mutex;
    use std::time::Instant;

    static JOBS: Mutex<Vec<ShotJob>> = Mutex::new(Vec::new());

    /// Runs posted shot jobs on this thread until `done` (5 s cap).
    fn pump(h: &Mem, done: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < end, "timed out pumping");
            let jobs = std::mem::take(&mut *JOBS.lock().unwrap());
            jobs.into_iter().for_each(|j| j(h));
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    thread_local! {
        static HELD: RefCell<Vec<Box<dyn FnOnce(Option<RectPx>) + Send>>> = const { RefCell::new(Vec::new()) };
        static OPENS: Cell<u32> = const { Cell::new(0) };
    }

    impl ShotHost for Mem {
        fn out_dir(&self) -> PathBuf {
            self.settings().output_dir
        }
        fn screenshot_copy(&self) -> bool {
            false
        }
        fn monitors(&self) -> Vec<Monitor> {
            vec![Monitor { name: "one".into(), rect: RectPx { x: 0, y: 0, w: 64, h: 32 }, handle: 1 }]
        }
        fn select_region(&self, done: Box<dyn FnOnce(Option<RectPx>) + Send>) {
            OPENS.with(|o| o.set(o.get() + 1));
            HELD.with(|h| h.borrow_mut().push(done));
        }
        fn put_on_clipboard(&self, _: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn shot_post(&self) -> ShotPost {
            Arc::new(|job| {
                JOBS.lock().unwrap().push(job);
                true
            })
        }
    }

    fn black(r: RectPx) -> Result<Vec<u8>, String> {
        Ok(vec![0; r.w as usize * r.h as usize * 4])
    }

    fn sys() -> ShotSys {
        ShotSys { grab: black, settle: |_| {}, portal: false }
    }

    #[test]
    fn a_black_shot_says_so_and_only_one_selector_opens() {
        let h = Mem::new();
        take(&h, false, sys());
        pump(&h, || h.st.borrow().status.starts_with("Screenshot saved "));
        assert!(h.st.borrow().status.contains(shot::SHOT_BLACK), "{}", h.st.borrow().status);
        take(&h, true, sys());
        take(&h, true, sys());
        assert_eq!(OPENS.with(Cell::get), 1, "a second request while the selector is open does nothing");
        let done = HELD.with(|d| d.borrow_mut().pop()).unwrap();
        done(None); // cancelled: the guard is released
        take(&h, true, sys());
        assert_eq!(OPENS.with(Cell::get), 2);
        HELD.with(|d| d.borrow_mut().pop()).unwrap()(None);
    }
}
