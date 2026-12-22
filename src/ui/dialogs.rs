//! The Slint side of `recorder::app::dialogs`: the app window as the dialog owner, and the openers that reach rfd.
//! Tests inject an opener and never reach rfd.

pub use recorder::app::dialogs::*;
use std::path::PathBuf;

/// The app window's native handle, read on the UI thread. None when the backend has none (not shown yet, or the
/// offscreen test window); the dialog then opens without an owner.
pub fn owner_of(window: &slint::Window) -> Option<slint::WindowHandle> {
    let handle = window.window_handle();
    usable_owner(&handle).then_some(handle)
}

/// The app window's native handle for the clipboard (None offscreen; always None off Windows, where the clipboard has
/// no owner window).
#[cfg(not(windows))]
pub fn native_hwnd(_: &crate::App) -> Option<recorder::platform::clipboard::Owner> {
    None
}

/// The app window's Win32 handle (None offscreen).
#[cfg(windows)]
pub fn native_hwnd(ui: &crate::App) -> Option<recorder::platform::clipboard::Owner> {
    use slint::ComponentHandle;
    let owner = owner_of(ui.window())?;
    match raw_window_handle::HasWindowHandle::window_handle(&owner).ok()?.as_raw() {
        raw_window_handle::RawWindowHandle::Win32(h) => Some(windows::Win32::Foundation::HWND(h.hwnd.get() as *mut _)),
        _ => None,
    }
}

#[cfg(not(test))]
pub fn native_folder(prepared: Prepared) -> Option<PathBuf> {
    prepared.with_start().pick_folder()
}

#[cfg(not(test))]
pub fn native_files(prepared: Prepared) -> Vec<PathBuf> {
    prepared.with_start().pick_files().unwrap_or_default()
}

/// Counts the stubs below: `no_dialog_is_opened_in_tests` checks that the wrappers reach them, not rfd.
#[cfg(test)]
static TEST_OPENS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub fn native_folder(_prepared: Prepared) -> Option<PathBuf> {
    TEST_OPENS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    None
}

#[cfg(test)]
pub fn native_files(_prepared: Prepared) -> Vec<PathBuf> {
    TEST_OPENS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::mpsc;
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(5);
    const NONE: Option<&slint::WindowHandle> = None;

    #[test]
    fn browse_result_commits_once() {
        let current = Path::new("D:/clips");
        assert_eq!(apply_picked_dir(current, None), None, "cancelled dialog changes nothing");
        assert_eq!(apply_picked_dir(current, Some(PathBuf::from("D:/clips"))), None, "same folder is not a change");
        assert_eq!(apply_picked_dir(current, Some(PathBuf::from("E:/new"))), Some(PathBuf::from("E:/new")));
    }

    #[test]
    fn no_dialog_is_opened_in_tests() {
        let (tx, rx) = mpsc::channel();
        pick_folder_with(native_folder, spawn_thread, prepare_folder(NONE, None), move |p| {
            let _ = tx.send(p);
        })
        .expect("worker thread");
        assert_eq!(rx.recv_timeout(WAIT), Ok(None));
        let (tx, rx) = mpsc::channel();
        pick_files_with(native_files, spawn_thread, prepare_files(NONE, None, true), move |v| {
            let _ = tx.send(v);
        })
        .expect("worker thread");
        assert_eq!(rx.recv_timeout(WAIT), Ok(vec![]));
        assert_eq!(TEST_OPENS.load(std::sync::atomic::Ordering::SeqCst), 2, "the test stubs must answer, not rfd");
    }

}
