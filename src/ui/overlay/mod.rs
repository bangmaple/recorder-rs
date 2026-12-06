//! Click-through topmost overlay host for clicks, text and webcam (T3). One worker thread, only while a Screen/Area
//! recording runs with an overlay on. The windows are NOT excluded from capture: the recording must show them.

mod click;
pub mod webcam;
mod text;

use recorder::capture::pixels::Canvas;
use recorder::capture::RectPx;
use recorder::control::policy::Origin;
use recorder::engine::CaptureSource;
use recorder::settings::{Corner, Settings, WebcamShape};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub struct OverlayCfg {
    pub clicks: bool,
    pub highlight: bool,
    pub text: Option<(String, Corner, bool)>,
    pub webcam: Option<WebcamCfg>,
    pub bounds: RectPx,
    pub scale: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WebcamCfg {
    pub alt: String,
    pub corner: Corner,
    pub px: u32,
    pub circle: bool,
    pub mirror: bool,
}

/// What the overlays of a recording are; None when nothing is drawn (Window/Device/Audio/Game, or all off).
pub fn cfg_for(s: &Settings, origin: Origin, bounds: RectPx, scale: f32) -> Option<OverlayCfg> {
    if origin == Origin::Game || !matches!(s.source, CaptureSource::Fullscreen | CaptureSource::Area { .. }) {
        return None;
    }
    let text = (s.text_overlay && !s.overlay_text.trim().is_empty()).then(|| (s.overlay_text.clone(), s.overlay_corner, s.overlay_clock));
    let cam_ok = s.webcam && !matches!(origin, Origin::Agent | Origin::Meeting);
    let webcam = s.webcam_device.clone().filter(|_| cam_ok).map(|alt| WebcamCfg {
        alt,
        corner: s.webcam_corner,
        px: cap_px(recorder::capture::webcam::bubble_px(s.webcam_size, scale), bounds),
        circle: s.webcam_shape == WebcamShape::Circle,
        mirror: s.webcam_mirror,
    });
    (s.clicks || text.is_some() || webcam.is_some()).then_some(OverlayCfg { clicks: s.clicks, highlight: s.click_highlight, text, webcam, bounds, scale })
}

/// The bubble never covers more than a third of the shorter side of the captured bounds (unknown bounds: uncapped).
fn cap_px(px: u32, b: RectPx) -> u32 {
    let cap = (b.w.min(b.h).max(0) as u32 / 3) & !1;
    if cap >= 2 { px.min(cap) } else { px }
}

/// One overlay picture source; `tick` returns the canvas and its screen position, None = hidden.
pub(crate) trait Layer: Send {
    fn tick(&mut self, now_ms: u64) -> Option<(Canvas, i32, i32)>;
    /// False = the picture is the same as last tick: no repaint.
    fn redraw(&self, _now_ms: u64) -> bool {
        true
    }
}

/// Where layer pictures go: real layered windows, or nothing in tests.
trait Sink {
    fn show(&mut self, slot: usize, c: &Canvas, x: i32, y: i32);
    fn hide(&mut self, slot: usize);
}

static LIVE: AtomicUsize = AtomicUsize::new(0);

/// Tests: holds the worker inside its loop (a stuck worker).
#[cfg(test)]
static STALL: AtomicBool = AtomicBool::new(false);

/// An overlay worker is running (tests).
#[cfg(test)]
pub fn running() -> bool {
    LIVE.load(SeqCst) > 0
}

/// Counts a worker as running until dropped, even when it panics.
struct Live(&'static AtomicUsize);

impl Drop for Live {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}

pub struct OverlayHost {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    /// kills the camera child from the caller's thread, so a stuck worker cannot keep the camera on
    cam: webcam::CamSlot,
}

#[cfg(all(not(test), windows))]
fn mouse() -> Box<dyn recorder::capture::clicks::MouseSource + Send> {
    Box::new(click::WinMouse)
}

#[cfg(all(not(test), windows))]
fn sink() -> Box<dyn Sink> {
    Box::new(win::Windows::default())
}

/// Off Windows the overlay capabilities are disabled (`caps`), so the host is never started; these keep the type
/// complete: a mouse that never reports a button and a sink that draws nothing.
#[cfg(all(not(test), not(windows)))]
fn mouse() -> Box<dyn recorder::capture::clicks::MouseSource + Send> {
    Box::new(click::NoMouse)
}

#[cfg(all(not(test), not(windows)))]
fn sink() -> Box<dyn Sink> {
    Box::new(NullSink)
}

#[cfg(all(not(test), not(windows)))]
struct NullSink;

#[cfg(all(not(test), not(windows)))]
impl Sink for NullSink {
    fn show(&mut self, _: usize, _: &Canvas, _: i32, _: i32) {}
    fn hide(&mut self, _: usize) {}
}

/// `fail` reports a camera failure; the overlay (and the recording) go on without the bubble.
pub fn start(cfg: OverlayCfg, fail: webcam::Fail) -> OverlayHost {
    start_with(cfg, mouse(), fail)
}

/// The worker loop: ticks the layers that changed, then sleeps (16 ms while drawing or polling clicks, else 100 ms).
fn run(layers: &mut [Box<dyn Layer>], out: &mut dyn Sink, flag: &AtomicBool, clicks: bool) {
    let t0 = Instant::now();
    while !flag.load(SeqCst) {
        #[cfg(test)]
        while STALL.load(SeqCst) {
            std::thread::sleep(Duration::from_millis(2));
        }
        let now = t0.elapsed().as_millis() as u64;
        let mut drawn = false;
        for (i, l) in layers.iter_mut().enumerate() {
            if !l.redraw(now) {
                continue;
            }
            match l.tick(now) {
                Some((c, x, y)) => {
                    out.show(i, &c, x, y);
                    drawn = true;
                }
                None => out.hide(i),
            }
        }
        // clicks are polled at 16 ms even when nothing shows, or a short press would be missed
        std::thread::sleep(Duration::from_millis(if drawn || clicks { 16 } else { 100 }));
    }
}

fn start_with(cfg: OverlayCfg, mouse: Box<dyn recorder::capture::clicks::MouseSource + Send>, fail: webcam::Fail) -> OverlayHost {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let cam = webcam::CamSlot::default();
    let slot = cam.clone();
    LIVE.fetch_add(1, SeqCst);
    let live = Live(&LIVE); // dropped on panic or when the spawn fails
    let spawned = std::thread::Builder::new().name("overlay".into()).spawn(move || {
        let _live = live;
        let mut layers: Vec<Box<dyn Layer>> = Vec::new();
        if cfg.clicks {
            layers.push(Box::new(click::ClickLayer::new(mouse, cfg.highlight, cfg.bounds, cfg.scale)));
        }
        if let Some((t, corner, clock)) = &cfg.text {
            layers.push(Box::new(text::TextLayer::new(t.clone(), *corner, *clock, cfg.bounds, cfg.scale)));
        }
        // the camera child is killed and reaped when `layers` drops at the end of this thread
        if let Some(w) = &cfg.webcam {
            layers.push(Box::new(webcam::WebcamLayer::open(w, cfg.bounds, cfg.scale, fail, &slot, &flag)));
        }
        run(&mut layers, &mut *sink(), &flag, cfg.clicks);
    });
    let thread = match spawned {
        Ok(t) => Some(t),
        Err(e) => {
            eprintln!("overlay: cannot start its thread: {e}");
            None
        }
    };
    OverlayHost { stop, thread, cam }
}

impl Drop for OverlayHost {
    /// A host dropped without `stop` (a leaked test, a panic) still ends its worker.
    fn drop(&mut self) {
        self.halt(Duration::from_millis(500));
    }
}

impl OverlayHost {
    /// Stops the worker and waits for it (its windows are destroyed on its own thread). False = the worker was detached.
    pub fn stop(mut self) -> bool {
        self.halt(Duration::from_millis(500))
    }

    /// Stops the worker and kills the camera (idempotent; also what Drop runs). `stop()` then `Drop` is safe because
    /// `webcam::kill` empties the slot (the second call finds nothing) and `thread.take()` is then None.
    fn halt(&mut self, wait: Duration) -> bool {
        self.stop.store(true, SeqCst);
        webcam::kill(&self.cam); // before the bounded join: the camera LED never outlives stop
        if let Some(t) = self.thread.take() {
            // never block the UI thread unbounded: a stuck worker is detached (it exits on its own once it sees the flag)
            let end = Instant::now() + wait;
            while !t.is_finished() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(5));
            }
            if t.is_finished() {
                let _ = t.join();
                return true;
            }
            return false;
        }
        true
    }
}

