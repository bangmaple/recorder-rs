//! The Linux recording strip: an override-redirect X11 window (XWayland on a Wayland session), the one kind of window
//! a client can place and keep above others on GNOME. gpui runs on one backend per process, so it is drawn here.
//! Seen on GNOME: above a fullscreen window; hidden by the Activities overview and the lock screen; part of the video.

use recorder::app::indicator::{Stop, StripFor, Surface};
use recorder::capture::RectPx;
use recorder::i18n::tr;
use recorder::meeting::win::Rect;

use std::{cell::RefCell, rc::Rc, time::Duration};

use ashpd::zbus;
use cosmic_text::{Attrs, Buffer, Color, FontSystem, Metrics, Shaping, SwashCache, Weight, Wrap};
use gpui::AsyncApp;
use x11rb::{
    connection::Connection,
    protocol::{randr::ConnectionExt as _, xproto::*, Event},
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

/// Logical size, and the gap under the top panel.
const W: i32 = 400;
const H: i32 = 40;
const TOP: i32 = 8;
const STOP_W: i32 = 64;
const PAD: i32 = 6;

/// Top centre of `monitor` (x, y, w, h), under the panel whose bottom is `work_top`.
fn place(monitor: (i32, i32, i32, i32), work_top: i32, scale: f32) -> (i32, i32, i32, i32) {
    let px = |v: i32| (v as f32 * scale).round() as i32;
    let (mx, my, mw, mh) = monitor;
    let (w, h) = (px(W).min(mw), px(H));
    let panel = if work_top < my + mh { my.max(work_top) } else { my };
    (mx + (mw - w) / 2, panel + px(TOP), w, h)
}

/// Whether a click at window coordinates is on Stop.
fn on_stop_button(x: i32, y: i32, w: i32, h: i32, scale: f32) -> bool {
    let px = |v: i32| (v as f32 * scale).round() as i32;
    let right = w - px(PAD);
    (right - px(STOP_W)..right).contains(&x) && (px(PAD)..=h - px(PAD)).contains(&y)
}

/// Why the strip may not be claimed as shown. `locked`: None when the lock screen cannot be asked.
fn refusal(locked: Option<bool>, viewable: bool) -> Option<&'static str> {
    match (locked, viewable) {
        (Some(false), true) => None,
        (Some(false), false) => Some("recording indicator: the window is not shown"),
        (Some(true), _) => Some("recording indicator: the screen is locked or blanked"),
        (None, _) => Some("recording indicator: cannot tell whether the screen is locked"),
    }
}

/// GNOME draws nothing of ours over its lock screen. The connection is kept: a start must not dial the bus each time.
fn locked() -> Option<bool> {
    static BUS: std::sync::OnceLock<zbus::Connection> = std::sync::OnceLock::new();
    let bus = match BUS.get() {
        Some(bus) => bus,
        None => {
            let new = pollster::block_on(zbus::Connection::session()).ok()?;
            BUS.get_or_init(|| new)
        }
    };
    let name = "org.gnome.ScreenSaver";
    let reply = pollster::block_on(bus.call_method(Some(name), "/org/gnome/ScreenSaver", Some(name), "GetActive", &())).ok()?;
    reply.body().deserialize().ok()
}

/// Fonts are read from disk once per process.
struct Fonts {
    system: FontSystem,
    cache: SwashCache,
}

thread_local! {
    static FONTS: RefCell<Option<Fonts>> = const { RefCell::new(None) };
    static APP: RefCell<Option<AsyncApp>> = const { RefCell::new(None) };
}

/// BGRX pixels of the strip.
struct Canvas {
    w: i32,
    h: i32,
    px: Vec<u8>,
}

