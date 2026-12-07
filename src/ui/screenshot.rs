//! Screenshot and region screenshot glue (T11). The blit, encode, write and clipboard payload run on a worker; only
//! the clipboard call and the status run on the UI thread.

use crate::App;
use recorder::capture::screenshot::{self as shot, Target};
use recorder::capture::RectPx;
use recorder::i18n::{tr, trf};
use recorder::settings::{ensure_output_dir, RecordMode};
use slint::ComponentHandle;
use std::path::PathBuf;
use std::time::SystemTime;

use super::area_select::{self, Purpose};
use super::set_status;

#[cfg(test)]
pub(super) static GRAB: std::sync::Mutex<Option<fn(RectPx) -> Result<Vec<u8>, String>>> = std::sync::Mutex::new(None);

fn grab(r: RectPx) -> Result<Vec<u8>, String> {
    #[cfg(test)]
    if let Some(f) = *GRAB.lock().unwrap_or_else(|e| e.into_inner()) {
        return f(r);
    }
    shot::capture_rect(r)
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
fn cursor_monitor() -> Option<RectPx> {
    let mons = area_select::monitors();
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
pub fn take(ui: &App, region: bool) {
    if region {
        // Wayland has no region grab: the control is off and says why (`Capability::RegionScreenshot`). The offscreen
        // tests drive the selector with fakes on every OS, so they skip this check.
        #[cfg(not(test))]
        if let Some(why) = shot::region_blocked() {
            return set_status(ui, tr(why).as_ref());
        }
        return pick_region(ui);
    }
    let s = super::settings::read_settings(ui);
    // tests keep the rect pipeline and its `GRAB` seam: they must never reach the real portal
    #[cfg(all(target_os = "linux", not(test)))]
    if true {
        return take_portal(ui);
    }
    let Some(mon) = cursor_monitor() else { return set_status(ui, tr("No display found").as_ref()) };
    let area = s.area.as_ref().and_then(area_select::saved_rect).map(|(_, _, r)| r);
    let mut fallback = false;
    let window = (s.record_mode == RecordMode::Window).then(|| s.window_exe.as_deref().and_then(super::window_pick::current)).flatten().map(|h| {
        let (rect, iconic) = window_frame(h);
        let mons: Vec<RectPx> = area_select::monitors().iter().map(|m| m.rect).collect();
        let (r, fb) = shot::window_target(iconic, rect, &mons, mon);
        fallback = fb;
        r
    });
    match shot::target_for(s.record_mode, mon, area, window) {
        Target::Rect(r) => start(ui, r, false, fallback),
        Target::OpenSelector => pick_region(ui),
    }
}

/// Linux: the desktop portal takes the whole-screen shot; it is filed in the output folder under the usual name.
#[cfg(all(target_os = "linux", not(test)))]
fn take_portal(ui: &App) {
    let dir = super::settings::effective_dir(PathBuf::from(ui.get_out_dir().as_str()));
    let weak = ui.as_weak();
    let ok = recorder::videos_state::run_off_thread(
        "screenshot",
        move || {
            ensure_output_dir(&dir)?;
            shot::take_via_portal(&mut recorder::platform::linux::portal::AshpdClient::new(), &dir, SystemTime::now())
        },
        move |res| {
            let _ = weak.upgrade_in_event_loop(move |ui| match res {
                Err(e) => set_status(&ui, e),
                Ok(p) => {
                    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    set_status(&ui, trf("Screenshot saved {0}", &[&name]));
                    super::videos::refresh_videos(&ui, None);
                }
            });
        },
    );
    if !ok {
        set_status(ui, tr("Screenshot failed").as_ref());
    }
}

/// A second request while the selector is open does nothing.
static SELECTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// One compose tick: the selector windows are hidden before `done` runs, the desktop needs a frame to repaint.
const SETTLE: std::time::Duration = std::time::Duration::from_millis(50);

#[cfg(test)]
pub(super) static SLEEP: std::sync::Mutex<Option<fn(std::time::Duration)>> = std::sync::Mutex::new(None);

fn settle() {
    #[cfg(test)]
    if let Some(f) = *SLEEP.lock().unwrap_or_else(|e| e.into_inner()) {
        return f(SETTLE);
    }
    std::thread::sleep(SETTLE);
}

/// The selector (capture-excluded, hidden before `done` runs) picks the rect; the worker waits one compose tick
/// before the blit. Cancel does nothing.
fn pick_region(ui: &App) {
    use std::sync::atomic::Ordering::SeqCst;
    if SELECTING.swap(true, SeqCst) {
        return;
    }
    let weak = ui.as_weak();
    area_select::open(
        Purpose::Shot,
        Box::new(move |sel| {
            SELECTING.store(false, SeqCst);
            let Some((name, _, r)) = sel else { return };
            let Some(m) = area_select::monitors().into_iter().find(|m| m.name == name) else { return };
            let r = RectPx { x: m.rect.x + r.x, y: m.rect.y + r.y, w: r.w, h: r.h };
            let _ = weak.upgrade_in_event_loop(move |ui| start(&ui, r, true, false));
        }),
    );
}

struct Shot {
    path: PathBuf,
    dib: Option<Vec<u8>>,
    black: bool,
    fallback: bool,
}

fn work(r: RectPx, dir: PathBuf, copy: bool, wait: bool, fallback: bool) -> Result<Shot, String> {
    if wait {
        settle();
    }
    let mut px = grab(r)?;
    let black = recorder::meeting::win::mean_luma_bgra(&px).is_some_and(|l| l < 2.0);
    // the clipboard payload is built from the BGRA first; encode_png then swizzles the same buffer in place
    let dib = copy.then(|| recorder::platform::clipboard::image_payload(r.w as u32, r.h as u32, &px));
    let png = shot::encode_png(r.w as u32, r.h as u32, &mut px);
    drop(px);
    if png.is_empty() {
        return Err(tr("Screenshot failed").into_owned()); // tr
    }
    ensure_output_dir(&dir)?;
    let path = shot::write_new(&dir, &shot::shot_name(SystemTime::now()), &png)?;
    Ok(Shot { path, dib, black, fallback })
}

fn start(ui: &App, r: RectPx, wait: bool, fallback: bool) {
    let dir = super::settings::effective_dir(PathBuf::from(ui.get_out_dir().as_str()));
    let copy = ui.get_screenshot_copy();
    let weak = ui.as_weak();
    let ok = recorder::videos_state::run_off_thread("screenshot", move || work(r, dir, copy, wait, fallback), move |res| {
        let _ = weak.upgrade_in_event_loop(move |ui| match res {
            Err(e) => set_status(&ui, e),
            Ok(s) => {
                let copied = s.dib.is_some_and(|d| super::videos::put_on_clipboard(&ui, &d).is_ok());
                let name = s.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let mut msg = if copied { trf("Screenshot saved {0} (copied)", &[&name]) } else { trf("Screenshot saved {0}", &[&name]) };
                if s.black {
                    msg = format!("{msg} · {}", tr(shot::SHOT_BLACK));
                }
                if s.fallback {
                    msg = format!("{msg} · {}", tr(shot::WINDOW_FALLBACK));
                }
                set_status(&ui, msg);
                super::videos::refresh_videos(&ui, None);
            }
        });
    });
    if !ok {
        set_status(ui, tr("Screenshot failed").as_ref());
    }
}

/// Connects the camera button; Shift+click takes a region.
pub fn wire(ui: &App) {
    let weak = ui.as_weak();
    ui.on_take_screenshot(move |region| {
        if let Some(ui) = weak.upgrade() {
            take(&ui, region || super::hotkey::shift_down());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{install_platform, pump, pump_lock};
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::time::{Duration, Instant};

    static OFF_UI: AtomicBool = AtomicBool::new(false);
    static RECTS: std::sync::Mutex<Vec<RectPx>> = std::sync::Mutex::new(Vec::new());
    static UI_THREAD: std::sync::Mutex<Option<std::thread::ThreadId>> = std::sync::Mutex::new(None);

    fn fake_grab(r: RectPx) -> Result<Vec<u8>, String> {
        RECTS.lock().unwrap().push(r);
        Ok(vec![90; r.w as usize * r.h as usize * 4])
    }
    fn black_grab(r: RectPx) -> Result<Vec<u8>, String> {
        Ok(vec![0; r.w as usize * r.h as usize * 4])
    }

    fn rig(_held: &std::sync::MutexGuard<'static, ()>, tag: &str, grab: fn(RectPx) -> Result<Vec<u8>, String>) -> (App, PathBuf) {
        install_platform();
        area_select::fake::install(None);
        *GRAB.lock().unwrap() = Some(grab);
        RECTS.lock().unwrap().clear();
        let dir = std::env::temp_dir().join(format!("recorder-test-{}-shot-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ui = App::new().unwrap();
        ui.set_out_dir(dir.to_string_lossy().as_ref().into());
        wire(&ui);
        (ui, dir)
    }

    fn wait(what: &str, f: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !f() {
            assert!(Instant::now() < end, "timeout: {what}");
            pump();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn clip_len() -> usize {
        super::super::videos::CLIP.with(|c| c.borrow().len())
    }

    #[test]
    fn screenshot_button_and_region_click() {
        let _g = pump_lock();
        let (ui, dir) = rig(&_g, "btn", fake_grab);
        ui.invoke_take_screenshot(false);
        wait("button shot", || ui.get_status().starts_with("Screenshot saved"));
        assert_eq!(*RECTS.lock().unwrap(), vec![RectPx { x: 0, y: 0, w: 1920, h: 1080 }], "monitor rect");
        assert!(area_select::fake::OPENED.with(|o| o.borrow().is_empty()), "no selector for a plain shot");
        // region: the selector opens with Purpose::Shot; its monitor-relative rect is moved to desktop px
        RECTS.lock().unwrap().clear();
        area_select::fake::install(Some((r"\\.\DISPLAY1".into(), 65537, RectPx { x: 10, y: 20, w: 200, h: 100 })));
        *GRAB.lock().unwrap() = Some(fake_grab);
        ui.invoke_take_screenshot(true);
        wait("region shot", || RECTS.lock().unwrap().len() == 1);
        assert_eq!(area_select::fake::OPENED.with(|o| o.borrow().clone()), vec![Purpose::Shot]);
        assert_eq!(RECTS.lock().unwrap()[0], RectPx { x: 10, y: 20, w: 200, h: 100 });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn copy_switch_controls_clipboard() {
        let _g = pump_lock();
        let (ui, dir) = rig(&_g, "copy", fake_grab);
        let before = clip_len();
        ui.set_screenshot_copy(false);
        ui.invoke_take_screenshot(false);
        wait("saved", || ui.get_status().starts_with("Screenshot saved"));
        assert_eq!((clip_len(), ui.get_status().ends_with("(copied)")), (before, false));
        ui.set_status("".into());
        ui.set_screenshot_copy(true);
        ui.invoke_take_screenshot(false);
        wait("copied", || ui.get_status().ends_with("(copied)"));
        assert_eq!(clip_len(), before + 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn shot_lands_in_images_tab() {
        let _g = pump_lock();
        let (ui, dir) = rig(&_g, "tab", black_grab);
        super::super::visible::wire(&ui);
        super::super::videos::wire(&ui);
        ui.set_home_tab(2);
        slint::platform::update_timers_and_animations();
        ui.invoke_take_screenshot(false);
        wait("saved", || ui.get_status().starts_with("Screenshot saved"));
        assert!(ui.get_status().contains(shot::SHOT_BLACK), "{}", ui.get_status());
        let files: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert!(files.len() == 1 && files[0].starts_with("shot_") && files[0].ends_with(".png"), "{files:?}");
        wait("listed", || {
            use slint::Model;
            ui.get_videos().row_count() == 1
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    static EVENTS: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    thread_local! {
        static PENDING: std::cell::RefCell<Option<area_select::Done>> = const { std::cell::RefCell::new(None) };
        static OPENS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    fn ev(e: &'static str) {
        EVENTS.lock().unwrap().push(e);
    }
    fn logging_grab(r: RectPx) -> Result<Vec<u8>, String> {
        ev("grab");
        fake_grab(r)
    }
    fn hiding_opener(_p: Purpose, done: area_select::Done) {
        ev("hide");
        done(Some((r"\\.\DISPLAY1".into(), 65537, RectPx { x: 1, y: 2, w: 30, h: 20 })));
    }
    fn holding_opener(_p: Purpose, done: area_select::Done) {
        OPENS.with(|o| o.set(o.get() + 1));
        PENDING.with(|p| *p.borrow_mut() = Some(done));
    }

    #[test]
    fn region_hides_selector_and_waits_a_tick_before_the_blit() {
        let _g = pump_lock();
        let (ui, dir) = rig(&_g, "order", logging_grab);
        EVENTS.lock().unwrap().clear();
        *SLEEP.lock().unwrap() = Some(|d| {
            assert_eq!(d, SETTLE);
            ev("tick");
        });
        area_select::use_opener(hiding_opener);
        ui.invoke_take_screenshot(true);
        wait("grabbed", || EVENTS.lock().unwrap().contains(&"grab"));
        *SLEEP.lock().unwrap() = None;
        assert_eq!(*EVENTS.lock().unwrap(), ["hide", "tick", "grab"]);
        wait("saved", || ui.get_status().starts_with("Screenshot saved"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn second_region_request_while_selector_is_open_is_ignored() {
        let _g = pump_lock();
        let (ui, dir) = rig(&_g, "reent", fake_grab);
        OPENS.with(|o| o.set(0));
        area_select::use_opener(holding_opener);
        ui.invoke_take_screenshot(true);
        ui.invoke_take_screenshot(true);
        assert_eq!(OPENS.with(|o| o.get()), 1);
        PENDING.with(|p| p.borrow_mut().take()).unwrap()(None); // cancelled: the guard is released
        ui.invoke_take_screenshot(true);
        assert_eq!(OPENS.with(|o| o.get()), 2);
        PENDING.with(|p| p.borrow_mut().take()).unwrap()(None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn shift_click_takes_a_region_through_the_key_seam() {
        let _g = pump_lock();
        let (ui, dir) = rig(&_g, "shift", fake_grab);
        super::super::hotkey::use_keys(Some(|vk| vk == recorder::platform::hotkey::VK_SHIFT));
        ui.invoke_take_screenshot(false);
        super::super::hotkey::use_keys(None);
        assert_eq!(area_select::fake::OPENED.with(|o| o.borrow().clone()), vec![Purpose::Shot]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn capture_never_on_ui_thread() {
        let _g = pump_lock();
        let (ui, dir) = rig(&_g, "thread", |r| {
            OFF_UI.store(*UI_THREAD.lock().unwrap() != Some(std::thread::current().id()), SeqCst);
            fake_grab(r)
        });
        *UI_THREAD.lock().unwrap() = Some(std::thread::current().id());
        ui.invoke_take_screenshot(false);
        wait("saved", || ui.get_status().starts_with("Screenshot saved"));
        assert!(OFF_UI.load(SeqCst));
        let _ = std::fs::remove_dir_all(dir);
    }
}
