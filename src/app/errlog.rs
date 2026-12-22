//! `%APPDATA%/recorder-rs/errors.log` and the "exit-save failed" marker that surfaces the failure at the next start.
//! When the settings folder cannot be written (the likely reason a save failed), the temp folder is the fallback.

use crate::platform::paths;
use crate::settings::Settings;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const ERRORS_LOG: &str = "errors.log";
/// Left by a failed exit-save; the next start shows its text once and removes it.
const EXIT_SAVE_MARKER: &str = "exit-save-failed";

/// The temp-folder file names for the app folder `name`: the error log and the exit-save marker.
fn fallback_names(name: &str) -> (String, String) {
    (format!("{name}-errors.log"), format!("{name}-exit-save-failed"))
}

/// The per-user app folder that holds settings.json.
fn app_dir() -> PathBuf {
    Settings::default_path().parent().map(Path::to_path_buf).unwrap_or_default()
}

/// Appends `<local timestamp> <msg>` to `dir/log_name`, creating `dir`. True when the line was written; never panics.
fn append_line(dir: &Path, log_name: &str, msg: &str) -> bool {
    let _ = std::fs::create_dir_all(dir);
    let line = format!("{} {}\n", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"), msg.replace(['\r', '\n'], " "));
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(log_name))
        .and_then(|mut f| f.write_all(line.as_bytes()))
        .is_ok()
}

/// Log line plus marker in one folder; true when both were written.
fn record_in(dir: &Path, log_name: &str, marker_name: &str, msg: &str) -> bool {
    let logged = append_line(dir, log_name, msg);
    std::fs::write(dir.join(marker_name), msg).is_ok() && logged
}

/// Logs a failed exit-save and leaves the marker for the next start: in `primary`, or in `fallback` when `primary` is not writable.
fn record_exit_save_failure_in(primary: &Path, fallback: &Path, err: &str) {
    record_message_in(primary, fallback, &format!("Could not save settings at exit: {err}"));
}

/// Any message for the next start (shown once, like a failed exit-save).
fn record_message_in(primary: &Path, fallback: &Path, msg: &str) {
    if !record_in(primary, ERRORS_LOG, EXIT_SAVE_MARKER, msg) {
        let (log, marker) = fallback_names(paths::app_name());
        record_in(fallback, &log, &marker, msg);
    }
}

/// Reads one marker and consumes it: removed, or emptied when it cannot be removed. A marker not newer than the last
/// successful settings save is stale (the failure was healed since) and shows nothing.
fn consume_marker(marker: &Path, last_save: Option<SystemTime>, remove: &impl Fn(&Path) -> std::io::Result<()>) -> Option<String> {
    let msg = std::fs::read_to_string(marker).ok()?;
    let written = std::fs::metadata(marker).and_then(|m| m.modified()).ok();
    if remove(marker).is_err() {
        let _ = std::fs::write(marker, "");
    }
    let stale = matches!((written, last_save), (Some(w), Some(s)) if w < s);
    Some(msg.trim().to_string()).filter(|m| !m.is_empty() && !stale)
}

fn take_exit_save_failure_with(primary: &Path, fallback: &Path, last_save: Option<SystemTime>, remove: impl Fn(&Path) -> std::io::Result<()>) -> Option<String> {
    let mut found: Vec<String> = Vec::new();
    let (_, fallback_marker) = fallback_names(paths::app_name());
    for marker in [primary.join(EXIT_SAVE_MARKER), fallback.join(fallback_marker)] {
        if let Some(m) = consume_marker(&marker, last_save, &remove) {
            if !found.contains(&m) {
                found.push(m);
            }
        }
    }
    (!found.is_empty()).then(|| found.join("; "))
}

/// The message left by the last run's failed exit-save (either folder), shown once.
fn take_exit_save_failure_in(primary: &Path, fallback: &Path, last_save: Option<SystemTime>) -> Option<String> {
    take_exit_save_failure_with(primary, fallback, last_save, |p| std::fs::remove_file(p))
}

pub fn record_exit_failure(err: &str) {
    record_exit_save_failure_in(&app_dir(), &std::env::temp_dir(), err);
}

/// The updated app could not be started: the next manual start says so.
pub fn record_next_start_message(msg: &str) {
    record_message_in(&app_dir(), &std::env::temp_dir(), msg);
}

pub fn take_exit_failure() -> Option<String> {
    let last_save = std::fs::metadata(Settings::default_path()).and_then(|m| m.modified()).ok();
    take_exit_save_failure_in(&app_dir(), &std::env::temp_dir(), last_save)
}

/// Only where something reads the key: macOS has no hotkey backend.
fn ready_line(hotkeys: bool) -> &'static str {
    if hotkeys { "Ready — F12 to record" } else { "Ready" }
}

