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

/// The monitor under the cursor, else the first one.
fn cursor_monitor() -> Option<RectPx> {
    let mons = area_select::monitors();
    let mut p = windows::Win32::Foundation::POINT::default();
    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) };
    let hit = mons.iter().find(|m| p.x >= m.rect.x && p.x < m.rect.x + m.rect.w && p.y >= m.rect.y && p.y < m.rect.y + m.rect.h);
    hit.or(mons.first()).map(|m| m.rect)
}

fn window_rect(hwnd: u64) -> Option<RectPx> {
    use windows::Win32::Foundation::{HWND, RECT};
    let mut r = RECT::default();
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(HWND(hwnd as *mut _), &mut r) }.ok()?;
    (r.right > r.left && r.bottom > r.top).then_some(RectPx { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top })
}

/// Ctrl+F12, the camera button (`region` false) and Ctrl+Shift+F12 / Shift+click (`region` true). UI thread.
pub fn take(ui: &App, region: bool) {
    if region {
        return pick_region(ui);
    }
    let s = super::settings::read_settings(ui);
    let Some(mon) = cursor_monitor() else { return set_status(ui, tr("No display found").as_ref()) };
    let area = s.area.as_ref().and_then(area_select::saved_rect).map(|(_, _, r)| r);
    let window = (s.record_mode == RecordMode::Window).then(|| s.window_exe.as_deref().and_then(super::window_pick::current)).flatten().and_then(window_rect);
    match shot::target_for(s.record_mode, mon, area, window) {
        Target::Rect(r) => start(ui, r),
        Target::OpenSelector => pick_region(ui),
    }
}

/// The selector (capture-excluded, closed before `done` runs) picks the rect; cancel does nothing.
fn pick_region(ui: &App) {
    let weak = ui.as_weak();
    area_select::open(
        Purpose::Shot,
        Box::new(move |sel| {
            let Some((name, _, r)) = sel else { return };
            let Some(m) = area_select::monitors().into_iter().find(|m| m.name == name) else { return };
            let r = RectPx { x: m.rect.x + r.x, y: m.rect.y + r.y, w: r.w, h: r.h };
            let _ = weak.upgrade_in_event_loop(move |ui| start(&ui, r));
        }),
    );
}

struct Shot {
    path: PathBuf,
    dib: Option<Vec<u8>>,
    black: bool,
}

fn work(r: RectPx, dir: PathBuf, copy: bool) -> Result<Shot, String> {
    let bgra = grab(r)?;
    let black = recorder::meeting::win::mean_luma_bgra(&bgra).is_some_and(|l| l < 2.0);
    let png = shot::encode_png(r.w as u32, r.h as u32, &bgra);
    if png.is_empty() {
        return Err(tr("Screenshot failed").into_owned()); // tr
    }
    ensure_output_dir(&dir)?;
    let path = shot::write_new(&dir, &shot::shot_name(SystemTime::now()), &png)?;
    let dib = copy.then(|| super::clipboard::dib_bytes(r.w as u32, r.h as u32, &bgra));
    Ok(Shot { path, dib, black })
}

fn start(ui: &App, r: RectPx) {
    let dir = super::settings::effective_dir(PathBuf::from(ui.get_out_dir().as_str()));
    let copy = ui.get_screenshot_copy();
    let weak = ui.as_weak();
    let ok = recorder::videos_state::run_off_thread("screenshot", move || work(r, dir, copy), move |res| {
        let _ = weak.upgrade_in_event_loop(move |ui| match res {
            Err(e) => set_status(&ui, e),
            Ok(s) => {
                let copied = s.dib.is_some_and(|d| super::videos::put_on_clipboard(&ui, &d).is_ok());
                let name = s.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let mut msg = if copied { trf("Screenshot saved {0} (copied)", &[&name]) } else { trf("Screenshot saved {0}", &[&name]) };
                if s.black {
                    msg = format!("{msg} · {}", tr(shot::SHOT_BLACK));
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

    fn rig(tag: &str, grab: fn(RectPx) -> Result<Vec<u8>, String>) -> (App, PathBuf) {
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
        let (ui, dir) = rig("btn", fake_grab);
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
        let (ui, dir) = rig("copy", fake_grab);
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
        let (ui, dir) = rig("tab", black_grab);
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

    #[test]
    fn capture_never_on_ui_thread() {
        let _g = pump_lock();
        let (ui, dir) = rig("thread", |r| {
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
