//! Pixel helpers shared by the overlay and screenshot code (T3, T11).

use super::RectPx;
use crate::settings::Corner;

/// Premultiplied BGRA, row-major, `w * h * 4` bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Canvas {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

impl Canvas {
    pub fn new(w: u32, h: u32) -> Canvas {
        Canvas { w, h, px: vec![0; (w * h * 4) as usize] }
    }
}

/// Straight BGRA to premultiplied BGRA.
pub fn premultiply(bgra: [u8; 4]) -> [u8; 4] {
    let a = bgra[3] as u32;
    let m = |c: u8| ((c as u32 * a + 127) / 255) as u8;
    [m(bgra[0]), m(bgra[1]), m(bgra[2]), bgra[3]]
}

/// Source-over of a premultiplied colour at `cov` (0..=1) coverage.
fn blend(dst: &mut [u8], src: [u8; 4], cov: f32) {
    if cov <= 0.0 {
        return;
    }
    let sa = src[3] as f32 * cov / 255.0;
    for i in 0..4 {
        dst[i] = (src[i] as f32 * cov + dst[i] as f32 * (1.0 - sa)).round().clamp(0.0, 255.0) as u8;
    }
}

/// Calls `f(index, distance from (cx, cy))` for every pixel centre within `reach` of the centre.
fn each_near(c: &mut Canvas, cx: f32, cy: f32, reach: f32, mut f: impl FnMut(&mut [u8], f32)) {
    let x0 = (cx - reach).floor().max(0.0) as u32;
    let y0 = (cy - reach).floor().max(0.0) as u32;
    let x1 = ((cx + reach).ceil().max(0.0) as u32).min(c.w);
    let y1 = ((cy + reach).ceil().max(0.0) as u32).min(c.h);
    for y in y0..y1 {
        for x in x0..x1 {
            let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
            let i = ((y * c.w + x) * 4) as usize;
            f(&mut c.px[i..i + 4], d);
        }
    }
}

/// Anti-aliased filled circle; `bgra` is straight (not premultiplied).
pub fn draw_disc(c: &mut Canvas, cx: f32, cy: f32, r: f32, bgra: [u8; 4]) {
    let p = premultiply(bgra);
    each_near(c, cx, cy, r + 1.0, |px, d| blend(px, p, (r + 0.5 - d).clamp(0.0, 1.0)));
}

/// Anti-aliased ring of `width` centred on radius `r`; `bgra` is straight.
pub fn draw_ring(c: &mut Canvas, cx: f32, cy: f32, r: f32, width: f32, bgra: [u8; 4]) {
    let p = premultiply(bgra);
    each_near(c, cx, cy, r + width / 2.0 + 1.0, |px, d| blend(px, p, (width / 2.0 + 0.5 - (d - r).abs()).clamp(0.0, 1.0)));
}

/// `size * size` coverage mask (0..=255) of the inscribed circle.
pub fn circle_mask(size: u32) -> Vec<u8> {
    let r = size as f32 / 2.0;
    let mut m = Vec::with_capacity((size * size) as usize);
    for y in 0..size {
        for x in 0..size {
            let d = ((x as f32 + 0.5 - r).powi(2) + (y as f32 + 0.5 - r).powi(2)).sqrt();
            m.push(((r + 0.5 - d).clamp(0.0, 1.0) * 255.0).round() as u8);
        }
    }
    m
}

/// Draws premultiplied `src` (`sw * sh`) at (x, y) over `dst`, scaled by an optional `sw * sh` mask; `mirror` flips
/// the columns. Clipped to `dst`.
#[allow(clippy::too_many_arguments)]
pub fn blit_mask(dst: &mut Canvas, src: &[u8], sw: u32, sh: u32, mask: Option<&[u8]>, x: i32, y: i32, mirror: bool) {
    for sy in 0..sh {
        let dy = y + sy as i32;
        if dy < 0 || dy >= dst.h as i32 {
            continue;
        }
        for sx in 0..sw {
            let dx = x + sx as i32;
            if dx < 0 || dx >= dst.w as i32 {
                continue;
            }
            let from = if mirror { sw - 1 - sx } else { sx };
            let si = ((sy * sw + from) * 4) as usize;
            let cov = mask.map_or(1.0, |m| m[(sy * sw + sx) as usize] as f32 / 255.0);
            let di = ((dy as u32 * dst.w + dx as u32) * 4) as usize;
            blend(&mut dst.px[di..di + 4], [src[si], src[si + 1], src[si + 2], src[si + 3]], cov);
        }
    }
}

