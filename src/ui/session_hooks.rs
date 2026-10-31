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
pub fn started(ui: &App, s: &Settings, origin: Origin) {
    stop_overlay();
    overlay::webcam::stop_preview(); // one camera user at a time; the recording wins
    // the area outline: user Area recordings only (agents and meetings record Fullscreen)
    if let (Origin::User, recorder::settings::RecordMode::Area, Some(a)) = (origin, s.record_mode, &s.area) {
        if let Some((_, _, r)) = super::area_select::saved_rect(a) {
            if !super::area_select::show_outline(r) {
                eprintln!("area outline: cannot be excluded from capture; not shown");
            }
        }
    }
    let bounds = overlay::bounds_of(&s.source).unwrap_or_default();
    if let Some(cfg) = overlay::cfg_for(s, origin, bounds, overlay::scale(bounds)) {
        HOST.with(|h| *h.borrow_mut() = Some(overlay::start(cfg, overlay::webcam::fail_to_status(ui))));
    }
}

/// The recording has stopped (UI thread).
pub fn stopped(_ui: &App) {
    super::area_select::hide_outline();
    stop_overlay();
}

/// App exit (UI thread, after the event loop): the camera goes off and a running camera lookup is cancelled.
pub fn exit() {
    overlay::webcam::EXITING.store(true, std::sync::atomic::Ordering::SeqCst);
    overlay::webcam::stop_preview();
    stop_overlay();
}

fn stop_overlay() {
    if let Some(h) = HOST.with(|h| h.borrow_mut().take()) {
        h.stop();
    }
}
