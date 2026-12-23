//! The attached displays, from Quartz Display Services (no permission needed).
use super::pure::display_px;
use crate::capture::area::Monitor;
use objc2_core_graphics::{CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayMode, CGGetActiveDisplayList, CGMainDisplayID};

/// Rect in desktop pixels and pixels per point of the display `id`.
pub fn geometry(id: u32) -> (crate::capture::RectPx, f64) {
    let b = CGDisplayBounds(id);
    let mode = CGDisplayCopyDisplayMode(id);
    let width = CGDisplayMode::pixel_width(mode.as_deref());
    display_px((b.origin.x, b.origin.y), (b.size.width, b.size.height), width)
}

/// The display with the menu bar: what "full screen" records.
pub fn main_id() -> u32 {
    CGMainDisplayID()
}

/// Every active display; `handle` is its `CGDirectDisplayID` (which gpui's `DisplayId` is too).
pub fn monitors() -> Vec<Monitor> {
    let mut ids = [0u32; 16];
    let mut n = 0u32;
    // SAFETY: `ids` holds the 16 entries the call may write, `n` the count.
    let r = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) };
    if r.0 != 0 {
        return Vec::new();
    }
    ids.iter().take(n as usize).map(|&id| Monitor { name: format!("display-{id}"), rect: geometry(id).0, handle: u64::from(id) }).collect()
}