/// Physical bounds of a capture source: the primary monitor for Fullscreen, the cropped monitor for Area.
#[cfg(windows)]
pub fn bounds_of(src: &CaptureSource) -> Option<RectPx> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, HMONITOR, MONITORINFO, MONITOR_DEFAULTTOPRIMARY};
    let (mon, crop) = match src {
        CaptureSource::Fullscreen => (unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) }, [0; 4]),
        CaptureSource::Area { hmonitor, crop } => (HMONITOR(*hmonitor as usize as *mut _), *crop),
        _ => return None,
    };
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !unsafe { GetMonitorInfoW(mon, &mut mi) }.as_bool() {
        return None;
    }
    let r = mi.rcMonitor;
    Some(crop_rect((r.left, r.top, r.right, r.bottom), crop))
}

/// Off Windows no overlay is drawn (`caps`), so there are no bounds to report.
#[cfg(not(windows))]
pub fn bounds_of(_src: &CaptureSource) -> Option<RectPx> {
    None
}

/// Monitor rect (left, top, right, bottom) minus a crop [left, top, right, bottom], in physical px.
#[cfg_attr(not(windows), allow(dead_code))] // only `bounds_of` (Windows) and its test use it
fn crop_rect((ml, mt, mr, mb): (i32, i32, i32, i32), crop: [u32; 4]) -> RectPx {
    let [l, t, rr, b] = crop.map(|v| v as i32);
    RectPx { x: ml + l, y: mt + t, w: (mr - ml - l - rr).max(0), h: (mb - mt - t - b).max(0) }
}

