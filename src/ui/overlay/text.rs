//! Text layer: the sanitised line (and clock) drawn white with a 1 px dark outline in one corner of the recorded bounds.

use super::Layer;
use recorder::capture::pixels::{place_corner, premultiply, Canvas};
#[cfg(windows)]
use recorder::capture::text::has_rtl;
use recorder::capture::text::with_clock;
use recorder::capture::RectPx;
use recorder::settings::Corner;

/// Glyph coverage of a line at a pixel height: (width, height, one 0..=255 byte per pixel).
pub type Raster = Box<dyn Fn(&str, u32) -> Option<(u32, u32, Vec<u8>)> + Send>;
type Clock = Box<dyn Fn() -> chrono::NaiveTime + Send>;

const PAD: u32 = 1; // room for the outline

pub struct TextLayer {
    text: String,
    clock: bool,
    corner: Corner,
    bounds: RectPx,
    scale: f32,
    raster: Raster,
    now: Clock,
    /// Second of the day last drawn (0 without the clock): the line is rebuilt only when it changes.
    shown: Option<u32>,
    cache: Option<Canvas>,
}

impl TextLayer {
    pub fn new(text: String, corner: Corner, clock: bool, bounds: RectPx, scale: f32) -> TextLayer {
        TextLayer::with(text, corner, clock, bounds, scale, Box::new(coverage), Box::new(|| chrono::Local::now().time()))
    }

    fn with(text: String, corner: Corner, clock: bool, bounds: RectPx, scale: f32, raster: Raster, now: Clock) -> TextLayer {
        TextLayer { text, clock, corner, bounds, scale: scale.max(0.5), raster, now, shown: None, cache: None }
    }

    /// What the picture depends on besides the text: the whole second with the clock, nothing without.
    fn key(&self) -> u32 {
        use chrono::Timelike;
        if self.clock { (self.now)().num_seconds_from_midnight() } else { 0 }
    }
}

/// White text, 1 px dark outline (8 neighbours), premultiplied BGRA.
fn compose(w: u32, h: u32, cov: &[u8]) -> Canvas {
    let (cw, ch) = (w + 2 * PAD, h + 2 * PAD);
    let mut c = Canvas::new(cw, ch);
    let at = |x: i32, y: i32| -> u32 {
        if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 { 0 } else { cov[(y as u32 * w + x as u32) as usize] as u32 }
    };
    for y in 0..ch as i32 {
        for x in 0..cw as i32 {
            let (sx, sy) = (x - PAD as i32, y - PAD as i32);
            let fg = at(sx, sy);
            let mut halo = 0;
            for dy in -1..=1 {
                for dx in -1..=1 {
                    halo = halo.max(at(sx + dx, sy + dy));
                }
            }
            // white at `fg` over a black outline at the remaining halo
            let a = fg + halo * (255 - fg) / 255;
            if a == 0 {
                continue;
            }
            let v = (fg * 255 / a) as u8;
            let p = premultiply([v, v, v, a as u8]);
            let i = ((y as u32 * cw + x as u32) * 4) as usize;
            c.px[i..i + 4].copy_from_slice(&p);
        }
    }
    c
}

impl Layer for TextLayer {
    /// Only a changed line (a new second with the clock) or the first draw needs a repaint.
    fn redraw(&self, _now_ms: u64) -> bool {
        self.shown != Some(self.key())
    }

    fn tick(&mut self, _now_ms: u64) -> Option<(Canvas, i32, i32)> {
        let now = (self.now)();
        let key = if self.clock { chrono::Timelike::num_seconds_from_midnight(&now) } else { 0 };
        if self.shown != Some(key) {
            let line = with_clock(&self.text, now, self.clock);
            self.cache = if line.is_empty() {
                None
            } else {
                (self.raster)(&line, (18.0 * self.scale).round() as u32).map(|(w, h, cov)| compose(w, h, &cov))
            };
            self.shown = Some(key);
        }
        let c = self.cache.clone()?;
        let (x, y) = place_corner(self.corner, self.bounds, c.w, c.h, (16.0 * self.scale) as u32);
        Some((c, x, y))
    }
}

/// Off Windows the text overlay is disabled by `caps`; an empty raster draws nothing.
#[cfg(not(windows))]
fn coverage(_text: &str, _px: u32) -> Option<(u32, u32, Vec<u8>)> {
    None
}

#[cfg(windows)]
use gdi_coverage as coverage;