impl Canvas {
    fn blend(&mut self, x: i32, y: i32, [r, g, b]: [u8; 3], a: u8) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        let i = ((y * self.w + x) * 4) as usize;
        for (d, s) in self.px[i..i + 3].iter_mut().zip([b, g, r]) {
            *d = ((s as u32 * a as u32 + *d as u32 * (255 - a as u32)) / 255) as u8;
        }
    }

    fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, c: [u8; 3]) {
        for yy in y..y + h {
            for xx in x..x + w {
                self.blend(xx, yy, c, 255);
            }
        }
    }

    /// One line in the box `x..x + max`, vertically centred on the strip; returns its width.
    fn text(&mut self, f: &mut Fonts, text: &str, size: f32, x: i32, max: i32, color: [u8; 3]) -> i32 {
        let line = size * 1.4;
        let mut buf = Buffer::new(&mut f.system, Metrics::new(size, line));
        buf.set_wrap(Wrap::None);
        buf.set_size(None, Some(line));
        buf.set_text(text, &Attrs::new().weight(Weight::SEMIBOLD), Shaping::Advanced, None);
        buf.shape_until_scroll(&mut f.system, false);
        let width = buf.layout_runs().map(|r| r.line_w.ceil() as i32).max().unwrap_or(0);
        let top = (self.h - line as i32) / 2;
        let ink = Color::rgb(color[0], color[1], color[2]);
        buf.draw(&mut f.system, &mut f.cache, ink, |gx, gy, gw, gh, c| {
            for yy in gy..gy + gh as i32 {
                for xx in gx..(gx + gw as i32).min(max) {
                    self.blend(x + xx, top + yy, [c.r(), c.g(), c.b()], c.a());
                }
            }
        });
        width.min(max)
    }
}

#[derive(Debug, PartialEq)]
enum Pump {
    Idle,
    Stop,
}

/// What one round of the strip asks for. Not viewable any more (unmapped or destroyed by another X client, XWayland
/// gone): nothing shows the recording, so it stops.
fn verdict(clicked: bool, viewable: bool) -> Pump {
    if clicked || !viewable {
        Pump::Stop
    } else {
        Pump::Idle
    }
}

/// The X11 window; dropping it takes it off the screen.
struct Win {
    conn: RustConnection,
    id: Window,
    gc: Gcontext,
    depth: u8,
    rect: RectPx,
    scale: f32,
    text: String,
    elapsed: String,
}

impl Win {
    fn open() -> Result<Win, String> {
        Win::create().map_err(|e| format!("recording indicator: {e}"))
    }