/// Top-left of a `w * h` box in `corner` of `bounds`, `margin` px in; kept inside `bounds` where it fits.
pub fn place_corner(corner: Corner, bounds: RectPx, w: u32, h: u32, margin: u32) -> (i32, i32) {
    let (w, h, m) = (w as i32, h as i32, margin as i32);
    let left = matches!(corner, Corner::Tl | Corner::Bl);
    let top = matches!(corner, Corner::Tl | Corner::Tr);
    let x = if left { bounds.x + m } else { bounds.x + bounds.w - w - m };
    let y = if top { bounds.y + m } else { bounds.y + bounds.h - h - m };
    (x.clamp(bounds.x, bounds.x.max(bounds.x + bounds.w - w)), y.clamp(bounds.y, bounds.y.max(bounds.y + bounds.h - h)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha(c: &Canvas, x: u32, y: u32) -> u8 {
        c.px[((y * c.w + x) * 4 + 3) as usize]
    }

    #[test]
    fn disc_and_ring_coverage() {
        let mut c = Canvas::new(40, 40);
        draw_disc(&mut c, 20.0, 20.0, 8.0, [0, 0, 255, 255]);
        assert_eq!(&c.px[((20 * 40 + 20) * 4) as usize..][..4], &[0, 0, 255, 255]);
        assert_eq!(alpha(&c, 20, 30), 0);
        assert_eq!(alpha(&c, 0, 0), 0);
        let mut h = Canvas::new(40, 40);
        draw_disc(&mut h, 20.0, 20.0, 8.0, [200, 100, 50, 128]);
        assert_eq!(&h.px[((20 * 40 + 20) * 4) as usize..][..4], &premultiply([200, 100, 50, 128]));
        let mut r = Canvas::new(40, 40);
        draw_ring(&mut r, 20.0, 20.0, 10.0, 2.0, [255, 255, 255, 255]);
        assert_eq!(alpha(&r, 20, 20), 0, "ring is hollow");
        assert!(alpha(&r, 30, 20) >= 250, "on the ring");
        assert_eq!(alpha(&r, 36, 20), 0, "outside");
    }

    #[test]
    fn circle_mask_symmetry_and_edges() {
        let n = 21;
        let m = circle_mask(n);
        assert_eq!(m.len(), (n * n) as usize);
        assert_eq!(m[(10 * n + 10) as usize], 255);
        assert_eq!(m[0], 0);
        for y in 0..n {
            for x in 0..n {
                let v = m[(y * n + x) as usize];
                assert_eq!(v, m[(y * n + (n - 1 - x)) as usize]);
                assert_eq!(v, m[((n - 1 - y) * n + x) as usize]);
                assert_eq!(v, m[(x * n + y) as usize]);
            }
        }
    }

    #[test]
    fn blit_mask_mirror_flips_columns() {
        let src: Vec<u8> = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]].concat();
        let mut a = Canvas::new(3, 1);
        blit_mask(&mut a, &src, 3, 1, None, 0, 0, false);
        assert_eq!(a.px, src);
        let mut b = Canvas::new(3, 1);
        blit_mask(&mut b, &src, 3, 1, None, 0, 0, true);
        assert_eq!(b.px, [[0, 0, 255, 255], [0, 255, 0, 255], [255, 0, 0, 255]].concat());
        let mut c = Canvas::new(3, 1);
        blit_mask(&mut c, &src, 3, 1, Some(&[0, 255, 0]), 0, 0, false);
        assert_eq!(c.px, [[0, 0, 0, 0], [0, 255, 0, 255], [0, 0, 0, 0]].concat());
        let mut d = Canvas::new(3, 1);
        blit_mask(&mut d, &src, 3, 1, None, -2, 0, false);
        assert_eq!(&d.px[..4], &[0, 0, 255, 255], "clipped left");
    }

    #[test]
    fn place_corner_all_four_with_margin_and_area_clamp() {
        let b = RectPx { x: 100, y: 50, w: 800, h: 600 };
        assert_eq!(place_corner(Corner::Tl, b, 100, 40, 16), (116, 66));
        assert_eq!(place_corner(Corner::Tr, b, 100, 40, 16), (784, 66));
        assert_eq!(place_corner(Corner::Bl, b, 100, 40, 16), (116, 594));
        assert_eq!(place_corner(Corner::Br, b, 100, 40, 16), (784, 594));
        let small = RectPx { x: 10, y: 10, w: 50, h: 30 };
        assert_eq!(place_corner(Corner::Br, small, 40, 20, 16), (10, 10), "no room for the margin: kept inside the bounds");
        assert_eq!(place_corner(Corner::Br, small, 200, 200, 16), (10, 10), "too big: pinned to the top-left");
    }

    #[test]
    fn place_corner_mixed_dpi() {
        // a 150 % monitor left of the primary: physical px, negative origin; sizes already scaled by 1.5
        let b = RectPx { x: -2880, y: -200, w: 2880, h: 1620 };
        let s = 1.5f32;
        let (w, h, m) = ((160.0 * s) as u32, (90.0 * s) as u32, (16.0 * s) as u32);
        assert_eq!(place_corner(Corner::Tl, b, w, h, m), (-2856, -176));
        assert_eq!(place_corner(Corner::Br, b, w, h, m), (-2880 + 2880 - 240 - 24, -200 + 1620 - 135 - 24));
    }
}
