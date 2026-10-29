//! Per-recording start/stop hooks (overlays, webcam, meter); the feature tasks fill them in.

use crate::App;
use recorder::control::policy::Origin;
use recorder::settings::Settings;

/// A recording has started (UI thread).
pub fn started(_ui: &App, _s: &Settings, _origin: Origin) {}

/// The recording has stopped (UI thread).
pub fn stopped(_ui: &App) {}
