//! Per-recording start/stop hooks (overlays, webcam, meter); the feature tasks fill them in.

use crate::app::area_select;
use crate::app::overlay::{self, webcam, OverlayHost};
use crate::control::policy::Origin;
use crate::settings::Settings;
use std::cell::RefCell;

thread_local! {
    static HOST: RefCell<Option<OverlayHost>> = const { RefCell::new(None) };
    /// The overlay config of the running recording, kept so resume can restart it.
    static CFG: RefCell<Option<overlay::OverlayCfg>> = const { RefCell::new(None) };
}

/// A recording has started (UI thread). `s.source` is what this recording captures.
pub fn started(s: &Settings, origin: Origin, fail: webcam::Fail) {
    stop_overlay();
    webcam::stop_preview(); // one camera user at a time; the recording wins
    // the area outline: user Area recordings only (agents and meetings record Fullscreen)
    if let (Origin::User, crate::settings::RecordMode::Area, Some(a)) = (origin, s.record_mode, &s.area) {
        if let Some((_, _, r)) = area_select::saved_rect(a) {
            if !area_select::show_outline(r) {
                eprintln!("area outline: cannot be excluded from capture; not shown");
            }
        }
    }
    let bounds = overlay::bounds_of(&s.source).unwrap_or_default();
    let cfg = overlay::cfg_for(s, origin, bounds, overlay::scale(bounds));
    CFG.with(|c| *c.borrow_mut() = cfg.clone());
    if let Some(cfg) = cfg {
        HOST.with(|h| *h.borrow_mut() = Some(overlay::start(cfg, fail)));
    }
}

/// The recording has stopped (UI thread).
pub fn stopped() {
    CFG.with(|c| c.borrow_mut().take());
    area_select::hide_outline();
    stop_overlay();
}

/// App exit (UI thread, after the event loop): the camera goes off and a running camera lookup is cancelled.
pub fn exit() {
    webcam::EXITING.store(true, std::sync::atomic::Ordering::SeqCst);
    webcam::stop_preview();
    stop_overlay();
}

fn stop_overlay() {
    if let Some(h) = HOST.with(|h| h.borrow_mut().take()) {
        h.stop();
    }
}

/// Pause (UI thread): the whole overlay stops, so the camera is off (privacy); nothing is recorded meanwhile anyway.
pub fn paused() {
    stop_overlay();
}

/// Resume (UI thread): the overlay of this recording starts again; nothing after the final stop.
pub fn resumed(fail: webcam::Fail) {
    if let Some(cfg) = CFG.with(|c| c.borrow().clone()) {
        stop_overlay();
        HOST.with(|h| *h.borrow_mut() = Some(overlay::start(cfg, fail)));
    }
}
