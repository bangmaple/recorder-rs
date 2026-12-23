//! Window recording where ffmpeg cannot create a Direct3D 11 device (no usable GPU driver, so no `gfxcapture`): our own
//! Windows.Graphics.Capture on a hardware device, else on WARP (software), feeding ffmpeg through the frame pipe. GDI
//! reads a window's own surface, which lacks what XAML/DirectComposition draws (black bars in Notepad).
use super::CaptureSource;
use crate::capture::pacer::{Frame, PixFmt};
use crate::settings::Settings;
use std::time::{Duration, Instant};

#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::window_source;

/// The window our capture records instead of ffmpeg: a window recording (not a game) when Direct3D capture in ffmpeg
/// does not work. `works` is only asked for such a recording.
pub fn own_capture_window(s: &Settings, works: &dyn Fn() -> bool) -> Option<u64> {
    match (&s.source, &s.game) {
        (CaptureSource::Window { hwnd }, None) if !works() => Some(*hwnd),
        _ => None,
    }
}

/// The top-left `size` of a mapped BGRA picture (rows `pitch` bytes apart) as a tightly packed frame. `None` when `data`
/// is too short for it.
pub fn packed_frame(data: &[u8], pitch: usize, size: (u32, u32)) -> Option<Frame> {
    let (row, h) = (size.0 as usize * 4, size.1 as usize);
    if row == 0 || h == 0 || pitch < row || data.len() < pitch * (h - 1) + row {
        return None;
    }
    let mut packed = Vec::with_capacity(row * h);
    for y in 0..h {
        packed.extend_from_slice(&data[y * pitch..y * pitch + row]);
    }
    // the alpha of a window picture (transparent rounded corners) means nothing to the encoder
    Some(Frame { w: size.0, h: size.1, stride: row, format: PixFmt::Bgrx, data: packed })
}

/// Lets a read through at most once per frame of the recording: a window redraws at the display's rate, and copying a
/// picture to system memory is the dear part.
pub struct Throttle {
    every: Duration,
    due: Instant,
}

impl Throttle {
    pub fn new(fps: u32, now: Instant) -> Throttle {
        Throttle { every: Duration::from_secs(1) / fps.max(1), due: now }
    }

    pub fn ready(&mut self, now: Instant) -> bool {
        if now < self.due {
            return false;
        }
        // keeps the phase; after a quiet spell it starts over instead of catching up
        let next = self.due + self.every;
        self.due = if next > now { next } else { now + self.every };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_capture_only_for_a_window_without_direct3d_in_ffmpeg() {
        let s = |source| Settings { source, ..Settings::default() };
        let window = s(CaptureSource::Window { hwnd: 42 });
        assert_eq!(own_capture_window(&window, &|| false), Some(42));
        assert_eq!(own_capture_window(&window, &|| true), None);
        assert_eq!(own_capture_window(&s(CaptureSource::Fullscreen), &|| panic!("not asked")), None);
        let game = Settings { game: Some(crate::settings::GameCapture { hwnd: 42, window: false, monitor_idx: 0, out_size: None }), ..window };
        assert_eq!(own_capture_window(&game, &|| panic!("not asked")), None);
    }

    #[test]
    fn a_picture_is_read_at_the_recording_rate_not_the_display_rate() {
        let t0 = Instant::now();
        let mut th = Throttle::new(30, t0);
        // a 144 Hz display for one second
        let reads = (0..144).filter(|i| th.ready(t0 + Duration::from_secs(1) * *i / 144)).count();
        assert!((29..=31).contains(&reads), "{reads}");
        assert!(th.ready(t0 + Duration::from_secs(5)));
        assert!(!th.ready(t0 + Duration::from_secs(5)), "no burst after a quiet spell");
    }

    #[test]
    fn mapped_rows_are_packed_and_cropped() {
        // 3 px wide rows (12 bytes) padded to a pitch of 16; take 2x2
        let data: Vec<u8> = (0..32).collect();
        let f = packed_frame(&data, 16, (2, 2)).unwrap();
        assert_eq!((f.w, f.h, f.stride, f.format), (2, 2, 8, PixFmt::Bgrx));
        assert_eq!(f.data, [0, 1, 2, 3, 4, 5, 6, 7, 16, 17, 18, 19, 20, 21, 22, 23]);
        assert!(packed_frame(&data, 16, (2, 3)).is_none());
        assert!(packed_frame(&data, 16, (0, 2)).is_none());
    }
}
