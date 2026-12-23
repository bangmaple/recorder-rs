//! The arithmetic of the macOS capture adapters, compiled on every OS so that the Linux and Windows gates test it.
use crate::capture::RectPx;

pub const MIC_DENIED: &str = "Microphone access is off: allow it in System Settings > Privacy & Security > Microphone"; // tr

/// `channels` of float sound (`planar`: one plane after the other, else interleaved) as interleaved stereo: mono is
/// doubled, further channels are left out.
pub fn stereo(data: &[f32], channels: usize, planar: bool) -> Vec<f32> {
    if channels == 0 {
        return Vec::new();
    }
    let frames = data.len() / channels;
    let right = usize::from(channels > 1);
    let at = |frame: usize, ch: usize| data[if planar { ch * frames + frame } else { frame * channels + ch }];
    (0..frames).flat_map(|f| [at(f, 0), at(f, right)]).collect()
}

/// A display's rect in desktop pixels and its pixels per point, from its place and size in points and the pixel width
/// of its mode. Each display is scaled by its own factor: areas are only ever compared with their own display.
pub fn display_px(origin: (f64, f64), size: (f64, f64), pixel_width: usize) -> (RectPx, f64) {
    let scale = if pixel_width > 0 && size.0 > 0. { pixel_width as f64 / size.0 } else { 1.0 };
    let px = |v: f64| (v * scale).round() as i32;
    (RectPx { x: px(origin.0), y: px(origin.1), w: px(size.0), h: px(size.1) }, scale)
}

/// What `SCStreamConfiguration` needs for an area: `sourceRect` in points of the display, and the video size in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SourceRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub out: (u32, u32),
}

/// `crop` is left, top, right, bottom in pixels of a `display` (`capture::area::crop_for`); `None` under 2x2.
pub fn source_rect(crop: [u32; 4], display: (u32, u32), scale: f64) -> Option<SourceRect> {
    let [l, t, r, b] = crop;
    let side = |all: u32, a: u32, b: u32| all.checked_sub(a.checked_add(b)?).map(|v| v & !1).filter(|&v| v >= 2);
    let (w, h) = (side(display.0, l, r)?, side(display.1, t, b)?);
    let pt = |v: u32| f64::from(v) / scale;
    Some(SourceRect { x: pt(l), y: pt(t), w: pt(w), h: pt(h), out: (w, h) })
}

/// From `AVAuthorizationStatus`: restricted and denied record silence, so they are refused up front.
pub fn mic_access(status: i64) -> Result<(), &'static str> {
    if matches!(status, 1 | 2) { Err(MIC_DENIED) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_becomes_interleaved_stereo() {
        // ScreenCaptureKit: one plane per channel, left first
        assert_eq!(stereo(&[1., 2., 3., 4.], 2, true), [1., 3., 2., 4.]);
        // the microphone: mono, the same in both ears
        assert_eq!(stereo(&[1., 2.], 1, false), [1., 1., 2., 2.]);
        assert_eq!(stereo(&[1., 2., 3., 4.], 2, false), [1., 2., 3., 4.]);
        // more than two channels: the first two, both layouts
        assert_eq!(stereo(&[1., 2., 3., 4., 5., 6.], 3, false), [1., 2., 4., 5.]);
        assert_eq!(stereo(&[1., 2., 3., 4., 5., 6.], 3, true), [1., 3., 2., 4.]);
        // a torn block loses its tail, never panics
        assert_eq!(stereo(&[1., 2., 3.], 2, false), [1., 2.]);
        assert!(stereo(&[1.], 0, false).is_empty());
    }

    #[test]
    fn a_display_is_measured_in_its_own_pixels() {
        // a Retina display left of the main one: 1920x1200 points, 3840 pixels wide
        let d = display_px((-1920., 0.), (1920., 1200.), 3840);
        assert_eq!(d, (RectPx { x: -3840, y: 0, w: 3840, h: 2400 }, 2.0));
        // a mode that reports no pixel width counts as 1:1
        assert_eq!(display_px((0., 0.), (800., 600.), 0), (RectPx { x: 0, y: 0, w: 800, h: 600 }, 1.0));
    }

    #[test]
    fn an_area_becomes_a_source_rect_in_points_and_an_even_video() {
        let r = source_rect([100, 50, 2460, 1630], (3840, 2400), 2.0).unwrap();
        assert_eq!(r, SourceRect { x: 50., y: 25., w: 640., h: 360., out: (1280, 720) });
        // odd sides lose a pixel, and the rect shrinks with them so that nothing is scaled
        let r = source_rect([0, 0, 3840 - 301, 2400 - 201], (3840, 2400), 2.0).unwrap();
        assert_eq!((r.w, r.h, r.out), (150., 100., (300, 200)));
        assert!(source_rect([2000, 0, 2000, 0], (3840, 2400), 2.0).is_none(), "nothing left");
        assert!(source_rect([3839, 0, 0, 0], (3840, 2400), 2.0).is_none(), "one pixel is no video");
    }

    #[test]
    fn a_refused_microphone_is_an_error_before_anything_records() {
        // AVAuthorizationStatus: 0 not asked yet (starting asks), 1 restricted, 2 denied, 3 allowed
        assert_eq!(mic_access(0), Ok(()));
        assert_eq!(mic_access(3), Ok(()));
        assert_eq!(mic_access(1), Err(MIC_DENIED));
        assert_eq!(mic_access(2), Err(MIC_DENIED));
    }
}
