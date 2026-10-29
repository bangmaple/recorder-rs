//! Capture helpers shared by the overlays, the selectors and screenshots.

pub mod area;
pub mod clicks;
pub mod dshow;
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