/// UI scale for a monitor DPI; 0 or an absurd value means 1.0.
pub fn scale_for(dpi: u32) -> f32 {
    if (48..=960).contains(&dpi) { dpi as f32 / 96.0 } else { 1.0 }
}

/// Scale of the monitor holding the recording bounds (the process is per-monitor-v2 aware, so positions are physical px).
/// Falls back to the system DPI when the monitor DPI cannot be read.
pub fn scale(bounds: RectPx) -> f32 {
    scale_from(monitor_dpi(bounds), system_dpi)
}

/// Monitor DPI when readable, else the system DPI (0 when unreadable too, which scale_for maps to 1.0).
fn scale_from(monitor: Option<u32>, system: impl FnOnce() -> u32) -> f32 {
    scale_for(monitor.filter(|&d| d > 0).unwrap_or_else(system))
}

#[cfg(windows)]
fn monitor_dpi(bounds: RectPx) -> Option<u32> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONEAREST};
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    unsafe {
        let mon = MonitorFromPoint(POINT { x: bounds.x + bounds.w / 2, y: bounds.y + bounds.h / 2 }, MONITOR_DEFAULTTONEAREST);
        let (mut dx, mut dy) = (0u32, 0u32);
        GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).ok().map(|_| dx)
    }
}

#[cfg(not(windows))]
fn monitor_dpi(_bounds: RectPx) -> Option<u32> {
    None
}

#[cfg(windows)]
fn system_dpi() -> u32 {
    use windows::Win32::Graphics::Gdi::{GetDC, GetDeviceCaps, ReleaseDC, LOGPIXELSX};
    unsafe {
        let dc = GetDC(None);
        if dc.is_invalid() {
            return 0;
        }
        let dpi = GetDeviceCaps(Some(dc), LOGPIXELSX);
        ReleaseDC(None, dc);
        dpi.max(0) as u32
    }
}