    fn create() -> Result<Win, Box<dyn std::error::Error>> {
        let (conn, n) = x11rb::connect(None)?;
        let screen = conn.setup().roots[n].clone();
        if screen.root_depth != 24 && screen.root_depth != 32 {
            return Err("unsupported screen depth".into());
        }
        let root = screen.root;
        let atom = |name: &str| -> Result<Atom, Box<dyn std::error::Error>> { Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom) };
        let resources = conn.get_property(false, root, AtomEnum::RESOURCE_MANAGER, AtomEnum::STRING, 0, 1 << 16)?.reply()?.value;
        let scale = String::from_utf8_lossy(&resources)
            .lines()
            .find_map(|l| l.strip_prefix("Xft.dpi:")?.trim().parse::<f32>().ok())
            .map_or(1., |dpi| (dpi / 96.).clamp(1., 4.));
        let monitors = conn.randr_get_monitors(root, true)?.reply()?.monitors;
        let monitor = monitors.iter().find(|m| m.primary).or(monitors.first()).map_or(
            (0, 0, screen.width_in_pixels as i32, screen.height_in_pixels as i32),
            |m| (m.x as i32, m.y as i32, m.width as i32, m.height as i32),
        );
        let area = conn.get_property(false, root, atom("_NET_WORKAREA")?, AtomEnum::CARDINAL, 0, 4)?.reply()?;
        let work_top = area.value32().and_then(|mut v| v.nth(1)).map_or(0, |y| y as i32);
        let (x, y, w, h) = place(monitor, work_top, scale);
        let id = conn.generate_id()?;
        let aux = CreateWindowAux::new()
            .override_redirect(1)
            .background_pixel(screen.black_pixel)
            .event_mask(EventMask::EXPOSURE | EventMask::BUTTON_PRESS);
        conn.create_window(screen.root_depth, id, root, x as i16, y as i16, w as u16, h as u16, 0, WindowClass::INPUT_OUTPUT, 0, &aux)?;
        conn.change_property8(PropMode::REPLACE, id, AtomEnum::WM_NAME, AtomEnum::STRING, b"recorder-rs recording strip")?;
        let gc = conn.generate_id()?;
        conn.create_gc(gc, id, &CreateGCAux::new())?;
        conn.map_window(id)?.check()?;
        let rect = RectPx { x, y, w, h };
        Ok(Win { conn, id, gc, depth: screen.root_depth, rect, scale, text: String::new(), elapsed: String::new() })
    }

    fn viewable(&self) -> bool {
        let reply = self.conn.get_window_attributes(self.id).ok().and_then(|c| c.reply().ok());
        reply.is_some_and(|a| a.map_state == MapState::VIEWABLE)
    }

    fn set(&mut self, text: &str, elapsed: &str) {
        (self.text, self.elapsed) = (text.into(), elapsed.into());
        self.draw();
    }

    fn draw(&self) {
        let (w, h) = (self.rect.w, self.rect.h);
        let px = |v: i32| (v as f32 * self.scale).round() as i32;
        let mut c = Canvas { w, h, px: [36, 32, 32, 0].repeat((w * h) as usize) };
        for (x, y, bw, bh) in [(0, 0, w, 1), (0, h - 1, w, 1), (0, 0, 1, h), (w - 1, 0, 1, h)] {
            c.fill(x, y, bw, bh, [110, 110, 120]);
        }
        let dot = px(10);
        for y in 0..dot {
            for x in 0..dot {
                let (dx, dy) = (2 * x + 1 - dot, 2 * y + 1 - dot);
                if dx * dx + dy * dy <= dot * dot {
                    c.blend(px(12) + x, (h - dot) / 2 + y, [230, 60, 60], 255);
                }
            }
        }
        let stop = w - px(PAD + STOP_W);
        c.fill(stop, px(PAD), px(STOP_W), h - 2 * px(PAD), [200, 45, 45]);
        FONTS.with(|f| {
            let mut f = f.borrow_mut();
            let f = f.get_or_insert_with(|| Fonts { system: FontSystem::new(), cache: SwashCache::new() });
            let size = 14. * self.scale;
            let label = tr("Stop");
            // measured off screen first, to centre the label and to right-align the time
            let mut probe = Canvas { w: 0, h, px: Vec::new() };
            let lw = probe.text(f, &label, size, 0, px(STOP_W), [0; 3]);
            let tw = probe.text(f, &self.elapsed, size, 0, w, [0; 3]);
            c.text(f, &label, size, stop + (px(STOP_W) - lw) / 2, lw, [255, 255, 255]);
            let time_x = stop - px(8) - tw;
            c.text(f, &self.elapsed, size, time_x, tw, [170, 170, 180]);
            c.text(f, &self.text, size, px(30), time_x - px(38), [245, 245, 248]);
        });
        let sent = self.conn.put_image(ImageFormat::Z_PIXMAP, self.id, self.gc, w as u16, h as u16, 0, 0, 0, self.depth, &c.px);
        if let Err(e) = sent.map(drop).and_then(|()| self.conn.flush()) {
            eprintln!("recording indicator: {e}");
        }
    }

    /// Handles what arrived and puts the strip back above other windows.
    fn pump(&mut self) -> Pump {
        let (mut out, mut redraw) = (Pump::Idle, false);
        while let Ok(Some(event)) = self.conn.poll_for_event() {
            match event {
                Event::Expose(_) => redraw = true,
                Event::ButtonPress(e) if e.detail == 1 && on_stop_button(e.event_x.into(), e.event_y.into(), self.rect.w, self.rect.h, self.scale) => {
                    out = Pump::Stop
                }
                _ => {}
            }
        }
        if redraw {
            self.draw();
        }
        let _ = self.conn.configure_window(self.id, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
        let _ = self.conn.flush();
        verdict(out == Pump::Stop, self.viewable())
    }
}

impl Drop for Win {
    fn drop(&mut self) {
        let _ = self.conn.destroy_window(self.id);
        let _ = self.conn.flush();
    }
}

struct Live(Rc<RefCell<Win>>);

impl Surface for Live {
    fn set(&self, text: &str, elapsed: &str) {
        self.0.borrow_mut().set(text, elapsed);
    }

