//! Cursor halo and click ripples, drawn around the cursor in a small canvas (overlay thread only).

use super::Layer;
use recorder::capture::clicks::{ripple_at, Click, EdgeDetector, MouseSource, HALO_ALPHA, HALO_PX, RIPPLE_PX};
use recorder::capture::pixels::{draw_disc, draw_ring, Canvas};
use recorder::capture::RectPx;

const LEFT: [u8; 3] = [235, 140, 40]; // BGR blue
const RIGHT: [u8; 3] = [40, 140, 245]; // BGR orange
const HALO: [u8; 3] = [40, 220, 250]; // BGR yellow

/// Off Windows nothing is polled (the click overlay is disabled by `caps`): no button is ever down.
#[cfg(not(windows))]
#[cfg_attr(test, allow(dead_code))] // tests use a fake mouse
pub struct NoMouse;

#[cfg(not(windows))]
impl MouseSource for NoMouse {
    fn physical(&self) -> (bool, bool) {
        (false, false)
    }
    fn pos(&self) -> (i32, i32) {
        (0, 0)
    }
    fn swapped(&self) -> bool {
        false
    }
}

/// The real mouse: polled with GetAsyncKeyState/GetCursorPos/GetSystemMetrics, no hook.
#[cfg(windows)]
#[cfg_attr(test, allow(dead_code))] // tests use a fake mouse
pub struct WinMouse;

#[cfg(windows)]
impl MouseSource for WinMouse {
    fn physical(&self) -> (bool, bool) {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
        let down = |k: u16| unsafe { GetAsyncKeyState(k as i32) } as u16 & 0x8000 != 0;
        (down(VK_LBUTTON.0), down(VK_RBUTTON.0))
    }
    fn pos(&self) -> (i32, i32) {
        let mut p = windows::Win32::Foundation::POINT::default();
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) };
        (p.x, p.y)
    }
    fn swapped(&self) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SWAPBUTTON};
        unsafe { GetSystemMetrics(SM_SWAPBUTTON) != 0 }
    }
}

/// Canvas margin around a point: the outer ring edge (radius + half its 3 px width + 1 px antialiasing) or the halo.
fn reach(scale: f32) -> i32 {
    (RIPPLE_PX.max(HALO_PX as f32 / 2.0) * scale + 3.0 * scale + 2.0) as i32
}

pub struct ClickLayer {
    mouse: Box<dyn MouseSource + Send>,
    edges: EdgeDetector,
    ripples: Vec<(u64, Click)>,
    highlight: bool,
    bounds: RectPx,
    scale: f32,
}

impl ClickLayer {
    pub fn new(mouse: Box<dyn MouseSource + Send>, highlight: bool, bounds: RectPx, scale: f32) -> ClickLayer {
        ClickLayer { mouse, edges: EdgeDetector::default(), ripples: Vec::new(), highlight, bounds, scale: scale.max(0.5) }
    }

    fn inside(&self, x: i32, y: i32) -> bool {
        let b = self.bounds;
        x >= b.x && y >= b.y && x < b.x + b.w && y < b.y + b.h
    }
}

