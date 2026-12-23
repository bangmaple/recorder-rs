//! Capture helpers shared by the overlays, the selectors and screenshots.

pub mod area;
pub mod clicks;
pub mod dshow;
pub mod mkv;
pub mod pacer;
pub mod pixels;
pub mod screenshot;
pub mod text;
pub mod webcam;
pub mod windows;

/// A rectangle in physical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RectPx {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[cfg(test)]
mod tests {
    /// Off Windows the desktop-facing calls answer with the neutral value, exactly what the UI importers get.
    #[cfg(not(windows))]
    #[test]
    fn stub_window_list_is_empty_on_non_windows() {
        use super::windows::{blocks_capture, find, is_window, pickable, RealWindows, WindowSource};
        // the Mac does list its windows (tests/macos_capture.rs)
        if !cfg!(target_os = "macos") {
            assert!(RealWindows.list().is_empty());
            assert!(pickable(RealWindows.list(), None).is_empty());
            assert_eq!(find(&RealWindows, "any.exe"), None);
            assert!(!is_window(0) && !is_window(1) && !is_window(u64::MAX), "no handle names a window here");
        }
        assert_eq!(blocks_capture(1), None);
        // the Mac lists its displays while they are awake, so nothing is asserted there
        assert!(cfg!(target_os = "macos") || super::area::monitors().is_empty());
        let shot = super::screenshot::capture_rect(super::RectPx { x: 0, y: 0, w: 64, h: 64 });
        assert_eq!(shot, Err(crate::i18n::tr(crate::engine::video_input::NO_CAPTURE_BACKEND).into_owned()));
    }
}
