//! Native file dialogs. The dialog is built on the UI thread, which is where the app window's native handle is read and
//! made the owner. The blocking rfd call then runs on a worker thread, and its result reaches the caller through `done`,
//! which forwards it to the UI thread. Tests inject an opener and never reach rfd.

use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};

pub const VIDEO_EXTENSIONS: [&str; 6] = ["mp4", "mkv", "mov", "webm", "avi", "m4v"];

/// The folder a pick changes: None when the dialog was cancelled or the folder is unchanged.
pub fn apply_picked_dir(current: &Path, picked: Option<PathBuf>) -> Option<PathBuf> {
    picked.filter(|dir| dir != current)
}

/// A dialog built on the UI thread, ready for the worker. rfd's `FileDialog` is `Send`: `set_parent` copies the owner's
/// raw handles into it and keeps no reference to the window.
pub struct Prepared {
    // read by the native openers only; the test stubs never open it
    #[cfg_attr(test, allow(dead_code))]
    dialog: rfd::FileDialog,
    /// The app window owns the dialog. False when the window has no native handle (the offscreen test window).
    /// Only the tests read it: the owner is applied to `dialog` itself.
    #[cfg(test)]
    pub owned: bool,
    pub start: Option<PathBuf>,
}

impl Prepared {
    /// The dialog with its start folder; a folder that is gone falls back to the dialog's default. Runs on the worker,
    /// since `is_dir` touches the disk.
    #[cfg_attr(test, allow(dead_code))]
    fn with_start(self) -> rfd::FileDialog {
        match self.start.filter(|dir| dir.is_dir()) {
            Some(dir) => self.dialog.set_directory(dir),
            None => self.dialog,
        }
    }
}

/// The app window's native handle, read on the UI thread. None when the backend has none (not shown yet, or the
/// offscreen test window); the dialog then opens without an owner.
pub fn owner_of(window: &slint::Window) -> Option<slint::WindowHandle> {
    let handle = window.window_handle();
    (handle.window_handle().is_ok() && handle.display_handle().is_ok()).then_some(handle)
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
    match owner.window_handle().ok()?.as_raw() {
        raw_window_handle::RawWindowHandle::Win32(h) => Some(windows::Win32::Foundation::HWND(h.hwnd.get() as *mut _)),
        _ => None,
    }
}

fn prepare(dialog: rfd::FileDialog, owner: Option<&slint::WindowHandle>, start: Option<PathBuf>) -> Prepared {
    match owner {
        Some(window) => Prepared { dialog: dialog.set_parent(window), #[cfg(test)] owned: true, start },
        None => Prepared { dialog, #[cfg(test)] owned: false, start },
    }
}

/// The folder dialog for `owner`. Nothing is opened here.
pub fn prepare_folder(owner: Option<&slint::WindowHandle>, start: Option<PathBuf>) -> Prepared {
    prepare(rfd::FileDialog::new().set_title("Choose the output folder"), owner, start)
}

/// The file dialog for `owner`, optionally limited to video files. Nothing is opened here.
pub fn prepare_files(owner: Option<&slint::WindowHandle>, start: Option<PathBuf>, video_only: bool) -> Prepared {
    let mut dialog = rfd::FileDialog::new().set_title("Choose files");
    if video_only {
        dialog = dialog.add_filter("Video", &VIDEO_EXTENSIONS);
    }
    prepare(dialog, owner, start)
}

/// Hands a job to a thread. A parameter so a refused spawn can be tested.
pub type Spawner = fn(Box<dyn FnOnce() + Send>) -> Result<(), String>;

pub fn spawn_thread(job: Box<dyn FnOnce() + Send>) -> Result<(), String> {
    std::thread::Builder::new().name("file-dialog".into()).spawn(job).map(drop).map_err(|e| e.to_string())
}

/// Runs `job` on a worker and passes its result to `done` on that worker. A panicking job counts as no result.
fn run_on_worker<T: Default + Send + 'static>(
    spawn: Spawner,
    job: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(T) + Send + 'static,
) -> Result<(), String> {
    spawn(Box::new(move || done(std::panic::catch_unwind(AssertUnwindSafe(job)).unwrap_or_default())))
}

pub type FolderOpener = fn(Prepared) -> Option<PathBuf>;
pub type FilesOpener = fn(Prepared) -> Vec<PathBuf>;

pub fn pick_folder_with(
    opener: impl FnOnce(Prepared) -> Option<PathBuf> + Send + 'static,
    spawn: Spawner,
    prepared: Prepared,
    done: impl FnOnce(Option<PathBuf>) + Send + 'static,
) -> Result<(), String> {
    run_on_worker(spawn, move || opener(prepared), done)
}

pub fn pick_files_with(
    opener: impl FnOnce(Prepared) -> Vec<PathBuf> + Send + 'static,
    spawn: Spawner,
    prepared: Prepared,
    done: impl FnOnce(Vec<PathBuf>) + Send + 'static,
) -> Result<(), String> {
    run_on_worker(spawn, move || opener(prepared), done)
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
    use std::sync::mpsc;
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(5);

    #[test]
    fn video_extensions_filter_list() {
        assert_eq!(VIDEO_EXTENSIONS, ["mp4", "mkv", "mov", "webm", "avi", "m4v"]);
    }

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
        pick_folder_with(native_folder, spawn_thread, prepare_folder(None, None), move |p| {
            let _ = tx.send(p);
        })
        .expect("worker thread");
        assert_eq!(rx.recv_timeout(WAIT), Ok(None));
        let (tx, rx) = mpsc::channel();
        pick_files_with(native_files, spawn_thread, prepare_files(None, None, true), move |v| {
            let _ = tx.send(v);
        })
        .expect("worker thread");
        assert_eq!(rx.recv_timeout(WAIT), Ok(vec![]));
        assert_eq!(TEST_OPENS.load(std::sync::atomic::Ordering::SeqCst), 2, "the test stubs must answer, not rfd");
    }

    #[test]
    fn a_panicking_opener_reports_no_pick() {
        let (tx, rx) = mpsc::channel();
        let opener = |_: Prepared| -> Option<PathBuf> { panic!("opener failed") };
        pick_folder_with(opener, spawn_thread, prepare_folder(None, None), move |p| {
            let _ = tx.send(p);
        })
        .expect("worker thread");
        assert_eq!(rx.recv_timeout(WAIT), Ok(None), "done must still run, with no pick");
    }

    #[test]
    fn a_refused_worker_reports_the_error_and_never_calls_done() {
        let refuse: Spawner = |_job| Err("no threads left".to_string());
        let result = pick_folder_with(|_| None, refuse, prepare_folder(None, None), |_| panic!("done must not run"));
        assert_eq!(result, Err("no threads left".to_string()));
    }

    #[test]
    fn unowned_prepared_dialog_for_no_handle() {
        assert!(!prepare_folder(None, None).owned);
        assert!(!prepare_files(None, None, true).owned);
    }
}