#[cfg(not(windows))]
fn system_dpi() -> u32 {
    0
}

#[cfg(windows)]
#[cfg_attr(test, allow(dead_code))] // tests use a null sink
mod win {
    use super::Sink;
    use recorder::capture::pixels::Canvas;
    use windows::core::w;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::*;

    /// Up to 3 layered click-through windows (clicks, text, webcam), created lazily on the overlay thread.
    #[derive(Default)]
    pub struct Windows {
        slots: [Option<(HWND, bool)>; 3],
    }

    unsafe extern "system" fn proc_(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    pub fn create() -> Option<HWND> {
        unsafe {
            let inst = GetModuleHandleW(None).ok()?;
            let wc = WNDCLASSW { lpfnWndProc: Some(proc_), hInstance: inst.into(), lpszClassName: w!("recorder-rs-overlay"), ..Default::default() };
            RegisterClassW(&wc); // fails harmlessly once registered
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("recorder-rs-overlay"),
                w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(inst.into()),
                None,
            )
            .ok()
        }
    }

    pub fn paint(h: HWND, c: &Canvas, x: i32, y: i32) -> bool {
        unsafe {
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: c.w as i32,
                    biHeight: -(c.h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let ok = match CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bmp) => {
                    std::ptr::copy_nonoverlapping(c.px.as_ptr(), bits as *mut u8, c.px.len());
                    let old = SelectObject(mem, bmp.into());
                    let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
                    let r = UpdateLayeredWindow(
                        h,
                        Some(screen),
                        Some(&POINT { x, y }),
                        Some(&SIZE { cx: c.w as i32, cy: c.h as i32 }),
                        Some(mem),
                        Some(&POINT::default()),
                        Default::default(),
                        Some(&blend),
                        ULW_ALPHA,
                    );
                    SelectObject(mem, old);
                    let _ = DeleteObject(bmp.into());
                    r.is_ok()
                }
                Err(_) => false,
            };
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            ok
        }
    }

    impl Sink for Windows {
        fn show(&mut self, slot: usize, c: &Canvas, x: i32, y: i32) {
            if self.slots[slot].is_none() {
                self.slots[slot] = create().map(|h| (h, false));
            }
            if let Some((h, shown)) = &mut self.slots[slot] {
                if paint(*h, c, x, y) && !*shown {
                    unsafe {
                        let _ = ShowWindow(*h, SW_SHOWNOACTIVATE);
                    }
                    *shown = true;
                }
            }
            pump();
        }
        fn hide(&mut self, slot: usize) {
            if let Some((h, shown)) = &mut self.slots[slot] {
                if *shown {
                    unsafe {
                        let _ = ShowWindow(*h, SW_HIDE);
                    }
                    *shown = false;
                }
            }
            pump();
        }
    }

    impl Drop for Windows {
        fn drop(&mut self) {
            for (h, _) in self.slots.iter().flatten() {
                unsafe {
                    let _ = DestroyWindow(*h);
                }
            }
        }
    }

    fn pump() {
        let mut m = MSG::default();
        unsafe {
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = DispatchMessageW(&m);
            }
        }
    }
}

/// Tests that go through `start` get a mouse that never polls anything global; polling tests inject their own.
#[cfg(test)]
fn mouse() -> Box<dyn recorder::capture::clicks::MouseSource + Send> {
    Box::new(CountingMouse(Arc::new(std::sync::atomic::AtomicU32::new(0))))
}

#[cfg(test)]
struct CountingMouse(Arc<std::sync::atomic::AtomicU32>);

#[cfg(test)]
impl recorder::capture::clicks::MouseSource for CountingMouse {
    fn physical(&self) -> (bool, bool) {
        self.0.fetch_add(1, SeqCst);
        (false, false)
    }
    fn pos(&self) -> (i32, i32) {
        (0, 0)
    }
    fn swapped(&self) -> bool {
        false
    }
}

