//! Webcam bubble (T5): the camera child feeding the overlay, the 10 s preview and the lazy camera lookup (C29).
//!
//! Privacy: the camera child exists only while a Screen/Area recording with the webcam on runs, or during the preview.
//! It lives in the kill-on-close job, is killed and waited when its layer drops (stop, failure, panic), and its frames
//! stay in memory. No dshow enumeration at startup: the first switch-on lists devices on a worker.

use super::{Layer, OverlayHost, WebcamCfg};
use crate::App;
use slint::ComponentHandle;
use recorder::capture::dshow::{self, DevEntry, DevKind};
use recorder::capture::pixels::{blit_mask, circle_mask, place_corner, Canvas};
use recorder::capture::webcam::{FrameReader, CAMERA_UNAVAILABLE};
use recorder::capture::RectPx;
use recorder::control::activity::sanitize;
use recorder::engine::ffmpeg::ffmpeg_program;
use recorder::i18n::{tr, trf};
use std::cell::{Cell, RefCell};
use std::io::Read;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Reports a camera failure (any thread); the recording goes on without the bubble.
pub type Fail = Arc<dyn Fn(String) + Send + Sync>;

/// A running camera: its frame stream, its stderr, and how to kill and reap it.
pub struct Cam {
    pub frames: Box<dyn Read + Send>,
    pub err: Option<Box<dyn Read + Send>>,
    pub stop: Box<dyn FnMut() + Send>,
}

/// The running camera's kill+wait, shared by its layer and the overlay host; whoever runs first takes it.
pub type CamSlot = Arc<Mutex<Option<Box<dyn FnMut() + Send>>>>;

/// Kills and reaps the camera in `slot`, if any (idempotent).
pub fn kill(slot: &CamSlot) {
    let stop = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(mut stop) = stop {
        stop();
    }
}

type Spawn = fn(&str, u32) -> Result<Cam, String>;

/// The camera spawner; tests swap in a fake (held under the overlay test lock).
static SPAWN: Mutex<Spawn> = Mutex::new(real_spawn);

fn real_spawn(alt: &str, px: u32) -> Result<Cam, String> {
    let mut child = recorder::capture::webcam::spawn(ffmpeg_program(), alt, px)?;
    let frames: Box<dyn Read + Send> = Box::new(child.stdout.take().ok_or("no camera pipe")?);
    let err = child.stderr.take().map(|e| Box::new(e) as Box<dyn Read + Send>);
    Ok(Cam {
        frames,
        err,
        stop: recorder::capture::webcam::stop_path(child),
    })
}

/// Tests: the reader thread "cannot start".
#[cfg(test)]
static NO_READER: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
fn reader_blocked() -> bool {
    NO_READER.load(SeqCst)
}
#[cfg(not(test))]
fn reader_blocked() -> bool {
    false
}

const CAMERA_STOPPED: &str = "Camera stopped"; // tr

/// Short user text for a camera child that ended: the known dshow cause, else one fixed text.
/// Raw stderr is never shown: it carries device names and paths.
fn reason(stderr: &str) -> String {
    tr(dshow::map_error(stderr).unwrap_or(CAMERA_STOPPED)).into_owned()
}

pub(crate) struct WebcamLayer {
    cam: CamSlot,
    killed: Arc<AtomicBool>,
    /// (frame counter, frame); 0 = no frame yet
    latest: Arc<Mutex<(u64, Vec<u8>)>>,
    /// counter of the frame last painted
    shown: u64,
    px: u32,
    mask: Option<Vec<u8>>,
    mirror: bool,
    at: (i32, i32),
}

