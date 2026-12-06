//! Open a file, folder or URL with the desktop's default handler.
use std::path::Path;

/// Opens a file with its default app, or a folder in the file manager. `Err` is a message for the status line.
pub fn open_path(p: &Path) -> Result<(), String> {
    if p.as_os_str().is_empty() || p.to_string_lossy().contains('\0') {
        return Err("cannot open an empty or malformed path".into());
    }
    imp::open_path(p)
}

/// Opens a URL in the default handler. Refuses an empty string, control characters and anything that starts with `-`
/// (it could become an option of the opener program).
pub fn open_url(u: &str) -> Result<(), String> {
    if u.trim().is_empty() || u.trim_start().starts_with('-') || u.chars().any(char::is_control) {
        return Err("cannot open an empty or malformed address".into());
    }
    imp::open_url(u)
}

#[cfg(windows)]
mod imp {
    use std::path::Path;
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    pub fn open_path(path: &Path) -> Result<(), String> {
        shell_open(&path.as_os_str().to_string_lossy())
    }

    pub fn open_url(u: &str) -> Result<(), String> {
        shell_open(u)
    }

    /// `ShellExecuteW(open)`; as in `ui/videos.rs` `shell_open` the code above 32 is success, the `Err` carries the code.
    fn shell_open(target: &str) -> Result<(), String> {
        let file: Vec<u16> = target.encode_utf16().chain([0]).collect();
        // ShellExecuteW returns a value > 32 on success.
        let r = unsafe { ShellExecuteW(None, w!("open"), PCWSTR(file.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
        if r.0 as usize > 32 {
            Ok(())
        } else {
            Err(format!("ShellExecute code {}", r.0 as usize))
        }
    }
}

#[cfg(unix)]
mod imp {
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    const OPENER: &str = if cfg!(target_os = "macos") { "/usr/bin/open" } else { "xdg-open" };

    /// A relative path starting with `-` would be read as an option: anchor it to `./`.
    pub(super) fn safe_arg(p: &Path) -> PathBuf {
        if p.is_relative() && p.as_os_str().as_encoded_bytes().first() == Some(&b'-') {
            Path::new(".").join(p)
        } else {
            p.to_path_buf()
        }
    }

    pub fn open_path(p: &Path) -> Result<(), String> {
        spawn_detached(OPENER, &[safe_arg(p).as_os_str()])
    }

    pub fn open_url(u: &str) -> Result<(), String> {
        spawn_detached(OPENER, &[OsStr::new(u)])
    }

    /// Starts `program` with no stdio and reaps it on a helper thread (no zombie, no waiting on a handler that stays
    /// in the foreground). Only a failure to start is reported: the opener's own exit status is not awaited.
    pub(super) fn spawn_detached(program: &str, args: &[&OsStr]) -> Result<(), String> {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot start {program}: {e}"))?;
        // if the helper thread cannot be created the child is reaped when this process exits
        let _ = std::thread::Builder::new().name("opener-reaper".into()).spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::path::Path;

    #[test]
    fn a_program_that_starts_is_ok_and_one_that_is_missing_is_an_error() {
        assert_eq!(imp::spawn_detached("true", &[OsStr::new("x")]), Ok(()));
        let e = imp::spawn_detached("definitely-not-a-program-rs", &[]).unwrap_err();
        assert!(e.contains("definitely-not-a-program-rs"), "{e}");
    }

    #[test]
    fn urls_that_could_be_options_or_are_malformed_are_refused() {
        for bad in ["", "-x", "--help", "https://a\0b", "https://a\nb", " "] {
            assert!(open_url(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_leading_dash_in_a_relative_path_cannot_become_an_option() {
        assert_eq!(imp::safe_arg(Path::new("-rf")), Path::new("./-rf"));
        assert_eq!(imp::safe_arg(Path::new("/tmp/-rf")), Path::new("/tmp/-rf"));
        assert_eq!(imp::safe_arg(Path::new("a.mp4")), Path::new("a.mp4"));
    }

    #[test]
    fn open_path_refuses_nul_and_empty() {
        assert!(open_path(Path::new("")).is_err());
        assert!(open_path(Path::new("a\0b")).is_err());
    }
}
