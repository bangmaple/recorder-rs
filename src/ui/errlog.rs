//! `%APPDATA%/recorder-rs/errors.log` and the "exit-save failed" marker that surfaces the failure at the next start.

use recorder::settings::Settings;
use std::io::Write;
use std::path::{Path, PathBuf};

const ERRORS_LOG: &str = "errors.log";
/// Left by a failed exit-save; the next start shows its text once and removes it.
const EXIT_SAVE_MARKER: &str = "exit-save-failed";

/// The per-user app folder that holds settings.json.
pub fn app_dir() -> PathBuf {
    Settings::default_path().parent().map(Path::to_path_buf).unwrap_or_default()
}

/// Appends `<local timestamp> <msg>` to `dir/errors.log`, creating `dir`. Best effort: it never panics or fails the caller.
pub fn log_error_in(dir: &Path, msg: &str) {
    let _ = std::fs::create_dir_all(dir);
    let line = format!("{} {}\n", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"), msg.replace(['\r', '\n'], " "));
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(ERRORS_LOG)) {
        let _ = f.write_all(line.as_bytes());
    }
}

/// Logs a failed exit-save and leaves the marker for the next start.
pub fn record_exit_save_failure(dir: &Path, err: &str) {
    let msg = format!("Could not save settings at exit: {err}");
    log_error_in(dir, &msg);
    let _ = std::fs::write(dir.join(EXIT_SAVE_MARKER), &msg);
}

/// The message left by the last run's failed exit-save, once; the marker is removed.
pub fn take_exit_save_failure(dir: &Path) -> Option<String> {
    let marker = dir.join(EXIT_SAVE_MARKER);
    let msg = std::fs::read_to_string(&marker).ok()?;
    let _ = std::fs::remove_file(&marker);
    Some(msg.trim().to_string()).filter(|m| !m.is_empty())
}

/// First status line: what must be seen first wins its place, both are kept when both exist.
pub fn startup_status(load_report: Option<String>, exit_failure: Option<String>) -> String {
    let parts: Vec<String> = [load_report, exit_failure].into_iter().flatten().collect();
    if parts.is_empty() { "Ready — F12 to record".to_string() } else { parts.join("; ") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("errlog-{}-{name}", std::process::id()))
    }

    #[test]
    fn log_error_appends_timestamped_lines_and_creates_the_dir() {
        let dir = temp("append").join("nested");
        log_error_in(&dir, "first");
        log_error_in(&dir, "second\nline");
        let text = fs::read_to_string(dir.join("errors.log")).expect("log written");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text:?}");
        assert!(lines[0].ends_with(" first") && lines[0].len() > "first".len() + 10, "{}", lines[0]);
        assert!(lines[1].ends_with(" second line"), "{}", lines[1]);
        let _ = fs::remove_dir_all(temp("append"));
    }

    #[test]
    fn log_error_never_panics_on_an_unwritable_dir() {
        let blocker = temp("blocker");
        fs::write(&blocker, "a file, not a dir").expect("blocker");
        log_error_in(&blocker.join("sub"), "x"); // create_dir_all fails under a file
        log_error_in(&blocker, "x"); // the dir is a file
        let _ = fs::remove_file(&blocker);
    }

    #[test]
    fn exit_save_failure_is_logged_then_shown_once_at_next_start() {
        let dir = temp("exit");
        assert_eq!(take_exit_save_failure(&dir), None);
        record_exit_save_failure(&dir, "access denied");
        let text = fs::read_to_string(dir.join("errors.log")).expect("log");
        assert!(text.trim_end().ends_with("Could not save settings at exit: access denied"), "{text:?}");
        assert_eq!(take_exit_save_failure(&dir).as_deref(), Some("Could not save settings at exit: access denied"));
        assert_eq!(take_exit_save_failure(&dir), None, "the marker is consumed");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn startup_status_joins_the_load_report_and_the_exit_failure() {
        assert_eq!(startup_status(None, None), "Ready — F12 to record");
        assert_eq!(startup_status(Some("bad file".into()), None), "bad file");
        assert_eq!(startup_status(None, Some("Could not save settings at exit: x".into())), "Could not save settings at exit: x");
        assert_eq!(startup_status(Some("a".into()), Some("b".into())), "a; b");
    }
}
