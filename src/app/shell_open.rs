//! Opens files and folders with the desktop's own handler, off the UI thread.
use std::time::Duration;

/// Opens a file with its default app, or a folder in Explorer; Err carries the ShellExecute code.
#[cfg(windows)]
fn shell_open(path: &std::path::Path) -> Result<(), usize> {
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let file: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
    // ShellExecuteW returns a value > 32 on success.
    let r = unsafe { ShellExecuteW(None, w!("open"), PCWSTR(file.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    if r.0 as usize > 32 { Ok(()) } else { Err(r.0 as usize) }
}

/// How long the shell worker stays alive (COM initialised) after a successful ShellExecute: the verb handler may
/// run asynchronously on this thread and is cut off by CoUninitialize.
const SHELL_LINGER: Duration = Duration::from_secs(2);

/// After a successful open, `sleep` for `SHELL_LINGER` (nothing on error: no handler is pending then).
#[cfg_attr(not(windows), allow(dead_code))] // only the Windows worker lingers; the test runs everywhere
fn linger_after(r: Result<(), usize>, sleep: impl FnOnce(Duration)) -> Result<(), usize> {
    if r.is_ok() {
        sleep(SHELL_LINGER);
    }
    r
}

/// `shell_open` for a worker thread: ShellExecute wants COM initialised on the calling thread.
#[cfg(windows)]
pub fn shell_open_worker(path: &std::path::Path) -> Result<(), usize> {
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
    // sleeps on the worker, never the UI thread
    let r = linger_after(shell_open(path), |d| if com { std::thread::sleep(d) });
    if com {
        unsafe { CoUninitialize() };
    }
    r
}

/// Opens a file with its default app, or a folder in the file manager, through `platform::open`; waits for the
/// opener to report a failure. `Err` is its exit code (0: none), which `open_failed` does not print.
#[cfg(not(windows))]
pub fn shell_open_worker(path: &std::path::Path) -> Result<(), usize> {
    crate::platform::open::open_path_checked(path).map_err(|code| code.unsigned_abs() as usize)
}

/// The status line for a failed `shell_open_worker`.
pub fn open_failed(what: &str, code: usize) -> String {
    if cfg!(windows) {
        crate::i18n::trf("cannot open {0} (ShellExecute code {1})", &[&what, &code])
    } else {
        crate::i18n::trf("cannot open {0}: no app could open it", &[&what])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[cfg(not(windows))]
    #[test]
    fn a_failed_open_says_that_no_app_opened_it() {
        assert_eq!(open_failed("a.mp4", 4), "cannot open a.mp4: no app could open it");
    }

    #[test]
    fn shell_worker_lingers_at_least_two_seconds_after_success_only() {
        let slept = Cell::new(None::<Duration>);
        assert_eq!(linger_after(Ok(()), |d| slept.set(Some(d))), Ok(()));
        assert!(slept.get().is_some_and(|d| d >= Duration::from_secs(2)), "{:?}", slept.get());
        slept.set(None);
        assert_eq!(linger_after(Err(31), |d| slept.set(Some(d))), Err(31));
        assert_eq!(slept.get(), None, "an error must not delay the worker");
    }
}
