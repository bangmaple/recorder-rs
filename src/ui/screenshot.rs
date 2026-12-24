//! Screenshot and region screenshot glue (T11). The blit, encode, write and clipboard payload run on a worker; only
//! the clipboard call and the status run on the UI thread.

use crate::App;
use recorder::app::screenshot::{ShotHost, ShotPost, ShotSys};
use recorder::capture::area::Monitor;
use recorder::capture::screenshot as shot;
use recorder::capture::RectPx;
#[cfg(not(test))]
use recorder::i18n::tr;
use recorder::settings::AreaSel;
use slint::ComponentHandle;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::area_select::{self, Purpose};
#[cfg(not(test))]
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

#[cfg(test)]
pub(super) static SLEEP: std::sync::Mutex<Option<fn(Duration)>> = std::sync::Mutex::new(None);

fn settle(d: Duration) {
    #[cfg(test)]
    if let Some(f) = *SLEEP.lock().unwrap_or_else(|e| e.into_inner()) {
        return f(d);
    }
    std::thread::sleep(d);
}

impl ShotHost for App {
    fn out_dir(&self) -> PathBuf {
        PathBuf::from(self.get_out_dir().as_str())
    }
    fn screenshot_copy(&self) -> bool {
        self.get_screenshot_copy()
    }
    fn monitors(&self) -> Vec<Monitor> {
        area_select::monitors()
    }
    fn saved_area(&self, a: &AreaSel) -> Option<RectPx> {
        area_select::saved_rect(a).map(|(_, _, r)| r)
    }
    fn chosen_window(&self, exe: &str) -> Option<u64> {
        super::window_pick::current(exe)
    }
    fn select_region(&self, done: Box<dyn FnOnce(Option<RectPx>) + Send>) {
        area_select::open(
            Purpose::Shot,
            Box::new(move |sel| {
                // monitor-relative to desktop pixels
                done(sel.and_then(|(name, _, r)| {
                    let m = area_select::monitors().into_iter().find(|m| m.name == name)?;
                    Some(RectPx { x: m.rect.x + r.x, y: m.rect.y + r.y, w: r.w, h: r.h })
                }))
            }),
        );
    }
    fn put_on_clipboard(&self, payload: &[u8]) -> Result<(), String> {
        super::videos::put_on_clipboard(self, payload)
    }
    fn shot_post(&self) -> ShotPost {
        let weak = Mutex::new(self.as_weak());
        Arc::new(move |job| {
            let weak = weak.lock().unwrap_or_else(|e| e.into_inner());
            weak.upgrade_in_event_loop(move |ui| job(&ui)).is_ok()
        })
    }
}

/// Ctrl+F12, the camera button (`region` false) and Ctrl+Shift+F12 / Shift+click (`region` true). UI thread.
pub fn take(ui: &App, region: bool) {
    // Wayland has no region grab: the control is off and says why (`Capability::RegionScreenshot`). The offscreen
    // tests drive the selector with fakes on every OS, so they skip this check.
    #[cfg(not(test))]
    if region {
        if let Some(why) = shot::region_blocked() {
            return set_status(ui, tr(why).as_ref());
        }
    }
    // tests keep the rect pipeline and its `GRAB` seam: they must never reach the real portal
    let sys = ShotSys { grab, settle, portal: cfg!(all(target_os = "linux", not(test))), desktop: recorder::app::screenshot::desktop };
    recorder::app::screenshot::take(ui, region, sys);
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
    use recorder::app::screenshot::SETTLE;
    use std::path::PathBuf;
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