impl WebcamLayer {
    /// Starts the camera; a failure is reported through `fail` and leaves a layer that draws nothing.
    /// `slot` receives the camera's stop; `halt` set = the host is already stopping, the camera is killed at once.
    pub fn open(c: &WebcamCfg, bounds: RectPx, scale: f32, fail: Fail, slot: &CamSlot, halt: &AtomicBool) -> WebcamLayer {
        let px = c.px.max(2);
        let killed = Arc::new(AtomicBool::new(false));
        let latest = Arc::new(Mutex::new((0, Vec::new())));
        let spawn = *SPAWN.lock().unwrap_or_else(|e| e.into_inner());
        match spawn(&c.alt, px) {
            Ok(mut cam) => {
                let frames = std::mem::replace(&mut cam.frames, Box::new(std::io::empty()));
                let err = cam.err.take();
                let (k, l) = (killed.clone(), latest.clone());
                let fail2 = fail.clone();
                let reader = if reader_blocked() {
                    Err(std::io::Error::other("reader thread blocked"))
                } else {
                    std::thread::Builder::new().name("webcam".into()).spawn(move || {
                    // drain stderr (ffmpeg would block on a full pipe), keep its tail for the failure text
                    let tail = err.map(|mut e| {
                        std::thread::spawn(move || {
                            let (mut buf, mut chunk) = (Vec::new(), [0u8; 4096]);
                            while let Ok(n @ 1..) = e.read(&mut chunk) {
                                buf.extend_from_slice(&chunk[..n]);
                                if buf.len() > 8192 {
                                    buf.drain(..buf.len() - 4096);
                                }
                            }
                            String::from_utf8_lossy(&buf).into_owned()
                        })
                    });
                    let mut r = FrameReader::new(frames, px);
                    let mut buf = Vec::new();
                    // two buffers swapped per frame: no allocation per frame
                    while let Ok(true) = r.read_into(&mut buf) {
                        let mut g = l.lock().unwrap_or_else(|e| e.into_inner());
                        g.0 += 1;
                        std::mem::swap(&mut g.1, &mut buf);
                    }
                    let text = tail.and_then(|t| t.join().ok()).unwrap_or_default();
                    if !k.load(SeqCst) {
                        fail(reason(&text));
                    }
                    })
                };
                if let Err(e) = reader {
                    (cam.stop)(); // no reader: never leave the camera on unseen
                    fail2(sanitize(&e.to_string(), 120));
                    return WebcamLayer::idle(c, bounds, scale, slot, killed, latest, px);
                }
                let (k, mut stop) = (killed.clone(), cam.stop);
                let mut g = slot.lock().unwrap_or_else(|e| e.into_inner());
                *g = Some(Box::new(move || {
                    k.store(true, SeqCst);
                    stop();
                }));
                drop(g);
                if halt.load(SeqCst) {
                    kill(slot); // the host stopped while the camera was starting
                }
            }
            Err(e) => fail(sanitize(&e, 120)),
        };
        WebcamLayer::idle(c, bounds, scale, slot, killed, latest, px)
    }

    fn idle(c: &WebcamCfg, bounds: RectPx, scale: f32, slot: &CamSlot, killed: Arc<AtomicBool>, latest: Arc<Mutex<(u64, Vec<u8>)>>, px: u32) -> WebcamLayer {
        let margin = (24.0 * scale.max(0.5)) as u32;
        WebcamLayer {
            cam: slot.clone(),
            killed,
            latest,
            shown: 0,
            px,
            mask: c.circle.then(|| circle_mask(px)),
            mirror: c.mirror,
            at: place_corner(c.corner, bounds, px, px, margin),
        }
    }
}

impl Layer for WebcamLayer {
    fn redraw(&self, _now_ms: u64) -> bool {
        self.latest.lock().unwrap_or_else(|e| e.into_inner()).0 != self.shown
    }
    fn tick(&mut self, _now_ms: u64) -> Option<(Canvas, i32, i32)> {
        let g = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        if g.0 == 0 {
            return None;
        }
        self.shown = g.0;
        let mut c = Canvas::new(self.px, self.px);
        blit_mask(&mut c, &g.1, self.px, self.px, self.mask.as_deref(), 0, 0, self.mirror);
        Some((c, self.at.0, self.at.1))
    }
}

impl Drop for WebcamLayer {
    fn drop(&mut self) {
        self.killed.store(true, SeqCst);
        kill(&self.cam);
    }
}

/// Status-line reporter for camera failures, posted to the UI thread.
pub fn fail_to_status(ui: &App) -> Fail {
    let w = ui.as_weak();
    Arc::new(move |e: String| {
        let _ = w.upgrade_in_event_loop(move |ui| super::super::set_status(&ui, trf(CAMERA_UNAVAILABLE, &[&e])));
    })
}

// ---- preview (UI thread) ----

pub const PREVIEW_FOR: Duration = Duration::from_secs(10);

