//! The Slint side of the per-recording hooks: `recorder::app::session_hooks` with the status-line camera reporter.

use super::overlay::webcam::fail_to_status;
use crate::App;
use recorder::app::session_hooks as hooks;
use recorder::control::policy::Origin;
use recorder::settings::Settings;

pub use hooks::{exit, paused};

/// A recording has started (UI thread). `s.source` is what this recording captures.
pub fn started(ui: &App, s: &Settings, origin: Origin) {
    hooks::started(s, origin, fail_to_status(ui));
}

/// The recording has stopped (UI thread).
pub fn stopped(_ui: &App) {
    hooks::stopped();
}

/// Resume (UI thread): the overlay of this recording starts again; nothing after the final stop.
pub fn resumed(ui: &App) {
    hooks::resumed(fail_to_status(ui));
}
