//! Native file dialogs. The blocking rfd calls run on a worker thread; the result reaches the caller through `done`,
//! which forwards it to the UI thread. Tests inject an opener and never reach rfd.
// The file pickers are first used by the editor's Add clips (Task 3).
#![allow(dead_code)]

use std::path::{Path, PathBuf};

pub const VIDEO_EXTENSIONS: [&str; 6] = ["mp4", "mkv", "mov", "webm", "avi", "m4v"];

/// The folder a pick changes: None when the dialog was cancelled or the folder is unchanged.
pub fn apply_picked_dir(current: &Path, picked: Option<PathBuf>) -> Option<PathBuf> {
    picked.filter(|dir| dir != current)
}

/// Runs `opener` on a worker thread and passes its result to `done`, also on that thread.
pub fn pick_folder_with(
    opener: impl FnOnce(Option<PathBuf>) -> Option<PathBuf> + Send + 'static,
    start: Option<PathBuf>,
    done: impl FnOnce(Option<PathBuf>) + Send + 'static,
) {
    // a failed spawn leaves the click without effect
    let _ = std::thread::Builder::new().name("folder-dialog".into()).spawn(move || done(opener(start)));
}

pub fn pick_files_with(
    opener: impl FnOnce(Option<PathBuf>, bool) -> Vec<PathBuf> + Send + 'static,
    start: Option<PathBuf>,
    video_only: bool,
    done: impl FnOnce(Vec<PathBuf>) + Send + 'static,
) {
    let _ = std::thread::Builder::new().name("file-dialog".into()).spawn(move || done(opener(start, video_only)));
}

pub fn pick_folder_async(start: Option<PathBuf>, done: impl FnOnce(Option<PathBuf>) + Send + 'static) {
    pick_folder_with(native_folder, start, done);
}

pub fn pick_files_async(start: Option<PathBuf>, video_only: bool, done: impl FnOnce(Vec<PathBuf>) + Send + 'static) {
    pick_files_with(native_files, start, video_only, done);
}

/// A start folder that is gone falls back to the dialog's own default. Checked on the worker thread.
fn start_dir(start: Option<PathBuf>) -> Option<PathBuf> {
    start.filter(|dir| dir.is_dir())
}

#[cfg(not(test))]
pub fn native_folder(start: Option<PathBuf>) -> Option<PathBuf> {
    let mut dialog = rfd::FileDialog::new().set_title("Choose the output folder");
    if let Some(dir) = start_dir(start) {
        dialog = dialog.set_directory(dir);
    }
    dialog.pick_folder()
}

#[cfg(not(test))]
fn native_files(start: Option<PathBuf>, video_only: bool) -> Vec<PathBuf> {
    let mut dialog = rfd::FileDialog::new().set_title("Choose files");
    if let Some(dir) = start_dir(start) {
        dialog = dialog.set_directory(dir);
    }
    if video_only {
        dialog = dialog.add_filter("Video", &VIDEO_EXTENSIONS);
    }
    dialog.pick_files().unwrap_or_default()
}

/// Counts the stubs below: `no_dialog_is_opened_in_tests` checks that the wrappers reach them, not rfd.
#[cfg(test)]
static TEST_OPENS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub fn native_folder(_start: Option<PathBuf>) -> Option<PathBuf> {
    TEST_OPENS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    None
}

#[cfg(test)]
fn native_files(_start: Option<PathBuf>, _video_only: bool) -> Vec<PathBuf> {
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
        pick_folder_async(None, move |p| {
            let _ = tx.send(p);
        });
        assert_eq!(rx.recv_timeout(WAIT), Ok(None));
        let (tx, rx) = mpsc::channel();
        pick_files_async(None, true, move |v| {
            let _ = tx.send(v);
        });
        assert_eq!(rx.recv_timeout(WAIT), Ok(vec![]));
        assert_eq!(TEST_OPENS.load(std::sync::atomic::Ordering::SeqCst), 2, "the test stubs must answer, not rfd");
    }
}