#[cfg(test)]
fn sink() -> Box<dyn Sink> {
    struct Null;
    impl Sink for Null {
        fn show(&mut self, _: usize, _: &Canvas, _: i32, _: i32) {}
        fn hide(&mut self, _: usize) {}
    }
    Box::new(Null)
}

#[cfg(test)]
mod tests {
    use super::super::record::{fake, start_from, stop_from};
    use super::super::session_hooks;
    use super::super::test_support;
    use super::*;

    const B: RectPx = RectPx { x: 0, y: 0, w: 1920, h: 1080 };

    fn on(src: CaptureSource) -> Settings {
        Settings { clicks: true, source: src, ..Settings::default() }
    }

    #[test]
    fn scale_for_dpi() {
        for (dpi, want) in [(96, 1.0), (144, 1.5), (192, 2.0), (0, 1.0), (1, 1.0), (u32::MAX, 1.0)] {
            assert_eq!(scale_for(dpi), want, "{dpi}");
        }
    }

    #[test]
    fn crop_rect_math() {
        // secondary monitor left of the primary (negative origin)
        assert_eq!(crop_rect((-1920, -100, 0, 980), [0; 4]), RectPx { x: -1920, y: -100, w: 1920, h: 1080 });
        assert_eq!(crop_rect((-1920, 0, 0, 1080), [10, 20, 30, 40]), RectPx { x: -1910, y: 20, w: 1880, h: 1020 });
        assert_eq!(crop_rect((0, 0, 100, 100), [60, 60, 60, 60]), RectPx { x: 60, y: 60, w: 0, h: 0 }, "over-crop clamps to 0");
    }

    #[test]
    fn live_guard_drops_on_panic() {
        static N: AtomicUsize = AtomicUsize::new(1);
        let r = std::panic::catch_unwind(|| {
            let _g = Live(&N);
            panic!("worker");
        });
        assert!(r.is_err());
        assert_eq!(N.load(SeqCst), 0);
    }

    #[test]
    fn cfg_for_rules() {
        let area = CaptureSource::Area { hmonitor: 1, crop: [0; 4] };
        assert!(cfg_for(&on(CaptureSource::Fullscreen), Origin::User, B, 1.0).is_some());
        assert!(cfg_for(&on(area), Origin::User, B, 1.0).is_some());
        for src in [CaptureSource::Window { hwnd: 1 }, CaptureSource::Device { video: "v".into(), audio: None, fmt: None }, CaptureSource::AudioOnly] {
            assert!(cfg_for(&on(src.clone()), Origin::User, B, 1.0).is_none(), "{src:?}");
        }
        assert!(cfg_for(&on(CaptureSource::Fullscreen), Origin::Game, B, 1.0).is_none(), "game");
        assert!(cfg_for(&Settings::default(), Origin::User, B, 1.0).is_none(), "all off");
        let cam = Settings { webcam: true, webcam_device: Some("@device_pnp_x".into()), ..on(CaptureSource::Fullscreen) };
        assert!(cfg_for(&cam, Origin::User, B, 1.0).unwrap().webcam.is_some());
        for o in [Origin::Agent, Origin::Meeting] {
            assert_eq!(cfg_for(&cam, o, B, 1.0).unwrap().webcam, None, "{o:?}");
        }
    }

    #[test]
    fn no_overlay_thread_when_all_off_or_game() {
        let _o = test_support::overlay_lock();
        let _g = test_support::pump_lock();
        let (ui, ctx, _) = fake::app();
        for (clicks, origin, want) in [(false, Origin::User, false), (true, Origin::Game, false), (true, Origin::User, true)] {
            ui.set_clicks(clicks);
            let s = Settings { clicks, ..Settings::default() };
            session_hooks::started(&ui, &s, origin);
            assert_eq!(running(), want, "clicks={clicks} {origin:?}");
            session_hooks::stopped(&ui);
            assert!(!running(), "after stop");
        }
        // the real start path
        ui.set_clicks(true);
        start_from(&ui, &ctx, Origin::User, None, None, None).unwrap();
        fake::pump_until(|| ui.get_recording());
        assert!(running());
        stop_from(&ui, &ctx).unwrap();
        fake::pump_until(|| !ui.get_recording() && !ui.get_busy());
        assert!(!running());
    }

