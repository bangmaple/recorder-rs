//! Native file dialogs. The dialog is built on the UI thread, which is where the app window's native handle is read and
//! made the owner. The blocking rfd call then runs on a worker thread, and its result reaches the caller through `done`,
//! which forwards it to the UI thread.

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
    dialog: rfd::FileDialog,
    /// The app window owns the dialog. False when the window has no native handle (the offscreen test window).
    /// Only the tests read it: the owner is applied to `dialog` itself.
    pub owned: bool,
    pub start: Option<PathBuf>,
}

impl Prepared {
    /// The dialog with its start folder; a folder that is gone falls back to the dialog's default. Runs on the worker,
    /// since `is_dir` touches the disk.
    pub fn with_start(self) -> rfd::FileDialog {
        match self.start.filter(|dir| dir.is_dir()) {
            Some(dir) => self.dialog.set_directory(dir),
            None => self.dialog,
        }
    }
}

/// Both native handles are there, so a dialog can be owned by the window.
pub fn usable_owner<W: HasWindowHandle + HasDisplayHandle>(w: &W) -> bool {
    w.window_handle().is_ok() && w.display_handle().is_ok()
}

fn prepare<W: HasWindowHandle + HasDisplayHandle>(dialog: rfd::FileDialog, owner: Option<&W>, start: Option<PathBuf>) -> Prepared {
    match owner {
        Some(window) => Prepared { dialog: dialog.set_parent(window), owned: true, start },
        None => Prepared { dialog, owned: false, start },
    }
}

/// The folder dialog for `owner`. Nothing is opened here.
pub fn prepare_folder<W: HasWindowHandle + HasDisplayHandle>(owner: Option<&W>, start: Option<PathBuf>) -> Prepared {
    prepare(rfd::FileDialog::new().set_title(crate::i18n::tr("Choose the output folder")), owner, start)
}

/// The file dialog for `owner`, optionally limited to video files. Nothing is opened here.
pub fn prepare_files<W: HasWindowHandle + HasDisplayHandle>(owner: Option<&W>, start: Option<PathBuf>, video_only: bool) -> Prepared {
    let mut dialog = rfd::FileDialog::new().set_title(crate::i18n::tr("Choose files"));
    if video_only {
        dialog = dialog.add_filter(crate::i18n::tr("Video"), &VIDEO_EXTENSIONS);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(5);

    /// A window with no native handle.
    struct NoWindow;
    impl HasWindowHandle for NoWindow {
        fn window_handle(&self) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
            Err(raw_window_handle::HandleError::Unavailable)
        }
    }
    impl HasDisplayHandle for NoWindow {
        fn display_handle(&self) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
            Err(raw_window_handle::HandleError::Unavailable)
        }
    }
    const NONE: Option<&NoWindow> = None;

    #[test]
    fn a_window_without_handles_cannot_own_a_dialog() {
        assert!(!usable_owner(&NoWindow));
    }

    #[test]
    fn video_extensions_filter_list() {
        assert_eq!(VIDEO_EXTENSIONS, ["mp4", "mkv", "mov", "webm", "avi", "m4v"]);
    }

    #[test]
    fn a_panicking_opener_reports_no_pick() {
        let (tx, rx) = mpsc::channel();
        let opener = |_: Prepared| -> Option<PathBuf> { panic!("opener failed") };
        pick_folder_with(opener, spawn_thread, prepare_folder(NONE, None), move |p| {
            let _ = tx.send(p);
        })
        .expect("worker thread");
        assert_eq!(rx.recv_timeout(WAIT), Ok(None), "done must still run, with no pick");
    }

    #[test]
    fn a_refused_worker_reports_the_error_and_never_calls_done() {
        let refuse: Spawner = |_job| Err("no threads left".to_string());
        let result = pick_folder_with(|_| None, refuse, prepare_folder(NONE, None), |_| panic!("done must not run"));
        assert_eq!(result, Err("no threads left".to_string()));
    }

    #[test]
    fn unowned_prepared_dialog_for_no_handle() {
        assert!(!prepare_folder(NONE, None).owned);
        assert!(!prepare_files(NONE, None, true).owned);
    }
}