thread_local! {
    static PREVIEW: RefCell<Option<(OverlayHost, Instant)>> = const { RefCell::new(None) };
    static TIMER: slint::Timer = slint::Timer::default();
}

/// Shows the bubble for 10 s on the primary monitor; a second click restarts the 10 s. Never while recording.
pub fn preview(ui: &App) {
    if ui.get_recording() || refused(ui) {
        return;
    }
    if super::super::settings::stash().webcam_device.is_none() {
        ensure_camera(ui, true);
        return;
    }
    start_preview(ui, Instant::now());
}

/// Device mode already records this camera: it cannot be opened twice (status note).
fn refused(ui: &App) -> bool {
    let c = recorder::capture::webcam::conflicts(&super::super::settings::read_settings(ui));
    if c {
        super::super::set_status(ui, tr(recorder::capture::webcam::CAMERA_IN_USE_AS_SOURCE).into_owned());
    }
    c
}

fn start_preview(ui: &App, now: Instant) {
    if ui.get_recording() {
        return; // the recording owns the camera (a lookup may finish after REC)
    }
    let restarted = PREVIEW.with(|p| p.borrow_mut().as_mut().map(|(_, t)| *t = now).is_some());
    if !restarted {
        let s = recorder::settings::Settings {
            webcam: true,
            clicks: false,
            text_overlay: false,
            source: recorder::engine::CaptureSource::Fullscreen,
            ..super::super::settings::read_settings(ui)
        };
        let bounds = super::bounds_of(&s.source).unwrap_or_default();
        let Some(cfg) = super::cfg_for(&s, recorder::control::policy::Origin::User, bounds, super::scale(bounds)) else { return };
        let host = super::start(cfg, fail_to_status(ui));
        PREVIEW.with(|p| *p.borrow_mut() = Some((host, now)));
    }
    TIMER.with(|t| t.start(slint::TimerMode::Repeated, Duration::from_millis(250), || {
        preview_expire(Instant::now());
    }));
}

/// Ends the preview once 10 s passed since its last start; true = it ended.
fn preview_expire(now: Instant) -> bool {
    let due = PREVIEW.with(|p| p.borrow().as_ref().is_some_and(|(_, t)| now.duration_since(*t) >= PREVIEW_FOR));
    if due {
        stop_preview();
    }
    due
}

/// Ends the preview now (a recording starts, or the 10 s passed).
pub fn stop_preview() {
    TIMER.with(|t| t.stop());
    if let Some((h, _)) = PREVIEW.with(|p| p.borrow_mut().take()) {
        h.stop();
    }
}

// ---- camera lookup (C29) ----

/// Set once at app exit: a running camera lookup kills its ffmpeg at once.
pub static EXITING: AtomicBool = AtomicBool::new(false);

type List = fn(&str, &AtomicBool) -> Result<Vec<DevEntry>, String>;

thread_local! {
    static LIST: Cell<List> = const { Cell::new(dshow::list_devices) };
    static LISTING: Cell<bool> = const { Cell::new(false) };
    static SAVED: RefCell<Option<Rc<dyn Fn(&App)>>> = RefCell::new(None);
}

/// `saved` persists the settings after the lookup changed them. Nothing is spawned here.
pub fn wire(ui: &App, saved: impl Fn(&App) + 'static) {
    SAVED.with(|s| *s.borrow_mut() = Some(Rc::new(saved)));
    let w = ui.as_weak();
    ui.on_webcam_preview(move || {
        if let Some(ui) = w.upgrade() {
            preview(&ui);
        }
    });
}

/// After a user settings change: the webcam was switched on with no camera known yet, look for one.
pub fn on_settings(ui: &App) {
    if ui.get_webcam() && !refused(ui) && super::super::settings::stash().webcam_device.is_none() {
        ensure_camera(ui, false);
    }
}

fn ensure_camera(ui: &App, then_preview: bool) {
    if LISTING.with(|l| l.replace(true)) {
        return;
    }
    let list = LIST.with(Cell::get);
    let w = ui.as_weak();
    let spawned = std::thread::Builder::new().name("webcam-list".into()).spawn(move || {
        let r = list(ffmpeg_program(), &EXITING);
        let _ = w.upgrade_in_event_loop(move |ui| listed(&ui, r, then_preview));
    });
    if spawned.is_err() {
        LISTING.with(|l| l.set(false));
    }
}

