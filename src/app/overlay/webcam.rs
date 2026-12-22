//! Webcam bubble (T5): the camera child feeding the overlay, the 10 s preview and the lazy camera lookup (C29).
//!
//! Privacy: the camera child exists only while a Screen/Area recording with the webcam on runs, or during the preview.
//! It lives in the kill-on-close job, is killed and waited when its layer drops (stop, failure, panic), and its frames
//! stay in memory. No dshow enumeration at startup: the first switch-on lists devices on a worker.

use super::{Layer, OverlayHost, WebcamCfg};
use crate::capture::dshow::{self, DevEntry, DevKind};
use crate::capture::pixels::{blit_mask, circle_mask, place_corner, Canvas};
use crate::capture::webcam::{FrameReader, CAMERA_UNAVAILABLE};
use crate::capture::RectPx;
use crate::control::activity::sanitize;
use crate::engine::ffmpeg::ffmpeg_program;
use crate::i18n::{tr, trf};
use crate::settings::Settings;
use std::cell::{Cell, RefCell};
use std::io::Read;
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
    let mut child = crate::capture::webcam::spawn(ffmpeg_program(), alt, px)?;
    let frames: Box<dyn Read + Send> = Box::new(child.stdout.take().ok_or("no camera pipe")?);
    let err = child.stderr.take().map(|e| Box::new(e) as Box<dyn Read + Send>);
    Ok(Cam {
        frames,
        err,
        stop: crate::capture::webcam::stop_path(child),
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

// ---- preview (UI thread) ----

pub const PREVIEW_FOR: Duration = Duration::from_secs(10);

/// Work posted to the UI thread; it gets that thread's host.
pub type Job = Box<dyn FnOnce(&dyn CamHost) + Send>;
/// Posts a `Job` from any thread; false = the UI is gone.
pub type Post = Arc<dyn Fn(Job) -> bool + Send + Sync>;

/// What the preview and the camera lookup need from the front end (UI thread).
pub trait CamHost {
    fn recording(&self) -> bool;
    /// The settings as the controls show them now.
    fn settings(&self) -> Settings;
    /// The webcam toggle.
    fn webcam_on(&self) -> bool;
    fn set_status(&self, s: String);
    /// The lookup found the camera `alt`: keep it in the settings.
    fn found_camera(&self, alt: String);
    /// The lookup found none: switch the toggle off; `present` = a camera may still exist (the listing failed).
    fn no_camera(&self, present: bool);
    /// Persists the settings after the lookup changed them.
    fn save(&self);
    /// Reports camera failures on the status line.
    fn fail(&self) -> Fail;
    fn post(&self) -> Post;
    /// Calls `expire` every 250 ms until it returns true (a second call restarts the timer).
    fn every_250ms(&self, expire: Box<dyn Fn() -> bool>);
}

thread_local! {
    static PREVIEW: RefCell<Option<(OverlayHost, Instant)>> = const { RefCell::new(None) };
}

/// Shows the bubble for 10 s on the primary monitor; a second click restarts the 10 s. Never while recording.
pub fn preview(h: &dyn CamHost) {
    if h.recording() || refused(h) {
        return;
    }
    if h.settings().webcam_device.is_none() {
        ensure_camera(h, true);
        return;
    }
    start_preview(h, Instant::now());
}

/// Device mode already records this camera: it cannot be opened twice (status note).
fn refused(h: &dyn CamHost) -> bool {
    let c = crate::capture::webcam::conflicts(&h.settings());
    if c {
        h.set_status(tr(crate::capture::webcam::CAMERA_IN_USE_AS_SOURCE).into_owned());
    }
    c
}

#[doc(hidden)]
pub fn start_preview(h: &dyn CamHost, now: Instant) {
    if h.recording() {
        return; // the recording owns the camera (a lookup may finish after REC)
    }
    let restarted = PREVIEW.with(|p| p.borrow_mut().as_mut().map(|(_, t)| *t = now).is_some());
    if !restarted {
        let s = Settings {
            webcam: true,
            clicks: false,
            text_overlay: false,
            source: crate::engine::CaptureSource::Fullscreen,
            ..h.settings()
        };
        let bounds = super::bounds_of(&s.source).unwrap_or_default();
        let Some(cfg) = super::cfg_for(&s, crate::control::policy::Origin::User, bounds, super::scale(bounds)) else { return };
        let host = super::start(cfg, h.fail());
        PREVIEW.with(|p| *p.borrow_mut() = Some((host, now)));
    }
    h.every_250ms(Box::new(|| preview_expire(Instant::now()) || PREVIEW.with(|p| p.borrow().is_none())));
}

/// Ends the preview once 10 s passed since its last start; true = it ended.
#[doc(hidden)]
pub fn preview_expire(now: Instant) -> bool {
    let due = PREVIEW.with(|p| p.borrow().as_ref().is_some_and(|(_, t)| now.duration_since(*t) >= PREVIEW_FOR));
    if due {
        stop_preview();
    }
    due
}

/// Ends the preview now (a recording starts, or the 10 s passed).
pub fn stop_preview() {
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
}

/// After a user settings change: the webcam was switched on with no camera known yet, look for one.
pub fn on_settings(h: &dyn CamHost) {
    if h.webcam_on() && !refused(h) && h.settings().webcam_device.is_none() {
        ensure_camera(h, false);
    }
}

fn ensure_camera(h: &dyn CamHost, then_preview: bool) {
    if LISTING.with(|l| l.replace(true)) {
        return;
    }
    let list = LIST.with(Cell::get);
    let post = h.post();
    let spawned = std::thread::Builder::new().name("webcam-list".into()).spawn(move || {
        let r = list(ffmpeg_program(), &EXITING);
        post(Box::new(move |h| listed(h, r, then_preview)));
    });
    if spawned.is_err() {
        LISTING.with(|l| l.set(false));
    }
}

fn listed(h: &dyn CamHost, r: Result<Vec<DevEntry>, String>, then_preview: bool) {
    LISTING.with(|l| l.set(false));
    // only names ffmpeg's dshow input accepts can be used
    let cam = r.as_ref().ok().and_then(|v| v.iter().find(|e| e.kind == DevKind::Video && crate::engine::ffmpeg_args::dshow_input(&e.alt, None).is_ok()).cloned());
    match cam {
        Some(c) => {
            h.found_camera(c.alt);
            if then_preview && !h.recording() {
                start_preview(h, Instant::now());
            }
        }
        None => {
            h.no_camera(r.is_err());
            h.set_status(r.err().map_or_else(|| tr("No camera found").into_owned(), |e| trf(CAMERA_UNAVAILABLE, &[&sanitize(&e, 120)])));
        }
    }
    h.save();
}

#[doc(hidden)]
pub mod fake {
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
    use super::fake::*;
    use super::*;

    #[test]
    fn reason_never_shows_raw_stderr() {
        let r = reason("[dshow @ 0x1] Could not find video device with name [video=@device_pnp_\\\\?\\usb#vid_046d&pid_0825] among source devices\n");
        assert!(!r.contains("usb#vid_046d") && !r.contains("device_pnp"), "{r}");
        assert_eq!(r, "Camera stopped");
        assert_eq!(reason(""), "Camera stopped");
        assert_eq!(reason("Could not run graph"), tr(crate::capture::dshow::BLOCKED));
    }

    #[test]
    fn reader_spawn_failure_kills_the_camera_and_reports() {
        let _o = crate::app::overlay::test_lock();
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
        let c = WebcamCfg { alt: "@device_pnp_cam".into(), corner: crate::settings::Corner::Br, px: 2, circle: false, mirror: false };
        let slot = CamSlot::default();
        let _l = WebcamLayer::open(&c, RectPx { x: 0, y: 0, w: 100, h: 100 }, 1.0, Arc::new(move |e| m.lock().unwrap().push(e)), &slot, &AtomicBool::new(false));
        assert_eq!(LIVE.load(SeqCst), before, "camera killed");
        assert_eq!(msgs.lock().unwrap().len(), 1, "failure reported");
        assert!(slot.lock().unwrap().is_none(), "nothing left to stop");
    }

    #[test]
    fn same_frame_counter_no_repaint() {
        let _o = crate::app::overlay::test_lock();
        use_running();
        let c = WebcamCfg { alt: "@device_pnp_cam".into(), corner: crate::settings::Corner::Br, px: 2, circle: false, mirror: false };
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

    /// A front end with nothing behind it: a known camera, nothing recorded or shown.
    #[derive(Default)]
    struct Fake {
        recording: Cell<bool>,
    }
    impl CamHost for Fake {
        fn recording(&self) -> bool {
            self.recording.get()
        }
        fn settings(&self) -> Settings {
            Settings { webcam_device: Some("@device_pnp_cam".into()), ..Settings::default() }
        }
        fn webcam_on(&self) -> bool {
            true
        }
        fn set_status(&self, _: String) {}
        fn found_camera(&self, _: String) {}
        fn no_camera(&self, _: bool) {}
        fn save(&self) {}
        fn fail(&self) -> Fail {
            Arc::new(|_| {})
        }
        fn post(&self) -> Post {
            Arc::new(|_| false)
        }
        fn every_250ms(&self, _: Box<dyn Fn() -> bool>) {}
    }

    #[test]
    fn preview_expires_after_10_s() {
        let _o = crate::app::overlay::test_lock();
        use_running();
        let h = Fake::default();
        let t0 = Instant::now();
        start_preview(&h, t0);
        assert!(!preview_expire(t0 + Duration::from_secs(9)));
        assert!(preview_expire(t0 + Duration::from_secs(10)));
        assert!(!crate::app::overlay::running(), "the preview's worker ended");
    }

    #[test]
    fn preview_never_starts_while_recording() {
        let _o = crate::app::overlay::test_lock();
        use_running();
        let h = Fake::default();
        h.recording.set(true);
        let spawns = SPAWNS.load(SeqCst);
        preview(&h);
        start_preview(&h, Instant::now());
        assert!(!crate::app::overlay::running());
        assert_eq!(SPAWNS.load(SeqCst), spawns);
    }
}
