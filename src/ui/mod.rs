//! UI glue for the generated `App`: each module owns one page's state and callbacks; `main.rs` only wires them.

mod dialogs;
pub mod editor;
mod errlog;
pub mod export;
mod output;
pub mod preview;
pub mod record;
pub mod settings;
pub mod videos;

use crate::App;
use recorder::engine::CREATE_NO_WINDOW;
use slint::{ComponentHandle, SharedString};
use std::cell::Cell;
use std::os::windows::process::CommandExt;

pub use errlog::{record_exit_failure, startup_status, take_exit_failure};

thread_local! {
    /// Bumped by every status change (UI thread), so a late async result can tell its request is stale.
    static STATUS_GEN: Cell<u64> = const { Cell::new(0) };
}

fn bump_status_generation() {
    STATUS_GEN.with(|g| g.set(g.get() + 1));
}

fn status_generation() -> u64 {
    STATUS_GEN.with(Cell::get)
}

/// Runs `apply` (a late async result, e.g. a shell error) only if no status was set since `generation` was read.
fn apply_if_status_unchanged_since(generation: u64, apply: impl FnOnce()) {
    if status_generation() == generation {
        apply();
    }
}

pub fn set_status(ui: &App, s: impl Into<SharedString>) {
    bump_status_generation();
    ui.set_status(s.into());
}

/// First line of `ffmpeg -version`; blank output counts as not found.
fn version_line(stdout: &str) -> String {
    stdout.lines().next().map(str::trim).filter(|l| !l.is_empty()).unwrap_or("ffmpeg not found").to_string()
}

fn ffmpeg_version() -> String {
    let out = std::process::Command::new("ffmpeg").arg("-version").creation_flags(CREATE_NO_WINDOW).output();
    match out {
        Ok(o) if o.status.success() => version_line(&String::from_utf8_lossy(&o.stdout)),
        _ => "ffmpeg not found".to_string(),
    }
}

/// `ffmpeg -version` once, off the UI thread (About page).
pub fn show_ffmpeg_version(ui: &App) {
    let weak = ui.as_weak();
    let spawned = std::thread::Builder::new().name("ffmpeg-version".into()).spawn(move || {
        let v = ffmpeg_version();
        let _ = weak.upgrade_in_event_loop(move |ui| ui.set_ffmpeg_version(v.into()));
    });
    if spawned.is_err() {
        ui.set_ffmpeg_version("ffmpeg not found".into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_line_takes_first_line_or_reports_missing() {
        assert_eq!(version_line("ffmpeg version 7.1 Copyright\nbuilt with gcc\n"), "ffmpeg version 7.1 Copyright");
        assert_eq!(version_line(""), "ffmpeg not found");
        assert_eq!(version_line("\n\nx"), "ffmpeg not found");
    }

    #[test]
    fn a_status_change_invalidates_earlier_requests() {
        let at_request = status_generation();
        let mut applied = 0;
        apply_if_status_unchanged_since(at_request, || applied += 1);
        assert_eq!(applied, 1, "status untouched: the late error is shown");
        bump_status_generation(); // what set_status does
        apply_if_status_unchanged_since(at_request, || applied += 1);
        assert_eq!(applied, 1, "a newer status must not be overwritten");
        apply_if_status_unchanged_since(status_generation(), || applied += 1);
        assert_eq!(applied, 2);
    }
}

/// Offscreen platform for unit tests that create an `App`: no window is shown and there is no event loop.
#[cfg(test)]
pub mod test_support {
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};
    use std::rc::Rc;

    struct Headless;
    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
        }
    }

    /// Installs the headless platform once per process (later calls are ignored).
    pub fn install_platform() {
        let _ = slint::platform::set_platform(Box::new(Headless));
    }
}