impl Layer for ClickLayer {
    fn tick(&mut self, now_ms: u64) -> Option<(Canvas, i32, i32)> {
        for c in self.edges.feed(&*self.mouse) {
            let (Click::Left(x, y) | Click::Right(x, y)) = c;
            if self.inside(x, y) {
                self.ripples.push((now_ms, c));
            }
        }
        self.ripples.retain(|(t, _)| ripple_at(now_ms.saturating_sub(*t) as u32).is_some());
        let (cx, cy) = self.mouse.pos();
        let halo = self.highlight && self.inside(cx, cy);
        if !halo && self.ripples.is_empty() {
            return None;
        }
        // one canvas around the cursor and every live ripple
        let reach = reach(self.scale);
        let pts = self.ripples.iter().map(|(_, c)| match *c {
            Click::Left(x, y) | Click::Right(x, y) => (x, y),
        });
        let all: Vec<(i32, i32)> = pts.chain(halo.then_some((cx, cy))).collect();
        let x0 = all.iter().map(|p| p.0).min()? - reach;
        let y0 = all.iter().map(|p| p.1).min()? - reach;
        let x1 = all.iter().map(|p| p.0).max()? + reach;
        let y1 = all.iter().map(|p| p.1).max()? + reach;
        let mut c = Canvas::new((x1 - x0) as u32, (y1 - y0) as u32);
        if halo {
            let a = (HALO_ALPHA * 255.0) as u8;
            draw_disc(&mut c, (cx - x0) as f32, (cy - y0) as f32, HALO_PX as f32 / 2.0 * self.scale, [HALO[0], HALO[1], HALO[2], a]);
        }
        for (t, k) in &self.ripples {
            let Some((r, a)) = ripple_at(now_ms.saturating_sub(*t) as u32) else { continue };
            let (Click::Left(x, y) | Click::Right(x, y), col) = (*k, if matches!(k, Click::Left(..)) { LEFT } else { RIGHT });
            draw_ring(&mut c, (x - x0) as f32, (y - y0) as f32, r * self.scale, 3.0 * self.scale, [col[0], col[1], col[2], (a * 255.0) as u8]);
        }
        Some((c, x0, y0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    struct M(Arc<Mutex<(bool, (i32, i32))>>);
    impl MouseSource for M {
        fn physical(&self) -> (bool, bool) {
            (self.0.lock().unwrap().0, false)
        }
        fn pos(&self) -> (i32, i32) {
            self.0.lock().unwrap().1
        }
        fn swapped(&self) -> bool {
            false
        }
    }

    #[test]
    fn outermost_ring_pixel_is_inside_the_canvas() {
        let s = 2.5;
        let n = (2 * reach(s)) as u32;
        let mut c = Canvas::new(n, n);
        let m = n as f32 / 2.0;
        draw_ring(&mut c, m, m, RIPPLE_PX * s, 3.0 * s, [1, 2, 3, 255]);
        let a = |x: u32, y: u32| c.px[((y * n + x) * 4 + 3) as usize];
        assert!((0..n).all(|i| a(i, 0) == 0 && a(i, n - 1) == 0 && a(0, i) == 0 && a(n - 1, i) == 0), "ring clipped at the edge");
        assert!(a(n / 2, (m - RIPPLE_PX * s) as u32) > 0, "ring drawn");
    }

    #[test]
    fn halo_at_scale_2() {
        let b = RectPx { x: 0, y: 0, w: 500, h: 500 };
        let mut l = ClickLayer::new(Box::new(M(Arc::new(Mutex::new((false, (100, 100)))))), true, b, 2.0);
        let (c, x, y) = l.tick(0).expect("halo");
        assert_eq!(c.w as i32, 2 * reach(2.0));
        let a = |px: i32, py: i32| c.px[((py as u32 * c.w + px as u32) * 4 + 3) as usize];
        let (mx, my) = (100 - x, 100 - y);
        let r = (HALO_PX as f32 / 2.0 * 2.0) as i32;
        assert!(a(mx, my) > 0 && a(mx + r - 3, my) > 0, "disc is drawn at the scaled radius");
        assert_eq!(a(mx + r + 3, my), 0, "nothing beyond the scaled radius");
        assert_eq!(a(0, 0), 0, "corner clear");
    }

    #[test]
    fn inside_filter_negative_origin_monitor() {
        let b = RectPx { x: -1920, y: 0, w: 1920, h: 1080 };
        let l = ClickLayer::new(Box::new(M(Arc::new(Mutex::new((false, (0, 0)))))), false, b, 1.0);
        for (x, y, want) in [(-1920, 0, true), (-1, 1079, true), (0, 0, false), (-1921, 5, false), (-5, 1080, false), (-5, -1, false)] {
            assert_eq!(l.inside(x, y), want, "{x},{y}");
        }
    }

    #[test]
    fn ripple_shows_then_fades_and_outside_clicks_are_ignored() {
        let st = Arc::new(Mutex::new((false, (100, 100))));
        let b = RectPx { x: 0, y: 0, w: 500, h: 500 };
        let mut l = ClickLayer::new(Box::new(M(st.clone())), false, b, 1.0);
        assert!(l.tick(0).is_none(), "no halo, no click: nothing drawn");
        st.lock().unwrap().0 = true;
        let (c, x, y) = l.tick(10).expect("ripple");
        assert!(x < 100 && y < 100 && c.w > 100);
        assert!(l.tick(500).is_none(), "faded after 400 ms");
        *st.lock().unwrap() = (false, (900, 900));
        l.tick(600);
        st.lock().unwrap().0 = true;
        assert!(l.tick(610).is_none(), "click outside the bounds");
        let mut h = ClickLayer::new(Box::new(M(Arc::new(Mutex::new((false, (5, 5)))))), true, b, 1.0);
        assert!(h.tick(0).is_some(), "halo follows the cursor");
    }
}