/// First status line: both are kept when both exist.
pub fn startup_status(load_report: Option<String>, exit_failure: Option<String>) -> String {
    let parts: Vec<String> = [load_report, exit_failure].into_iter().flatten().collect();
    if parts.is_empty() { ready_line(!cfg!(target_os = "macos")).to_string() } else { parts.join("; ") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Duration;

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("errlog-{}-{name}", std::process::id()))
    }

    /// A path under a plain file: nothing can be created there.
    fn unwritable(name: &str) -> PathBuf {
        let blocker = temp(name);
        fs::write(&blocker, "a file, not a dir").expect("blocker");
        blocker.join("sub")
    }

    #[test]
    fn fallback_names_follow_the_app_name() {
        assert_eq!(fallback_names("recorder-rs"), ("recorder-rs-errors.log".to_string(), "recorder-rs-exit-save-failed".to_string()));
        assert_eq!(fallback_names("recorder-gpui"), ("recorder-gpui-errors.log".to_string(), "recorder-gpui-exit-save-failed".to_string()));
    }

    #[test]
    fn a_restart_failure_is_shown_once_at_the_next_start() {
        let (p, f) = (temp("restart-p"), temp("restart-f"));
        record_message_in(&p, &f, "Updated; restart failed, start the app manually");
        assert_eq!(take_exit_save_failure_in(&p, &f, None).as_deref(), Some("Updated; restart failed, start the app manually"));
        assert_eq!(take_exit_save_failure_in(&p, &f, None), None);
        let _ = (fs::remove_dir_all(p), fs::remove_dir_all(f));
    }

    #[test]
    fn append_line_appends_timestamped_lines_and_creates_the_dir() {
        let dir = temp("append").join("nested");
        assert!(append_line(&dir, ERRORS_LOG, "first"));
        assert!(append_line(&dir, ERRORS_LOG, "second\nline"));
        let text = fs::read_to_string(dir.join(ERRORS_LOG)).expect("log written");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text:?}");
        assert!(lines[0].ends_with(" first") && lines[0].len() > "first".len() + 10, "{}", lines[0]);
        assert!(lines[1].ends_with(" second line"), "{}", lines[1]);
        let _ = fs::remove_dir_all(temp("append"));
    }

    #[test]
    fn append_line_never_panics_on_an_unwritable_dir() {
        let bad = unwritable("blocker");
        assert!(!append_line(&bad, ERRORS_LOG, "x"));
        assert!(!append_line(bad.parent().unwrap(), ERRORS_LOG, "x")); // the dir is a file
        let _ = fs::remove_file(bad.parent().unwrap());
    }

    #[test]
    fn exit_save_failure_goes_to_the_primary_dir_when_writable() {
        let (primary, fallback) = (temp("p1"), temp("f1"));
        assert_eq!(take_exit_save_failure_in(&primary, &fallback, None), None);
        record_exit_save_failure_in(&primary, &fallback, "access denied");
        let text = fs::read_to_string(primary.join(ERRORS_LOG)).expect("log");
        assert!(text.trim_end().ends_with("Could not save settings at exit: access denied"), "{text:?}");
        assert!(!fallback.exists(), "the fallback is not touched while the primary works");
        let shown = take_exit_save_failure_in(&primary, &fallback, None);
        assert_eq!(shown.as_deref(), Some("Could not save settings at exit: access denied"));
        assert_eq!(take_exit_save_failure_in(&primary, &fallback, None), None, "the marker is consumed");
        let _ = fs::remove_dir_all(&primary);
    }

    #[test]
    fn exit_save_failure_falls_back_when_the_primary_is_unwritable() {
        let (primary, fallback) = (unwritable("p2"), temp("f2"));
        record_exit_save_failure_in(&primary, &fallback, "disk full");
        let text = fs::read_to_string(fallback.join(fallback_names(paths::app_name()).0)).expect("fallback log");
        assert!(text.trim_end().ends_with("Could not save settings at exit: disk full"), "{text:?}");
        let shown = take_exit_save_failure_in(&primary, &fallback, None);
        assert_eq!(shown.as_deref(), Some("Could not save settings at exit: disk full"));
        assert_eq!(take_exit_save_failure_in(&primary, &fallback, None), None);
        let _ = fs::remove_dir_all(&fallback);
        let _ = fs::remove_file(primary.parent().unwrap());
    }

    #[test]
    fn a_marker_that_cannot_be_removed_is_not_shown_twice() {
        let (primary, fallback) = (temp("p3"), temp("f3"));
        record_exit_save_failure_in(&primary, &fallback, "x");
        let no_remove = |_: &Path| Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        let first = take_exit_save_failure_with(&primary, &fallback, None, no_remove);
        assert_eq!(first.as_deref(), Some("Could not save settings at exit: x"));
        assert_eq!(take_exit_save_failure_with(&primary, &fallback, None, no_remove), None, "emptied instead");
        let _ = fs::remove_dir_all(&primary);
    }

    #[test]
    fn a_marker_older_than_the_last_successful_save_is_stale() {
        let (primary, fallback) = (temp("p4"), temp("f4"));
        record_exit_save_failure_in(&primary, &fallback, "x");
        let later = SystemTime::now() + Duration::from_secs(60);
        assert_eq!(take_exit_save_failure_in(&primary, &fallback, Some(later)), None);
        assert!(!primary.join(EXIT_SAVE_MARKER).exists(), "a stale marker is still removed");
        let _ = fs::remove_dir_all(&primary);
    }

    #[test]
    fn the_ready_line_promises_f12_only_where_it_works() {
        assert_eq!(ready_line(true), "Ready — F12 to record");
        assert_eq!(ready_line(false), "Ready");
    }

    #[test]
    fn startup_status_joins_the_load_report_and_the_exit_failure() {
        assert_eq!(startup_status(None, None), ready_line(!cfg!(target_os = "macos")));
        assert_eq!(startup_status(Some("bad file".into()), None), "bad file");
        assert_eq!(startup_status(None, Some("Could not save settings at exit: x".into())), "Could not save settings at exit: x");
        assert_eq!(startup_status(Some("a".into()), Some("b".into())), "a; b");
    }
}