    #[test]
    fn dropping_the_host_stops_its_worker() {
        let _o = test_support::overlay_lock();
        let cfg = cfg_for(&on(CaptureSource::Fullscreen), Origin::User, B, 1.0).unwrap();
        let h = start_with(cfg, Box::new(CountingMouse(Arc::new(std::sync::atomic::AtomicU32::new(0)))), Arc::new(|_| {}));
        assert!(running());
        drop(h);
        assert!(!running());
    }

    #[test]
    fn click_polling_only_while_recording() {
        let _o = test_support::overlay_lock(); // LIVE is global: keep `running()` tests exact
        // own counter, no shared state with other overlays; generous caps, no short fixed windows
        let polls = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let cfg = cfg_for(&on(CaptureSource::Fullscreen), Origin::User, B, 1.0).unwrap();
        let mut h = start_with(cfg, Box::new(CountingMouse(polls.clone())), Arc::new(|_| {}));
        let end = Instant::now() + Duration::from_secs(30);
        while polls.load(SeqCst) == 0 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(polls.load(SeqCst) > 0, "polled while running");
        assert!(h.halt(Duration::from_secs(30)), "worker joined");
        let after = polls.load(SeqCst);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(polls.load(SeqCst), after, "stopped: no polling");
    }

    #[test]
    fn camera_killed_inside_stop_even_when_worker_is_detached() {
        let _o = test_support::overlay_lock();
        webcam::fake::use_running();
        let live = || webcam::fake::LIVE.load(SeqCst);
        let before = live();
        let cam = WebcamCfg { alt: "@device_pnp_cam".into(), corner: Corner::Br, px: 4, circle: true, mirror: false };
        let cfg = OverlayCfg { clicks: false, highlight: false, text: None, webcam: Some(cam), bounds: B, scale: 1.0 };
        STALL.store(true, SeqCst); // the worker hangs in its loop: stop must detach it
        let h = start_with(cfg, mouse(), Arc::new(|_| {}));
        let end = Instant::now() + Duration::from_secs(10);
        while live() == before && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(live(), before + 1, "camera on");
        assert!(!{ let mut h = h; h.halt(Duration::from_millis(50)) }, "worker detached");
        assert_eq!(live(), before, "camera killed within stop");
        STALL.store(false, SeqCst);
        let end = Instant::now() + Duration::from_secs(10);
        while running() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(live(), before, "no double stop");
    }

    #[test]
    fn all_unchanged_loop_sleeps_the_idle_interval() {
        struct Still(Arc<std::sync::atomic::AtomicU32>);
        impl Layer for Still {
            fn redraw(&self, _: u64) -> bool {
                self.0.fetch_add(1, SeqCst);
                false
            }
            fn tick(&mut self, _: u64) -> Option<(Canvas, i32, i32)> {
                panic!("unchanged layer must not be ticked")
            }
        }
        struct Null;
        impl Sink for Null {
            fn show(&mut self, _: usize, _: &Canvas, _: i32, _: i32) {}
            fn hide(&mut self, _: usize) {}
        }
        let n = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let flag = Arc::new(AtomicBool::new(false));
        let (n2, f2) = (n.clone(), flag.clone());
        let t = std::thread::spawn(move || run(&mut [Box::new(Still(n2))], &mut Null, &f2, false));
        std::thread::sleep(Duration::from_millis(3000));
        flag.store(true, SeqCst);
        t.join().unwrap();
        // 100 ms idle: ~30 passes in 3 s; a 16 ms sleep would give ~190. Wide band, load only lowers the count.
        let k = n.load(SeqCst);
        assert!((8..=45).contains(&k), "100 ms idle sleep: ~10 passes per second, got {k}");
    }

