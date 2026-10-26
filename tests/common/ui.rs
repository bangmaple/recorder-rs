#![allow(dead_code)] // each test crate uses a different subset
//! Offscreen UI harness: Slint software renderer, fake clock, no window, no sound.
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

slint::slint! {
    export { Gallery } from "../../ui/gallery.slint";
}

pub const W: u32 = 760;
pub const H: u32 = 560;

#[derive(Clone, Copy)]
pub enum Scheme {
    Light,
    Dark,
}

thread_local! {
    static NOW_MS: Cell<u64> = const { Cell::new(0) };
    static WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
}

struct Headless;
impl Platform for Headless {
    fn duration_since_start(&self) -> core::time::Duration {
        core::time::Duration::from_millis(NOW_MS.with(|n| n.get()))
    }
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        WINDOW.with(|w| *w.borrow_mut() = Some(win.clone()));
        Ok(win)
    }
}

pub struct Shot {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// Centre of the REC button and box of the icon-only test button, in pixels.
    pub rec: (u32, u32),
    pub icon_box: (u32, u32, u32, u32),
    /// Box of the unselected, text-only SegItem (no icon: only the label can produce contrast).
    pub seg_box: (u32, u32, u32, u32),
}

impl Shot {
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * self.width + x) * 4) as usize;
        [self.rgba[i], self.rgba[i + 1], self.rgba[i + 2]]
    }

    pub fn mean_luma(&self) -> f64 {
        let sum: f64 = self.rgba.chunks_exact(4).map(|p| luma(&[p[0], p[1], p[2]])).sum();
        sum / (self.rgba.len() / 4) as f64
    }

    /// Writes `<name>.png` under CARGO_TARGET_TMPDIR/ui-renders. With UI_RENDER_SAVE=1 it also copies
    /// the PNG to docs/research/ui-renders/ (the tracked reference renders; machine-font dependent).
    pub fn save_png(&self, name: &str) {
        let raw: Vec<u8> = self.rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
        let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("ui-renders");
        std::fs::create_dir_all(&dir).expect("create png dir");
        let path = dir.join(format!("{name}.png"));
        let mut enc = png::Encoder::new(std::fs::File::create(&path).expect("create png"), self.width, self.height);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().and_then(|mut w| w.write_image_data(&raw)).expect("write png");
        if std::env::var("UI_RENDER_SAVE").is_ok_and(|v| v == "1") {
            let docs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/research/ui-renders");
            std::fs::create_dir_all(&docs).expect("create docs png dir");
            std::fs::copy(&path, docs.join(format!("{name}.png"))).expect("copy png to docs");
        }
    }
}

pub fn luma(p: &[u8; 3]) -> f64 {
    0.2126 * p[0] as f64 + 0.7152 * p[1] as f64 + 0.0722 * p[2] as f64
}

/// Installs the headless platform on this thread (an AlreadySet error just means it already is).
pub fn install_platform() {
    let _ = slint::platform::set_platform(Box::new(Headless));
}

/// The software window the component created on this thread; call after `show()`.
pub fn window(w: u32, h: u32) -> Rc<MinimalSoftwareWindow> {
    let win = WINDOW.with(|w| w.borrow().clone()).expect("window adapter");
    win.set_size(slint::PhysicalSize::new(w, h));
    win
}

/// Advances the fake clock so 150-200 ms animations settle, then draws.
pub fn capture(ui: &slint::Window, win: &MinimalSoftwareWindow, w: u32, h: u32) -> Shot {
    let mut buf = vec![slint::Rgb8Pixel::default(); (w * h) as usize];
    for _ in 0..3 {
        NOW_MS.with(|n| n.set(n.get() + 400));
        slint::platform::update_timers_and_animations();
        win.request_redraw();
        win.draw_if_needed(|r| {
            r.render(&mut buf, w as usize);
        });
    }
    assert!(!ui.has_active_animations(), "animations did not settle on the fake clock");
    Shot {
        width: w,
        height: h,
        rgba: buf.iter().flat_map(|p| [p.r, p.g, p.b, 255]).collect(),
        rec: (0, 0),
        icon_box: (0, 0, 0, 0),
        seg_box: (0, 0, 0, 0),
    }
}

/// Moves the fake clock by `ms` and runs due timers and animations, without drawing.
pub fn advance(ms: u64) {
    NOW_MS.with(|n| n.set(n.get() + ms));
    slint::platform::update_timers_and_animations();
}

/// Draws once without advancing the fake clock (for time-guarded input right after something appears).
pub fn draw_now(win: &MinimalSoftwareWindow, w: u32, h: u32) {
    let mut buf = vec![slint::Rgb8Pixel::default(); (w * h) as usize];
    slint::platform::update_timers_and_animations();
    win.request_redraw();
    win.draw_if_needed(|r| {
        r.render(&mut buf, w as usize);
    });
}

/// Lays out and draws once without moving the clock (a timer set to fire later stays pending).
pub fn settle(win: &MinimalSoftwareWindow, w: u32, h: u32) {
    let mut buf = vec![slint::Rgb8Pixel::default(); (w * h) as usize];
    win.request_redraw();
    win.draw_if_needed(|r| {
        r.render(&mut buf, w as usize);
    });
}

/// Left click at a logical position (scale factor 1: logical == physical).
pub fn click(win: &MinimalSoftwareWindow, x: f32, y: f32) {
    use slint::platform::{PointerEventButton, WindowEvent};
    let position = slint::LogicalPosition::new(x, y);
    win.dispatch_event(WindowEvent::PointerMoved { position });
    win.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    win.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
}

/// Moves the pointer without clicking (hover).
pub fn hover(win: &MinimalSoftwareWindow, x: f32, y: f32) {
    win.dispatch_event(slint::platform::WindowEvent::PointerMoved { position: slint::LogicalPosition::new(x, y) });
}

/// Renders the Gallery once. `None` leaves the platform scheme alone (headless: unknown -> dark).
pub fn render(scheme: Option<Scheme>) -> Shot {
    install_platform();
    let ui = Gallery::new().expect("gallery");
    ui.show().expect("show");
    let win = window(W, H);
    ui.set_force(match scheme {
        None => 0,
        Some(Scheme::Light) => 1,
        Some(Scheme::Dark) => 2,
    });
    let mut shot = capture(ui.window(), &win, W, H);
    shot.rec = (ui.get_rec_x() as u32, ui.get_rec_y() as u32);
    shot.icon_box = (ui.get_icon_x() as u32, ui.get_icon_y() as u32, ui.get_icon_w() as u32, ui.get_icon_h() as u32);
    shot.seg_box = (ui.get_seg_x() as u32, ui.get_seg_y() as u32, ui.get_seg_w() as u32, ui.get_seg_h() as u32);
    ui.hide().expect("hide");
    shot
}

/// Presses and releases one key (text is the key text, e.g. "a", "\n" or a slint Key).
pub fn key(win: &MinimalSoftwareWindow, text: impl Into<slint::SharedString>) {
    use slint::platform::WindowEvent;
    let text = text.into();
    win.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    win.dispatch_event(WindowEvent::KeyReleased { text });
}
