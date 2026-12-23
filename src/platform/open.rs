//! Open a file, folder or URL with the desktop's default handler.
use std::path::Path;

/// Runs a shell call on a thread of its own and does not wait for it. `ShellExecuteW` pumps window messages: on a UI
/// thread that re-enters the event loop inside the handler that called it (gpui aborts, "RefCell already borrowed").
#[cfg_attr(not(windows), allow(dead_code))] // only the Windows opener needs it; the test runs everywhere
fn off_thread(job: impl FnOnce() + Send + 'static) -> Result<(), String> {
    std::thread::Builder::new().name("shell-open".into()).spawn(job).map(drop).map_err(|e| format!("cannot start the opener thread: {e}"))
}

/// Opens a file with its default app, or a folder in the file manager. Safe on a UI thread. `Err` is a message for the status line.
pub fn open_path(p: &Path) -> Result<(), String> {
    if p.as_os_str().is_empty() || p.to_string_lossy().contains('\0') {
        return Err("cannot open an empty or malformed path".into());
    }
    imp::open_path(p)
}

/// `open_path` for a worker thread: it waits for the opener, so a file type no app handles is reported. `Err` is the
/// opener's exit code (0: none).
#[cfg(unix)]
pub fn open_path_checked(p: &Path) -> Result<(), i32> {
    if p.as_os_str().is_empty() || p.to_string_lossy().contains('\0') {
        return Err(0);
    }
    imp::open_path_checked(p)
}

/// The schemes `open_url` accepts: web pages and the two game launchers (`steam://`, `com.epicgames.launcher://`).
pub const URL_SCHEMES: &[&str] = &["http", "https", "steam", "com.epicgames.launcher"];

/// True when `url` starts with `scheme:` for one of `allowed` (ASCII case-insensitive, nothing before the scheme).
pub fn scheme_allowed(url: &str, allowed: &[&str]) -> bool {
    let Some((scheme, rest)) = url.split_once(':') else { return false };
    let mut chars = scheme.chars();
    let shaped = chars.next().is_some_and(|c| c.is_ascii_alphabetic()) && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'));
    shaped && !rest.is_empty() && allowed.iter().any(|a| a.eq_ignore_ascii_case(scheme))
}

/// Opens a URL in the default handler. Callers pass trusted addresses; this still refuses an empty string, control
/// characters, a leading `-` (it could become an option of the opener) and every scheme outside `URL_SCHEMES`
/// (`file:`, `mailto:`, `javascript:` ... would hand the address to some other handler).
pub fn open_url(u: &str) -> Result<(), String> {
    if u.trim().is_empty() || u.trim_start().starts_with('-') || u.chars().any(char::is_control) {
        return Err("cannot open an empty or malformed address".into());
    }
    if !scheme_allowed(u, URL_SCHEMES) {
        return Err("cannot open an address with this scheme".into());
    }
    imp::open_url(u)
}

#[cfg(windows)]
mod imp {
    use std::path::Path;
    use windows::core::{w, PCWSTR};
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    pub fn open_path(path: &Path) -> Result<(), String> {
        shell_open(&path.as_os_str().to_string_lossy())
    }

    pub fn open_url(u: &str) -> Result<(), String> {
        shell_open(u)
    }