    fn rect(&self) -> Option<Rect> {
        let r = self.0.borrow().rect;
        Some(Rect { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h })
    }
}

/// Where this system has a strip (`caps::Capability::RecIndicator`), installs it as the `app::indicator` opener.
pub fn install(cx: &mut gpui::App) {
    use recorder::platform::caps::{support, Capability, Support};
    if support(Capability::RecIndicator) != Support::Yes {
        return;
    }
    APP.with(|a| *a.borrow_mut() = Some(cx.to_async()));
    recorder::app::indicator::use_opener(open);
}

/// The `app::indicator` opener. `Err` (and so no unattended recording) unless the window is on an unlocked screen.
/// Never left out of the capture: X11 and Wayland have no such flag, so the strip is in the video.
pub fn open(_what: &StripFor, on_stop: Stop) -> Result<(Box<dyn Surface>, bool), String> {
    let cx = APP.with(|a| a.borrow().clone()).ok_or("recording indicator: cannot create the window")?;
    let locked = locked();
    if let Some(why) = refusal(locked, true) {
        return Err(why.into());
    }
    let win = Win::open()?;
    if let Some(why) = refusal(locked, win.viewable()) {
        return Err(why.into());
    }
    let win = Rc::new(RefCell::new(win));
    let weak = Rc::downgrade(&win);
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(Duration::from_millis(200)).await;
        // gone with the strip
        let Some(win) = weak.upgrade() else { break };
        let pumped = win.borrow_mut().pump();
        if pumped == Pump::Stop {
            on_stop();
        }
    })
    .detach();
    Ok((Box::new(Live(win)), false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_strip_sits_top_centre_under_the_panel_and_scales() {
        assert_eq!(place((0, 0, 1920, 1080), 32, 1.), (760, 40, 400, 40));
        assert_eq!(place((0, 0, 1920, 1080), 0, 1.), (760, 8, 400, 40));
        assert_eq!(place((1920, 0, 2560, 1440), 0, 2.), (2800, 16, 800, 80));
        // a monitor below the panel's one ignores the panel; a narrow one starts at its left edge
        assert_eq!(place((0, 1080, 1920, 1080), 32, 1.), (760, 1088, 400, 40));
        assert_eq!(place((0, 0, 320, 200), 0, 1.), (0, 8, 320, 40));
    }

    #[test]
    fn only_the_right_end_is_stop() {
        assert!(on_stop_button(399 - PAD, 20, 400, 40, 1.));
        assert!(on_stop_button(400 - PAD - STOP_W, 20, 400, 40, 1.));
        assert!(!on_stop_button(400 - PAD - STOP_W - 1, 20, 400, 40, 1.));
        assert!(!on_stop_button(10, 20, 400, 40, 1.));
        assert!(!on_stop_button(399 - PAD, 1, 400, 40, 1.));
        assert!(on_stop_button(800 - 2 * PAD - 1, 40, 800, 80, 2.));
    }

    #[test]
    fn a_strip_that_left_the_screen_stops_the_recording() {
        assert_eq!(verdict(false, true), Pump::Idle);
        assert_eq!(verdict(true, true), Pump::Stop);
        assert_eq!(verdict(false, false), Pump::Stop);
    }

    #[test]
    fn a_locked_or_unknown_screen_or_an_unmapped_window_is_not_shown() {
        assert_eq!(refusal(Some(false), true), None);
        assert!(refusal(Some(true), true).is_some());
        assert!(refusal(None, true).is_some());
        assert!(refusal(Some(false), false).is_some());
    }

    /// On a real GNOME session only (`--ignored`): shows the strip for STRIP_LIVE_SECS, then takes it down.
    #[test]
    #[ignore = "opens a window on the real desktop"]
    fn live_strip_is_mapped() {
        let secs = std::env::var("STRIP_LIVE_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(3u64);
        let mut win = Win::open().expect("strip");
        win.set("Recording, started from Pixel · ห้องประชุม 会議", "00:01:05");
        let r = win.rect;
        println!("strip at {r:?}, scale {}", win.scale);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(secs);
        while std::time::Instant::now() < until {
            match win.pump() {
                Pump::Idle => {}
                p => println!("{p:?}"),
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(win.viewable());
    }
}
