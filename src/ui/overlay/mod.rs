//! Click-through topmost overlay host for clicks, text and webcam (T3). One worker thread, only while a Screen/Area
//! recording runs with an overlay on. The windows are NOT excluded from capture: the recording must show them.

mod click;

use recorder::capture::pixels::Canvas;
use recorder::capture::RectPx;
use recorder::control::policy::Origin;
use recorder::engine::CaptureSource;
use recorder::settings::{Corner, Settings, WebcamShape, WebcamSize};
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
        px: (match s.webcam_size {
            WebcamSize::S => 160.0,
            WebcamSize::M => 240.0,
            WebcamSize::L => 320.0,
        } * scale) as u32,
        circle: s.webcam_shape == WebcamShape::Circle,
        mirror: s.webcam_mirror,
    });
    (s.clicks || text.is_some() || webcam.is_some()).then_some(OverlayCfg { clicks: s.clicks, highlight: s.click_highlight, text, webcam, bounds, scale })
}

/// One overlay picture source; `tick` returns the canvas and its screen position, None = hidden.
pub(crate) trait Layer: Send {
    fn tick(&mut self, now_ms: u64) -> Option<(Canvas, i32, i32)>;
}

/// Where layer pictures go: real layered windows, or nothing in tests.
trait Sink {
    fn show(&mut self, slot: usize, c: &Canvas, x: i32, y: i32);
    fn hide(&mut self, slot: usize);
}

static LIVE: AtomicUsize = AtomicUsize::new(0);

/// An overlay worker is running (tests).
#[cfg(test)]
pub fn running() -> bool {
    LIVE.load(SeqCst) > 0
}

pub struct OverlayHost {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

#[cfg(not(test))]
fn mouse() -> Box<dyn recorder::capture::clicks::MouseSource + Send> {
    Box::new(click::WinMouse)
}

#[cfg(not(test))]
fn sink() -> Box<dyn Sink> {
    Box::new(win::Windows::default())
}

pub fn start(cfg: OverlayCfg) -> OverlayHost {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    LIVE.fetch_add(1, SeqCst);
    let spawned = std::thread::Builder::new().name("overlay".into()).spawn(move || {
        let mut layers: Vec<Box<dyn Layer>> = Vec::new();
        if cfg.clicks {
            layers.push(Box::new(click::ClickLayer::new(mouse(), cfg.highlight, cfg.bounds, cfg.scale)));
        }
        let mut out = sink();
        let t0 = Instant::now();
        while !flag.load(SeqCst) {
            let now = t0.elapsed().as_millis() as u64;
            let mut drawn = false;
            for (i, l) in layers.iter_mut().enumerate() {
                match l.tick(now) {
                    Some((c, x, y)) => {
                        out.show(i, &c, x, y);
                        drawn = true;
                    }
                    None => out.hide(i),
                }
            }
            // clicks are polled at 16 ms even when nothing shows, or a short press would be missed
            std::thread::sleep(Duration::from_millis(if drawn || cfg.clicks { 16 } else { 100 }));
        }
        LIVE.fetch_sub(1, SeqCst);
    });
    let thread = match spawned {
        Ok(t) => Some(t),
        Err(e) => {
            LIVE.fetch_sub(1, SeqCst);
            eprintln!("overlay: cannot start its thread: {e}");
            None
        }
    };
    OverlayHost { stop, thread }
}

impl OverlayHost {
    /// Stops the worker and waits for it (its windows are destroyed on its own thread).
    pub fn stop(mut self) {
        self.stop.store(true, SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Physical bounds of a capture source: the primary monitor for Fullscreen, the cropped monitor for Area.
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
    let [l, t, rr, b] = crop.map(|v| v as i32);
    Some(RectPx { x: r.left + l, y: r.top + t, w: (r.right - r.left - l - rr).max(0), h: (r.bottom - r.top - t - b).max(0) })
}

/// System DPI scale. shortcut: one scale for every monitor, per-monitor DPI needs Win32_UI_HiDpi.
pub fn scale() -> f32 {
    use windows::Win32::Graphics::Gdi::{GetDC, GetDeviceCaps, ReleaseDC, LOGPIXELSX};
    unsafe {
        let dc = GetDC(None);
        let dpi = GetDeviceCaps(Some(dc), LOGPIXELSX);
        ReleaseDC(None, dc);
        if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 }
    }
}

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

#[cfg(test)]
static POLLS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg(test)]
fn mouse() -> Box<dyn recorder::capture::clicks::MouseSource + Send> {
    struct Counting;
    impl recorder::capture::clicks::MouseSource for Counting {
        fn physical(&self) -> (bool, bool) {
            POLLS.fetch_add(1, SeqCst);
            (false, false)
        }
        fn pos(&self) -> (i32, i32) {
            (0, 0)
        }
        fn swapped(&self) -> bool {
            false
        }
    }
    Box::new(Counting)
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
    use std::sync::Mutex;

    static ONE: Mutex<()> = Mutex::new(());
    const B: RectPx = RectPx { x: 0, y: 0, w: 1920, h: 1080 };

    fn on(src: CaptureSource) -> Settings {
        Settings { clicks: true, source: src, ..Settings::default() }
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
        let _o = ONE.lock().unwrap_or_else(|e| e.into_inner());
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
    fn click_polling_only_while_recording() {
        let _o = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let before = POLLS.load(SeqCst);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(POLLS.load(SeqCst), before, "idle: no polling");
        let h = start(cfg_for(&on(CaptureSource::Fullscreen), Origin::User, B, 1.0).unwrap());
        // under a loaded test run the first poll can take a while: wait for it (5 s cap)
        let end = Instant::now() + Duration::from_secs(5);
        while POLLS.load(SeqCst) == before && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        h.stop();
        let after = POLLS.load(SeqCst);
        assert!(after > before, "polled while running");
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(POLLS.load(SeqCst), after, "stopped: no polling");
    }

    #[test]
    #[ignore = "creates a real layered window"]
    fn overlay_window_smoke() {
        let h = win::create().expect("window");
        let mut c = Canvas::new(64, 64);
        recorder::capture::pixels::draw_disc(&mut c, 32.0, 32.0, 20.0, [0, 0, 255, 200]);
        assert!(win::paint(h, &c, -10_000, -10_000));
        unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(h).unwrap() };
    }
}