    /// `ShellExecuteW(open)` on its own thread, with COM initialised there. As on Unix, only a failure to start is
    /// returned; a refused open (a code of 32 or less) is printed.
    fn shell_open(target: &str) -> Result<(), String> {
        let file: Vec<u16> = target.encode_utf16().chain([0]).collect();
        super::off_thread(move || {
            let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
            // ShellExecuteW returns a value > 32 on success.
            let r = unsafe { ShellExecuteW(None, w!("open"), PCWSTR(file.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
            let ok = r.0 as usize > 32;
            if !ok {
                eprintln!("Could not open: ShellExecute code {}", r.0 as usize);
            }
            if com {
                // the verb handler may still run on this thread and is cut off by CoUninitialize
                if ok {
                    std::thread::sleep(std::time::Duration::from_secs(2));
                }
                unsafe { CoUninitialize() };
            }
        })
    }
}

#[cfg(unix)]
mod imp {
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    const OPENER: &str = if cfg!(target_os = "macos") { "/usr/bin/open" } else { "xdg-open" };

    /// The one argument passed to the opener for `p`. `xdg-open` takes anything shaped like `scheme:` as a URL (`a:b.mp4`,
    /// `mailto:x`, `file://x`) and has no `--`, so a relative path is first resolved against `base` (the working
    /// directory): the argument then starts with `/` and can never read as an option or a URL. A relative path that does
    /// not exist is refused instead of guessed at, as is a name with a control character (newline).
    pub(super) fn path_arg(p: &Path, base: &Path) -> Result<PathBuf, String> {
        if p.as_os_str().as_encoded_bytes().iter().any(|b| b.is_ascii_control()) {
            return Err("cannot open a path with a control character".into());
        }
        if p.is_absolute() {
            return Ok(p.to_path_buf());
        }
        let abs = base.join(p);
        if std::fs::symlink_metadata(&abs).is_err() {
            return Err(format!("cannot open {}: no such file or folder", p.display()));
        }
        Ok(abs)
    }

    fn target(p: &Path) -> Result<PathBuf, String> {
        let base = std::env::current_dir().map_err(|e| format!("cannot resolve {}: {e}", p.display()))?;
        path_arg(p, &base)
    }

    pub fn open_path(p: &Path) -> Result<(), String> {
        spawn_detached(OPENER, &[target(p)?.as_os_str()])
    }

    /// How long `open_path_checked` waits for the opener to say that it failed.
    const OPENER_WAIT: Duration = Duration::from_secs(10);

    pub fn open_path_checked(p: &Path) -> Result<(), i32> {
        wait_opener(OPENER, &[target(p).map_err(|_| 0)?.as_os_str()], OPENER_WAIT)
    }

    pub fn open_url(u: &str) -> Result<(), String> {
        spawn_detached(OPENER, &[OsStr::new(u)])
    }

    /// Starts `program` with no stdio and reaps it on a helper thread (no zombie, no waiting on a handler that stays
    /// in the foreground). Only a failure to start is reported: the opener's own exit status is not awaited.
    pub(super) fn spawn_detached(program: &str, args: &[&OsStr]) -> Result<(), String> {
        reap(start(program, args).map_err(|e| format!("cannot start {program}: {e}"))?);
        Ok(())
    }

    /// Starts `program` and waits up to `wait` for it: `Err` carries a failing exit code (0: it did not start, or a
    /// signal ended it). One still running then has a handler in its foreground, which counts as opened.
    pub(super) fn wait_opener(program: &str, args: &[&OsStr], wait: Duration) -> Result<(), i32> {
        let mut child = start(program, args).map_err(|_| 0)?;
        let end = Instant::now() + wait;
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return Ok(()),
                Ok(Some(status)) => return Err(status.code().unwrap_or(0)),
                Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
                _ => break,
            }
        }
        reap(child);
        Ok(())
    }

    fn start(program: &str, args: &[&OsStr]) -> std::io::Result<Child> {
        Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
    }

    fn reap(mut child: Child) {
        // if the helper thread cannot be created the child is reaped when this process exits
        let _ = std::thread::Builder::new().name("opener-reaper".into()).spawn(move || {
            let _ = child.wait();
        });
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
    fn an_opener_that_fails_reports_its_exit_code_and_one_that_stays_open_is_fine() {
        let sh = |script: &str, wait: u64| imp::wait_opener("sh", &[OsStr::new("-c"), OsStr::new(script)], std::time::Duration::from_millis(wait));
        assert_eq!(sh("exit 0", 10_000), Ok(()));
        // xdg-open: 4 is "the action failed", which is what no handler for the type gives
        assert_eq!(sh("exit 4", 10_000), Err(4));
        // a handler that runs in the foreground of the opener
        assert_eq!(sh("sleep 1", 50), Ok(()));
        assert_eq!(imp::wait_opener("definitely-not-a-program-rs", &[], std::time::Duration::ZERO), Err(0));
    }

    #[test]
    fn urls_that_could_be_options_or_are_malformed_are_refused() {
        for bad in ["", "-x", "--help", "https://a\0b", "https://a\nb", " "] {
            assert!(open_url(bad).is_err(), "{bad:?}");
        }
    }

    /// What xdg-open 1.2.1 treats as a URL: `^[[:alpha:]][[:alnum:]+.-]*:`.
    fn looks_like_a_scheme(a: &Path) -> bool {
        let s = a.to_string_lossy();
        let Some((head, _)) = s.split_once(':') else { return false };
        head.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) && head.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
    }

    fn base_dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("rs-open-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn an_existing_relative_path_becomes_absolute_so_it_is_never_a_scheme_or_an_option() {
        let base = base_dir("rel");
        for name in ["a:b.mp4", "mailto:x", "-x", " -x", "file:x", "my video.mp4"] {
            std::fs::write(base.join(name), b"x").unwrap();
            let arg = imp::path_arg(Path::new(name), &base).unwrap();
            assert!(arg.is_absolute() && arg.as_os_str().as_encoded_bytes()[0] == b'/', "{name:?} -> {arg:?}");
            assert!(!looks_like_a_scheme(&arg), "{name:?} -> {arg:?}");
            assert_eq!(arg, base.join(name));
        }
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_relative_path_that_does_not_exist_is_refused() {
        let base = base_dir("missing");
        for name in ["a:b.mp4", "mailto:x", "file:///etc/passwd", "-x", " -x", "nope.mp4"] {
            let e = imp::path_arg(Path::new(name), &base).unwrap_err();
            assert!(e.contains("no such file"), "{name:?}: {e}");
        }
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn an_absolute_path_passes_unchanged_and_a_control_character_is_refused() {
        let base = base_dir("abs");
        assert_eq!(imp::path_arg(Path::new("/tmp/my video.mp4"), &base).unwrap(), Path::new("/tmp/my video.mp4"));
        assert!(imp::path_arg(Path::new("/tmp/a\nb.mp4"), &base).is_err());
        std::fs::write(base.join("a\nb"), b"x").unwrap();
        assert!(imp::path_arg(Path::new("a\nb"), &base).is_err(), "newline refused even when the file exists");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn urls_are_limited_to_the_allowed_schemes() {
        for ok in ["http://a", "https://example.com/x?y=1", "HTTPS://A", "steam://rungameid/1", "com.epicgames.launcher://apps/x?action=launch"] {
            assert!(scheme_allowed(ok, URL_SCHEMES), "{ok}");
        }
        for bad in ["file:///etc/passwd", "mailto:x", "javascript:alert(1)", "ftp://a", "x-scheme:y", "a:b.mp4", "//a", "https", "https:", " https://a", "xhttps://a", "/tmp/a", "-x"] {
            assert!(!scheme_allowed(bad, URL_SCHEMES), "{bad}");
        }
        assert!(scheme_allowed("gopher://a", &["gopher"]) && !scheme_allowed("http://a", &["gopher"]));
        for bad in ["file:///etc/passwd", "mailto:x", "a:b.mp4", "ftp://a"] {
            assert!(open_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_shell_call_runs_on_another_thread_and_the_caller_does_not_wait_for_it() {
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let (ran, done) = std::sync::mpsc::channel();
        off_thread(move || {
            // blocks until the caller has already returned from off_thread
            let _ = wait.recv();
            let _ = ran.send(std::thread::current().id());
        })
        .unwrap();
        go.send(()).unwrap();
        assert_ne!(done.recv_timeout(std::time::Duration::from_secs(5)).unwrap(), std::thread::current().id());
    }

    #[test]
    fn open_path_refuses_nul_and_empty() {
        assert!(open_path(Path::new("")).is_err());
        assert!(open_path(Path::new("a\0b")).is_err());
    }
}
