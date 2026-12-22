//! UI glue for the generated `App`: each module owns one page's state and callbacks; `main.rs` only wires them.

mod area_select;
mod consent;
mod device;
mod dialogs;
pub mod editor;
pub mod export;
pub mod games;
mod hotkey;
#[cfg(unix)]
pub mod local_ctl;
pub mod i18n;
pub mod indicator;
pub mod mcp;
pub mod meeting;
mod output;
mod overlay;
pub mod preview;
pub mod record;
pub mod screenshot;
pub mod session_hooks;
pub mod settings;
pub mod source;
pub mod update;
mod transcript;
pub mod ui_caps;
pub mod videos;
pub mod visible;
mod window_pick;

use crate::App;
use recorder::platform::clipboard;
use slint::{ComponentHandle, SharedString};
use std::cell::Cell;

/// Exit path: the Area outline must not outlive the event loop.
pub fn hide_outline_at_exit() {
    area_select::hide_outline();
}

/// Closing the main window ends the app: the event loop must quit even while another window (the recording
/// indicator) is open, so shutdown stops the recording and hides the strip.
pub fn on_main_close(quit: impl FnOnce()) -> slint::CloseRequestResponse {
    quit();
    slint::CloseRequestResponse::HideWindow
}

pub use recorder::app::errlog::{record_exit_failure, record_next_start_message, startup_status, take_exit_failure};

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
    let mut cmd = std::process::Command::new("ffmpeg");
    cmd.arg("-version");
    let out = recorder::platform::process::no_window(&mut cmd).output();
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
    fn closing_the_main_window_quits_the_event_loop() {
        let mut quits = 0;
        assert_eq!(on_main_close(|| quits += 1), slint::CloseRequestResponse::HideWindow);
        assert_eq!(quits, 1);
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
/// Closures posted with `upgrade_in_event_loop` are queued; a test runs them on its own thread with `pump`.
#[cfg(test)]
pub mod test_support {
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{EventLoopProxy, Platform, WindowAdapter};
    use std::rc::Rc;
    use std::sync::{Mutex, MutexGuard};

    type Job = Box<dyn FnOnce() + Send>;
    static QUEUE: Mutex<Vec<Job>> = Mutex::new(Vec::new());
    static PUMP: Mutex<()> = Mutex::new(());
    static LANG: Mutex<()> = Mutex::new(());
    static OVERLAY: Mutex<()> = Mutex::new(());

    struct Headless;
    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
        }
        // Slint keeps the proxy process-wide but the platform per thread: hand it out once, or every later
        // test thread's `set_platform` fails with AlreadySet.
        fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
            static GIVEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            (!GIVEN.swap(true, std::sync::atomic::Ordering::SeqCst)).then(|| Box::new(Proxy) as Box<dyn EventLoopProxy>)
        }
    }

    struct Proxy;
    impl EventLoopProxy for Proxy {
        fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
            Ok(())
        }
        fn invoke_from_event_loop(&self, f: Job) -> Result<(), slint::EventLoopError> {
            QUEUE.lock().unwrap_or_else(|e| e.into_inner()).push(f);
            Ok(())
        }
    }

    /// Installs the headless platform once per process (later calls are ignored).
    pub fn install_platform() {
        let _ = slint::platform::set_platform(Box::new(Headless));
    }

    /// Held by tests that `pump`: the queue is shared, and a closure for another thread's `App` is a no-op
    /// there (its `Weak` does not upgrade), so two pumping tests at once could eat each other's work.
    pub fn pump_lock() -> MutexGuard<'static, ()> {
        PUMP.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Held by tests that can apply a language (`wire_at`, `settings_changed`, `apply_language`): the language and the
    /// bundled slint translation are process-wide, so two such tests at once see each other's pick.
    pub fn lang_lock() -> MutexGuard<'static, ()> {
        LANG.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Held by tests that can start a real overlay worker: `overlay::running()` reads a process-wide count.
    pub fn overlay_lock() -> MutexGuard<'static, ()> {
        OVERLAY.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs every queued closure on this thread (the test's UI thread).
    pub fn pump() {
        let jobs = std::mem::take(&mut *QUEUE.lock().unwrap_or_else(|e| e.into_inner()));
        for j in jobs {
            j();
        }
    }
}
