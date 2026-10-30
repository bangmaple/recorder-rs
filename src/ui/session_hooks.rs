//! Per-recording start/stop hooks (overlays, webcam, meter); the feature tasks fill them in.

use super::overlay::{self, OverlayHost};
use crate::App;
use recorder::control::policy::Origin;
use recorder::settings::Settings;
use std::cell::RefCell;

thread_local! {
    static HOST: RefCell<Option<OverlayHost>> = const { RefCell::new(None) };
}

/// A recording has started (UI thread). `s.source` is what this recording captures.
pub fn started(_ui: &App, s: &Settings, origin: Origin) {
    stop_overlay();
    let bounds = overlay::bounds_of(&s.source).unwrap_or_default();
    if let Some(cfg) = overlay::cfg_for(s, origin, bounds, overlay::scale(bounds)) {
        HOST.with(|h| *h.borrow_mut() = Some(overlay::start(cfg)));
    }
}

/// The recording has stopped (UI thread).
pub fn stopped(_ui: &App) {
    stop_overlay();
}

fn stop_overlay() {
    if let Some(h) = HOST.with(|h| h.borrow_mut().take()) {
        h.stop();
    }
}