fn listed(ui: &App, r: Result<Vec<DevEntry>, String>, then_preview: bool) {
    LISTING.with(|l| l.set(false));
    // only names ffmpeg's dshow input accepts can be used
    let cam = r.as_ref().ok().and_then(|v| v.iter().find(|e| e.kind == DevKind::Video && recorder::engine::ffmpeg_args::dshow_input(&e.alt, None).is_ok()).cloned());
    match cam {
        Some(c) => {
            super::super::settings::stash_mut(|s| s.webcam_device = Some(c.alt));
            ui.set_camera_present(true);
            if then_preview && !ui.get_recording() {
                start_preview(ui, Instant::now());
            }
        }
        None => {
            ui.set_webcam(false);
            ui.set_camera_present(r.is_err());
            super::super::set_status(ui, r.err().map_or_else(|| tr("No camera found").into_owned(), |e| trf(CAMERA_UNAVAILABLE, &[&sanitize(&e, 120)])));
        }
    }
    if let Some(f) = SAVED.with(|s| s.borrow().clone()) {
        f(ui);
    }
}

#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;

    /// Camera children alive right now.
    pub static LIVE: AtomicUsize = AtomicUsize::new(0);
    pub static SPAWNS: AtomicUsize = AtomicUsize::new(0);

    struct Blocking(mpsc::Receiver<()>);
    impl Read for Blocking {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            let _ = self.0.recv(); // blocks until stop drops the sender
            Ok(0)
        }
    }

    fn running(_: &str, _: u32) -> Result<Cam, String> {
        SPAWNS.fetch_add(1, SeqCst);
        LIVE.fetch_add(1, SeqCst);
        let (tx, rx) = mpsc::channel::<()>();
        let mut tx = Some(tx);
        Ok(Cam {
            frames: Box::new(Blocking(rx)),
            err: None,
            stop: Box::new(move || {
                if tx.take().is_some() {
                    LIVE.fetch_sub(1, SeqCst);
                }
            }),
        })
    }

    fn exits(_: &str, _: u32) -> Result<Cam, String> {
        SPAWNS.fetch_add(1, SeqCst);
        Ok(Cam { frames: Box::new(std::io::empty()), err: Some(Box::new(std::io::Cursor::new(b"Could not run graph\n".to_vec()))), stop: Box::new(|| {}) })
    }

    pub fn use_running() {
        *SPAWN.lock().unwrap() = running;
    }
    pub fn use_exiting() {
        *SPAWN.lock().unwrap() = exits;
    }

    pub static LISTS: AtomicUsize = AtomicUsize::new(0);
    pub fn list_none(_: &str, _: &AtomicBool) -> Result<Vec<DevEntry>, String> {
        LISTS.fetch_add(1, SeqCst);
        Ok(vec![DevEntry { name: "Mic".into(), alt: "@mic".into(), kind: DevKind::Audio }])
    }
    pub fn list_cam(_: &str, _: &AtomicBool) -> Result<Vec<DevEntry>, String> {
        LISTS.fetch_add(1, SeqCst);
        Ok(vec![DevEntry { name: "Cam".into(), alt: "@device_pnp_cam".into(), kind: DevKind::Video }])
    }
    pub static LIST_RUNNING: AtomicBool = AtomicBool::new(false);
    /// Runs until its kill flag is set (at most 10 s).
    pub fn list_waits_for_cancel(_: &str, kill: &AtomicBool) -> Result<Vec<DevEntry>, String> {
        LIST_RUNNING.store(true, SeqCst);
        let end = Instant::now() + Duration::from_secs(10);
        while !kill.load(SeqCst) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
        LIST_RUNNING.store(false, SeqCst);
        Err("cancelled".into())
    }
    pub fn set_list(f: List) {
        LIST.with(|l| l.set(f));
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::record::{fake as rec, start_from, stop_from};
    use super::super::super::settings::{read_settings, stash_mut};
    use super::super::super::{session_hooks, test_support};
    use super::fake::*;
    use super::*;
    use recorder::control::policy::Origin;
    use recorder::engine::CaptureSource;
    use recorder::settings::Settings;

    fn wait(mut done: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < end, "timed out");
            test_support::pump();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn cam(src: CaptureSource) -> Settings {
        Settings { webcam: true, webcam_device: Some("@device_pnp_cam".into()), source: src, ..Settings::default() }
    }

    #[test]
    fn camera_child_only_while_recording_or_preview() {
        let _o = test_support::overlay_lock();
        let _g = test_support::pump_lock();
        use_running();
        let (ui, _, _) = rec::app();
        assert_eq!(LIVE.load(SeqCst), 0, "idle");
        session_hooks::started(&ui, &cam(CaptureSource::Fullscreen), Origin::User);
        wait(|| LIVE.load(SeqCst) == 1);
        session_hooks::stopped(&ui);
        assert_eq!(LIVE.load(SeqCst), 0, "after stop");
        session_hooks::started(&ui, &cam(CaptureSource::Area { hmonitor: 0, crop: [0; 4] }), Origin::User);
        wait(|| LIVE.load(SeqCst) == 1);
        session_hooks::stopped(&ui);
        assert_eq!(LIVE.load(SeqCst), 0);
        let before = SPAWNS.load(SeqCst);
        for (s, o) in [
            (cam(CaptureSource::Window { hwnd: 1 }), Origin::User),
            (cam(CaptureSource::Device { video: "@v".into(), audio: None, fmt: None }), Origin::User),
            (cam(CaptureSource::Fullscreen), Origin::Agent),
            (cam(CaptureSource::Fullscreen), Origin::Meeting),
            (cam(CaptureSource::Fullscreen), Origin::Game),
            (Settings { webcam: false, ..cam(CaptureSource::Fullscreen) }, Origin::User),
        ] {
            session_hooks::started(&ui, &s, o);
            std::thread::sleep(Duration::from_millis(50));
            assert_eq!(LIVE.load(SeqCst), 0, "{:?} {o:?}", s.source);
            session_hooks::stopped(&ui);
        }
        assert_eq!(SPAWNS.load(SeqCst), before, "never spawned");
        // preview: 10 s, ends by itself; a recording start ends it too
        stash_mut(|s| s.webcam_device = Some("@device_pnp_cam".into()));
        assert!(!ui.get_webcam(), "the preview does not need the toggle (spec F6: its own button)");
        preview(&ui);
        wait(|| LIVE.load(SeqCst) == 1);
        session_hooks::started(&ui, &Settings::default(), Origin::User);
        assert_eq!(LIVE.load(SeqCst), 0, "recording start ends the preview");
        session_hooks::stopped(&ui);
        stash_mut(|s| *s = Settings::default());
    }

    /// Privacy: no camera while paused; it comes back on resume and goes at the final stop.
    #[test]
    fn pause_stops_the_camera_and_resume_restarts_it() {
        let _o = test_support::overlay_lock();
        let _g = test_support::pump_lock();
        use_running();
        let (ui, _, _) = rec::app();
        session_hooks::started(&ui, &cam(CaptureSource::Fullscreen), Origin::User);
        wait(|| LIVE.load(SeqCst) == 1);
        session_hooks::paused();
        assert_eq!(LIVE.load(SeqCst), 0, "camera off while paused");
        session_hooks::resumed(&ui);
        wait(|| LIVE.load(SeqCst) == 1);
        session_hooks::paused();
        session_hooks::stopped(&ui);
        assert_eq!(LIVE.load(SeqCst), 0);
        session_hooks::resumed(&ui); // after the stop: nothing to restart
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(LIVE.load(SeqCst), 0, "no camera after the final stop");
    }

    #[test]
    fn preview_child_killed_after_10_s() {
        let _o = test_support::overlay_lock();
        let _g = test_support::pump_lock();
        use_running();
        let (ui, _, _) = rec::app();
        stash_mut(|s| s.webcam_device = Some("@device_pnp_cam".into()));
        let t0 = Instant::now();
        start_preview(&ui, t0);
        wait(|| LIVE.load(SeqCst) == 1);
        assert!(!preview_expire(t0 + Duration::from_secs(9)));
        let spawns = SPAWNS.load(SeqCst);
        start_preview(&ui, t0 + Duration::from_secs(9)); // second click restarts the 10 s
        assert_eq!(SPAWNS.load(SeqCst), spawns, "the second click spawns no new child");
        assert!(!preview_expire(t0 + Duration::from_secs(18)), "restarted");
        assert_eq!(LIVE.load(SeqCst), 1);
        assert!(preview_expire(t0 + Duration::from_secs(19)));
        assert_eq!(LIVE.load(SeqCst), 0, "killed after 10 s");
        ui.set_recording(true);
        preview(&ui);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(LIVE.load(SeqCst), 0, "no preview while recording");
        stash_mut(|s| *s = Settings::default());
    }

    #[test]
    fn camera_failure_keeps_recording() {
        let _o = test_support::overlay_lock();
        let _g = test_support::pump_lock();
        use_exiting();
        let (ui, ctx, _) = rec::app();
        ui.set_webcam(true);
        stash_mut(|s| s.webcam_device = Some("@device_pnp_cam".into()));
        start_from(&ui, &ctx, Origin::User, None, None, None).unwrap();
        wait(|| ui.get_status().starts_with("Camera unavailable:"));
        assert!(ui.get_recording(), "the screen recording goes on");
        assert!(ui.get_status().contains(recorder::capture::dshow::BLOCKED), "known dshow cause: {}", ui.get_status());
        stop_from(&ui, &ctx).unwrap();
        wait(|| !ui.get_recording() && !ui.get_busy());
        use_running();
        stash_mut(|s| *s = Settings::default());
    }

    #[test]
    fn no_dshow_spawn_at_startup() {
        let _l = test_support::lang_lock();
        let _g = test_support::pump_lock();
        set_list(list_cam);
        let lists = LISTS.load(SeqCst);
        let (ui, _, _) = rec::app();
        let dir = std::env::temp_dir().join(format!("recorder-rs-webcam-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        Settings { webcam: true, ..Settings::default() }.save(&path).unwrap();
        super::super::super::settings::load_from(&ui, &path);
        super::super::super::settings::wire_at(&ui, None, path.clone());
        assert!(ui.get_webcam());
        std::thread::sleep(Duration::from_millis(50));
        test_support::pump();
        assert_eq!(LISTS.load(SeqCst), lists, "no listing at startup");
        // the user's switch-on looks for a camera, once
        ui.set_webcam(false);
        ui.invoke_settings_changed();
        ui.set_webcam(true);
        ui.invoke_settings_changed();
        wait(|| read_settings(&ui).webcam_device.is_some());
        assert_eq!(LISTS.load(SeqCst), lists + 1);
        assert_eq!(Settings::load_with_report(&path).0.webcam_device.as_deref(), Some("@device_pnp_cam"), "saved");
        stash_mut(|s| *s = Settings::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lookup_finishing_after_rec_starts_no_preview() {
        let _o = test_support::overlay_lock();
        let _g = test_support::pump_lock();
        use_running();
        set_list(list_cam);
        let (ui, _, _) = rec::app();
        stash_mut(|s| *s = Settings::default());
        let spawns = SPAWNS.load(SeqCst);
        preview(&ui); // no camera known: lookup on a worker, preview on its result
        ui.set_recording(true); // REC pressed before the result reaches the UI thread
        wait(|| read_settings(&ui).webcam_device.is_some());
        std::thread::sleep(Duration::from_millis(50));
        test_support::pump();
        assert_eq!(SPAWNS.load(SeqCst), spawns, "no camera child while recording");
        assert_eq!(LIVE.load(SeqCst), 0);
        start_preview(&ui, Instant::now()); // the guard sits in start_preview too
        assert_eq!(SPAWNS.load(SeqCst), spawns);
        stop_preview();
        stash_mut(|s| *s = Settings::default());
    }

    #[test]
    fn reason_never_shows_raw_stderr() {
        let r = reason("[dshow @ 0x1] Could not find video device with name [video=@device_pnp_\\\\?\\usb#vid_046d&pid_0825] among source devices\n");
        assert!(!r.contains("usb#vid_046d") && !r.contains("device_pnp"), "{r}");
        assert_eq!(r, "Camera stopped");
        assert_eq!(reason(""), "Camera stopped");
        assert_eq!(reason("Could not run graph"), tr(recorder::capture::dshow::BLOCKED));
    }

    #[test]
    fn preview_refused_when_device_mode_uses_the_camera() {
        let _o = test_support::overlay_lock();
        let _g = test_support::pump_lock();
        use_running();
        let (ui, _, _) = rec::app();
        stash_mut(|s| {
            s.webcam_device = Some("@device_pnp_cam".into());
            s.device_video = Some("@device_pnp_cam".into());
        });
        ui.set_record_mode(3); // Device
        let spawns = SPAWNS.load(SeqCst);
        preview(&ui);
        assert_eq!(ui.get_status(), recorder::capture::webcam::CAMERA_IN_USE_AS_SOURCE);
        assert_eq!(SPAWNS.load(SeqCst), spawns, "not opened twice");
        ui.set_status("".into());
        ui.set_webcam(true);
        on_settings(&ui); // the toggle path tells too
        assert_eq!(ui.get_status(), recorder::capture::webcam::CAMERA_IN_USE_AS_SOURCE);
        stash_mut(|s| *s = Settings::default());
    }

    #[test]
    fn reader_spawn_failure_kills_the_camera_and_reports() {
        let _o = test_support::overlay_lock();
        use_running();
        let before = LIVE.load(SeqCst);
        let msgs = Arc::new(Mutex::new(Vec::<String>::new()));
        let m = msgs.clone();
        struct Unblock; // a panicking assert below must not leave the flag set for other tests
        impl Drop for Unblock {
            fn drop(&mut self) {
                NO_READER.store(false, SeqCst);
            }
        }
        let _u = Unblock;
        NO_READER.store(true, SeqCst);
        let c = WebcamCfg { alt: "@device_pnp_cam".into(), corner: recorder::settings::Corner::Br, px: 2, circle: false, mirror: false };
        let slot = CamSlot::default();
        let _l = WebcamLayer::open(&c, RectPx { x: 0, y: 0, w: 100, h: 100 }, 1.0, Arc::new(move |e| m.lock().unwrap().push(e)), &slot, &AtomicBool::new(false));
        assert_eq!(LIVE.load(SeqCst), before, "camera killed");
        assert_eq!(msgs.lock().unwrap().len(), 1, "failure reported");
        assert!(slot.lock().unwrap().is_none(), "nothing left to stop");
    }

    #[test]
    fn same_frame_counter_no_repaint() {
        let _o = test_support::overlay_lock();
        use_running();
        let c = WebcamCfg { alt: "@device_pnp_cam".into(), corner: recorder::settings::Corner::Br, px: 2, circle: false, mirror: false };
        let slot = CamSlot::default();
        let mut l = WebcamLayer::open(&c, RectPx { x: 0, y: 0, w: 100, h: 100 }, 1.0, Arc::new(|_| {}), &slot, &AtomicBool::new(false));
        assert!(!l.redraw(0), "no frame yet");
        *l.latest.lock().unwrap() = (1, vec![7; 16]);
        assert!(l.redraw(0));
        assert!(l.tick(0).is_some());
        assert!(!l.redraw(0), "same frame counter: no repaint");
        l.latest.lock().unwrap().0 = 2;
        assert!(l.redraw(0), "new frame");
    }

    #[test]
    fn app_exit_cancels_the_lookup() {
        let _g = test_support::pump_lock();
        set_list(list_waits_for_cancel);
        let (ui, _, _) = rec::app();
        stash_mut(|s| *s = Settings::default());
        ui.set_webcam(true);
        on_settings(&ui);
        wait(|| LIST_RUNNING.load(SeqCst));
        session_hooks::exit();
        wait(|| !LIST_RUNNING.load(SeqCst));
    }

    #[test]
    fn no_camera_found_reverts_toggle() {
        let _g = test_support::pump_lock();
        set_list(list_none);
        let (ui, _, _) = rec::app();
        let saves = Rc::new(Cell::new(0));
        let n = saves.clone();
        wire(&ui, move |_| n.set(n.get() + 1));
        stash_mut(|s| *s = Settings::default());
        ui.set_webcam(true);
        on_settings(&ui);
        wait(|| !ui.get_webcam());
        assert!(!ui.get_camera_present());
        assert_eq!(ui.get_status(), "No camera found");
        assert_eq!(saves.get(), 1, "the reverted toggle is saved");
    }
}