/// GDI `DrawTextW` of white text into a 32-bit DIB; the blue channel is the coverage. Segoe UI, system font fallback
/// covers Vietnamese, CJK, Arabic and emoji.
#[cfg(windows)]
pub fn gdi_coverage(text: &str, px: u32) -> Option<(u32, u32, Vec<u8>)> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{COLORREF, RECT};
    use windows::Win32::Graphics::Gdi::*;
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
        let font = CreateFontW(-(px as i32), 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY, 0, PCWSTR(face.as_ptr()));
        if font.is_invalid() {
            let _ = DeleteDC(dc);
            return None;
        }
        let old_font = SelectObject(dc, font.into());
        // right-to-left reading order only when the text has RTL letters, so a Latin line keeps its clock order
        let rtl = if has_rtl(text) { DT_RTLREADING } else { DRAW_TEXT_FORMAT(0) };
        // a line longer than the 4000 px bitmap ends in an ellipsis instead of being cut silently
        let flags = DT_NOPREFIX | DT_SINGLELINE | rtl;
        let mut r = RECT::default();
        DrawTextW(dc, &mut wide, &mut r, flags | DT_CALCRECT);
        let (w, h) = ((r.right - r.left).clamp(0, 4000) as u32, (r.bottom - r.top).clamp(0, 400) as u32);
        let mut out = None;
        if w > 0 && h > 0 {
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w as i32, biHeight: -(h as i32), biPlanes: 1, biBitCount: 32, ..Default::default() },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            if let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                let old = SelectObject(dc, bmp.into());
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, COLORREF(0x00ff_ffff));
                let mut rc = RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
                DrawTextW(dc, &mut wide, &mut rc, flags | DT_END_ELLIPSIS);
                let px = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize);
                out = Some((w, h, px.chunks_exact(4).map(|p| p[0]).collect()));
                SelectObject(dc, old);
                let _ = DeleteObject(bmp.into());
            }
        }
        SelectObject(dc, old_font);
        let _ = DeleteObject(font.into());
        let _ = DeleteDC(dc);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{atomic::{AtomicU32, Ordering::SeqCst}, Arc};

    const B: RectPx = RectPx { x: 0, y: 0, w: 1000, h: 500 };

    fn layer(text: &str, clock: bool, secs: Arc<AtomicU32>, draws: Arc<AtomicU32>) -> TextLayer {
        let raster: Raster = Box::new(move |_, _| {
            draws.fetch_add(1, SeqCst);
            Some((4, 4, vec![255; 16]))
        });
        let now: Clock = Box::new(move || chrono::NaiveTime::from_hms_opt(0, 0, secs.load(SeqCst)).unwrap());
        TextLayer::with(text.into(), Corner::Tl, clock, B, 1.0, raster, now)
    }

    #[test]
    fn redraws_once_per_second_only_with_the_clock() {
        let (secs, draws) = (Arc::new(AtomicU32::new(1)), Arc::new(AtomicU32::new(0)));
        let mut l = layer("x", true, secs.clone(), draws.clone());
        for _ in 0..100 {
            assert!(l.tick(0).is_some());
        }
        assert_eq!(draws.load(SeqCst), 1, "same second: one raster");
        assert!(!l.redraw(0));
        secs.store(2, SeqCst);
        assert!(l.redraw(0));
        l.tick(0);
        assert_eq!(draws.load(SeqCst), 2);
        let (secs, draws) = (Arc::new(AtomicU32::new(1)), Arc::new(AtomicU32::new(0)));
        let mut l = layer("x", false, secs.clone(), draws.clone());
        l.tick(0);
        secs.store(9, SeqCst);
        assert!(!l.redraw(0), "no clock: never again");
    }

    #[test]
    fn placed_in_the_corner_with_outline() {
        let mut l = layer("x", false, Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
        let (c, x, y) = l.tick(0).unwrap();
        assert_eq!((c.w, c.h, x, y), (6, 6, 16, 16));
        assert_eq!(c.px[0..4], [0, 0, 0, 255], "diagonal neighbour is outline");
        let i = (6 + 1) * 4; // row 1, col 1: glyph
        assert_eq!(c.px[i..i + 4], [255, 255, 255, 255], "text is white");
        let o = 6 * 4; // row 1, col 0: outline only
        assert_eq!(c.px[o..o + 4], [0, 0, 0, 255], "outline is dark");
    }

    #[test]
    #[cfg(windows)]
    #[ignore = "uses real GDI (opens no window)"]
    fn gdi_text_smoke() {
        for s in ["Live 14:03:09", "Xin chào thế giới", "你好，世界", "مرحبا بالعالم", "🙂 ok"] {
            let (w, h, cov) = gdi_coverage(s, 18).expect(s);
            assert!(w > 0 && h > 0 && cov.iter().any(|&v| v > 0), "{s}");
        }
    }
}