    #[test]
    fn halt_with_a_stuck_camera_does_not_block_the_ui_thread() {
        use recorder::capture::webcam::{stop_path, Reapable};
        struct Stuck(std::sync::mpsc::Receiver<()>);
        impl Reapable for Stuck {
            fn kill(&mut self) {}
            fn exited(&mut self) -> bool {
                false
            }
            fn wait(&mut self) {
                let _ = self.0.recv_timeout(Duration::from_secs(30));
            }
        }
        let _o = test_support::overlay_lock();
        let (_tx, rx) = std::sync::mpsc::channel();
        let cfg = OverlayCfg { clicks: true, highlight: false, text: None, webcam: None, bounds: B, scale: 1.0 };
        let h = start_with(cfg, mouse(), Arc::new(|_| {}));
        *h.cam.lock().unwrap() = Some(stop_path(Stuck(rx)));
        let t = Instant::now();
        assert!(h.stop(), "worker joined");
        assert!(t.elapsed() <= Duration::from_millis(450), "stop blocked the UI thread {:?}", t.elapsed());
    }

    #[test]
    fn dropping_the_host_kills_the_camera() {
        let _o = test_support::overlay_lock();
        webcam::fake::use_running();
        let live = || webcam::fake::LIVE.load(SeqCst);
        let before = live();
        let cam = WebcamCfg { alt: "@device_pnp_cam".into(), corner: Corner::Br, px: 4, circle: true, mirror: false };
        let cfg = OverlayCfg { clicks: false, highlight: false, text: None, webcam: Some(cam), bounds: B, scale: 1.0 };
        let h = start_with(cfg, mouse(), Arc::new(|_| {}));
        let end = Instant::now() + Duration::from_secs(10);
        while live() == before && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(live(), before + 1);
        drop(h);
        assert_eq!(live(), before, "Drop killed the camera");
    }

    #[test]
    fn bubble_capped_to_a_third_of_a_small_area() {
        let small = RectPx { x: 100, y: 100, w: 400, h: 300 };
        let s = Settings { webcam: true, webcam_device: Some("@device_pnp_x".into()), webcam_size: recorder::settings::WebcamSize::L, source: CaptureSource::Area { hmonitor: 1, crop: [0; 4] }, ..Settings::default() };
        let px = cfg_for(&s, Origin::User, small, 2.0).unwrap().webcam.unwrap().px;
        assert_eq!(px, 100, "640 wanted, 300/3 allowed");
        let (x, y) = recorder::capture::pixels::place_corner(Corner::Br, small, px, px, 48);
        assert!(x >= small.x && y >= small.y && x + px as i32 <= small.x + small.w && y + px as i32 <= small.y + small.h, "({x},{y}) inside");
        assert_eq!(cfg_for(&s, Origin::User, B, 1.0).unwrap().webcam.unwrap().px, 320, "big screen: uncapped");
    }

    #[test]
    fn scale_fallback_chain() {
        assert_eq!(scale_from(Some(144), || panic!("system DPI not needed")), 1.5);
        assert_eq!(scale_from(None, || 192), 2.0);
        assert_eq!(scale_from(Some(0), || 120), 1.25);
        assert_eq!(scale_from(None, || 0), 1.0);
    }

    #[test]
    #[cfg(windows)]
    #[ignore = "queries the real primary monitor (opens no window)"]
    fn scale_matches_primary_monitor_dpi() {
        let b = bounds_of(&CaptureSource::Fullscreen).expect("primary monitor");
        let dpi = monitor_dpi(b).expect("GetDpiForMonitor");
        assert_eq!(scale(b), scale_for(dpi));
        println!("primary dpi {dpi} scale {}", scale(b));
    }

    #[test]
    #[cfg(windows)]
    #[ignore = "creates a real layered window"]
    fn overlay_window_smoke() {
        let h = win::create().expect("window");
        let mut c = Canvas::new(64, 64);
        recorder::capture::pixels::draw_disc(&mut c, 32.0, 32.0, 20.0, [0, 0, 255, 200]);
        assert!(win::paint(h, &c, -10_000, -10_000));
        unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(h).unwrap() };
    }
}
