//! Per-recording start/stop hooks (overlays, webcam, meter); the feature tasks fill them in.

use crate::App;
use recorder::control::policy::Origin;
use recorder::settings::Settings;

/// A recording has started (UI thread).
pub fn started(_ui: &App, s: &Settings, origin: Origin) {
    // the area outline: user Area recordings only (agents and meetings record Fullscreen)
    if let (Origin::User, recorder::settings::RecordMode::Area, Some(a)) = (origin, s.record_mode, &s.area) {
        if let Some((_, _, r)) = super::area_select::saved_rect(a) {
            if !super::area_select::show_outline(r) {
                eprintln!("area outline: cannot be excluded from capture; not shown");
            }
        }
    }
}

/// The recording has stopped (UI thread).
pub fn stopped(_ui: &App) {
    super::area_select::hide_outline();
}
