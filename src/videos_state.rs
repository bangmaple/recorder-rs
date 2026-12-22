//! Pure decision logic of the Videos page (no UI, no I/O): what a rescan changes, which delete requests are
//! acceptable, which probe results are still current. `src/main.rs` only applies the answers.
use crate::videos::VideoEntry;
use std::collections::HashSet;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// What a rescan means for the list model.
#[derive(Debug, PartialEq)]
pub enum ScanDiff {
    /// Same entries: leave the model alone.
    None,
    /// Same files, some rows changed (size, date, or order): update those rows in place, keep the model.
    Rows(Vec<usize>),
    /// Files were added or removed: rebuild the rows.
    Replace,
}

/// Both lists are in display order. A growing recording only changes its own row, so it never replaces the model.
pub fn diff_scan(old: &[VideoEntry], new: &[VideoEntry]) -> ScanDiff {
    let paths = |l: &[VideoEntry]| l.iter().map(|e| e.path.clone()).collect::<HashSet<_>>();
    if old.len() != new.len() || paths(old) != paths(new) {
        return ScanDiff::Replace;
    }
    let changed: Vec<usize> = (0..new.len()).filter(|&i| old[i] != new[i]).collect();
    if changed.is_empty() { ScanDiff::None } else { ScanDiff::Rows(changed) }
}

#[derive(Debug, PartialEq, Eq)]
pub enum DeleteError {
    /// A start/stop is in flight: ignore the click.
    Busy,
    /// The list changed between opening the dialog and confirming: nothing is deleted.
    Changed,
    /// The file is being recorded.
    Recording,
    /// This file is already being moved to the Recycle Bin.
    InFlight,
}

/// Re-resolves a delete request (row `index`, file `name` captured when the dialog opened) against the current list.
pub fn resolve_delete(
    entries: &[VideoEntry],
    index: i32,
    name: &str,
    active: Option<&Path>,
    in_flight: &HashSet<PathBuf>,
    busy: bool,
) -> Result<VideoEntry, DeleteError> {
    if busy {
        return Err(DeleteError::Busy);
    }
    let e = usize::try_from(index).ok().and_then(|i| entries.get(i)).filter(|e| e.name == name).ok_or(DeleteError::Changed)?;
    if active == Some(e.path.as_path()) {
        return Err(DeleteError::Recording);
    }
    if in_flight.contains(&e.path) {
        return Err(DeleteError::InFlight);
    }
    Ok(e.clone())
}

/// Re-resolves the Edit target (row index + file name from the click) against the current list. Same rules as delete,
/// except that a busy recorder does not matter: the file being recorded or being moved to the Recycle Bin is refused.
pub fn resolve_edit(entries: &[VideoEntry], index: i32, name: &str, active: Option<&Path>, in_flight: &HashSet<PathBuf>) -> Result<VideoEntry, DeleteError> {
    resolve_delete(entries, index, name, active, in_flight, false)
}

/// Row of the dialog's file after a list change; `None` when that file is gone or was replaced (dialog closes).
/// The file is found by name; when the previous list knew it, size and modified time must match too, so a file
/// deleted and recreated under the same name within one scan is a different file, not the one the user confirmed.
pub fn remap_dialog(old: &[VideoEntry], new: &[VideoEntry], name: &str) -> Option<usize> {
    let before = old.iter().find(|e| e.name == name);
    new.iter().position(|e| e.name == name && before.is_none_or(|b| b.size_bytes == e.size_bytes && b.modified == e.modified))
}

/// One probe (ffprobe) at a time. While one runs, later requests replace each other: only the newest waits.
/// Holding Down in the list therefore costs at most one probe per finished probe, not one per row passed.
#[derive(Debug)]
pub struct ProbeSlot<T> {
    running: bool,
    pending: Option<T>,
}

impl<T> Default for ProbeSlot<T> {
    fn default() -> Self {
        ProbeSlot { running: false, pending: None }
    }
}

impl<T> ProbeSlot<T> {
    /// Some(job): start it now. None: one is running, `job` waits (replacing an older waiting one).
    pub fn request(&mut self, job: T) -> Option<T> {
        if self.running {
            self.pending = Some(job);
            None
        } else {
            self.running = true;
            Some(job)
        }
    }

    /// The running probe ended. Some(job): the newest waiting request, start it now (the slot stays busy).
    pub fn finish(&mut self) -> Option<T> {
        self.pending.take().or_else(|| {
            self.running = false;
            None
        })
    }
}

/// After a stop the new recording is selected when its scan lands, but only if the user did not pick another
/// file in the meantime (`at_request`: the selection when the scan was requested, `now`: the selection now).
pub fn auto_select_wanted(at_request: Option<&Path>, now: Option<&Path>) -> bool {
    at_request == now
}

/// Runs `work` on a short-lived thread and hands its result to `done` (on that thread). False when no thread
/// could be started (neither closure ran): used for shell calls that can block on a slow path.
pub fn run_off_thread<T: Send + 'static>(name: &str, work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(T) + Send + 'static) -> bool {
    std::thread::Builder::new().name(name.into()).spawn(move || done(work())).is_ok()
}

/// Status shown when the delete worker panicked.
pub const DELETE_PANICKED: &str = "Move to the Recycle Bin failed unexpectedly"; // tr

/// Runs the delete; a panic becomes an error, so the caller always gets a result and can clear its in-flight mark.
pub fn guard_delete(op: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    catch_unwind(AssertUnwindSafe(op)).unwrap_or_else(|_| Err(DELETE_PANICKED.to_string()))
}

/// Identity of a probe: the file as it was when probed. The file being recorded keeps one identity
/// while it grows (it cannot be probed until it is finalized anyway), so it is not re-probed every scan.
#[derive(Clone, Debug, PartialEq)]
pub struct ProbeKey {
    path: PathBuf,
    stamp: Option<(u64, SystemTime)>,
}

pub fn probe_key(e: &VideoEntry, active: Option<&Path>) -> ProbeKey {
    let stamp = (active != Some(e.path.as_path())).then_some((e.size_bytes, e.modified));
    ProbeKey { path: e.path.clone(), stamp }
}

/// A probe result may only be shown while the very same file state is still selected.
pub fn keep_result(selected: Option<&ProbeKey>, done: &ProbeKey) -> bool {
    selected == Some(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn e(name: &str, size: u64, age: u64) -> VideoEntry {
        VideoEntry {
            path: PathBuf::from(format!("C:/v/{name}")),
            name: name.into(),
            size_bytes: size,
            modified: SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_100 - age),
        }
    }

    #[test]
    fn unchanged_scan_is_none() {
        let l = vec![e("a.mp4", 1, 0), e("b.mp4", 2, 10)];
        assert_eq!(diff_scan(&l, &l.clone()), ScanDiff::None);
        assert_eq!(diff_scan(&[], &[]), ScanDiff::None);
    }

    #[test]
    fn growing_active_file_updates_only_its_row() {
        let old = vec![e("a.mp4", 100, 0), e("b.mp4", 2, 10)];
        let new = vec![e("a.mp4", 900, 0), e("b.mp4", 2, 10)];
        assert_eq!(diff_scan(&old, &new), ScanDiff::Rows(vec![0]));
    }

    #[test]
    fn added_or_removed_file_is_a_structure_change() {
        let old = vec![e("a.mp4", 1, 0), e("b.mp4", 2, 10)];
        assert_eq!(diff_scan(&old, &old[..1]), ScanDiff::Replace);
        let mut more = old.clone();
        more.insert(0, e("c.mp4", 3, 0));
        assert_eq!(diff_scan(&old, &more), ScanDiff::Replace);
        // same count, different file
        let swapped = vec![e("a.mp4", 1, 0), e("z.mp4", 2, 10)];
        assert_eq!(diff_scan(&old, &swapped), ScanDiff::Replace);
    }

    #[test]
    fn reorder_of_the_same_files_updates_rows() {
        // sorted by size, the growing file overtakes the other one: rows swap in place, the model stays
        let old = vec![e("b.mp4", 500, 10), e("a.mp4", 100, 0)];
        let new = vec![e("a.mp4", 900, 0), e("b.mp4", 500, 10)];
        assert_eq!(diff_scan(&old, &new), ScanDiff::Rows(vec![0, 1]));
    }

    #[test]
    fn resolve_delete_accepts_only_the_exact_row() {
        let l = vec![e("a.mp4", 1, 0), e("b.mp4", 2, 10)];
        let ok = resolve_delete(&l, 1, "b.mp4", None, &HashSet::new(), false).expect("matching row");
        assert_eq!(ok.name, "b.mp4");
        // index points at another file now
        assert_eq!(resolve_delete(&l, 0, "b.mp4", None, &HashSet::new(), false), Err(DeleteError::Changed));
        // out of range, negative, gone
        assert_eq!(resolve_delete(&l, 5, "b.mp4", None, &HashSet::new(), false), Err(DeleteError::Changed));
        assert_eq!(resolve_delete(&l, -1, "b.mp4", None, &HashSet::new(), false), Err(DeleteError::Changed));
        assert_eq!(resolve_delete(&l, 1, "gone.mp4", None, &HashSet::new(), false), Err(DeleteError::Changed));
    }

    #[test]
    fn resolve_delete_rejects_active_busy_and_in_flight() {
        let l = vec![e("a.mp4", 1, 0), e("b.mp4", 2, 10)];
        let a = l[0].path.clone();
        let b = l[1].path.clone();
        assert_eq!(resolve_delete(&l, 0, "a.mp4", Some(&a), &HashSet::new(), false), Err(DeleteError::Recording));
        assert!(resolve_delete(&l, 1, "b.mp4", Some(&a), &HashSet::new(), false).is_ok());
        assert_eq!(resolve_delete(&l, 1, "b.mp4", None, &HashSet::new(), true), Err(DeleteError::Busy));
        assert_eq!(resolve_delete(&l, 1, "b.mp4", None, &HashSet::from([b.clone()]), false), Err(DeleteError::InFlight));
        assert!(resolve_delete(&l, 0, "a.mp4", None, &HashSet::from([b.clone()]), false).is_ok(), "another file may be deleted meanwhile");
    }

    #[test]
    fn resolve_edit_never_acts_on_a_stale_row_and_refuses_the_live_recording() {
        let l = vec![e("a.mp4", 1, 0), e("b.mp4", 2, 10)];
        let none = HashSet::new();
        assert_eq!(resolve_edit(&l, 1, "b.mp4", None, &none).map(|x| x.name), Ok("b.mp4".to_string()));
        // the list shifted under the click: index and name no longer agree
        assert_eq!(resolve_edit(&l, 0, "b.mp4", None, &none), Err(DeleteError::Changed));
        assert_eq!(resolve_edit(&l, 7, "b.mp4", None, &none), Err(DeleteError::Changed));
        assert_eq!(resolve_edit(&l, -1, "b.mp4", None, &none), Err(DeleteError::Changed));
        assert_eq!(resolve_edit(&l, 0, "a.mp4", Some(&l[0].path), &none), Err(DeleteError::Recording));
        assert_eq!(resolve_edit(&l, 0, "a.mp4", None, &HashSet::from([l[0].path.clone()])), Err(DeleteError::InFlight));
    }

    #[test]
    fn resolve_delete_tracks_each_file_in_flight_separately() {
        let l = vec![e("a.mp4", 1, 0), e("b.mp4", 2, 10)];
        let mut in_flight = HashSet::from([l[0].path.clone(), l[1].path.clone()]);
        assert_eq!(resolve_delete(&l, 0, "a.mp4", None, &in_flight, false), Err(DeleteError::InFlight));
        assert_eq!(resolve_delete(&l, 1, "b.mp4", None, &in_flight, false), Err(DeleteError::InFlight));
        // A finishes: only A is free again, B is still guarded
        in_flight.remove(&l[0].path);
        assert!(resolve_delete(&l, 0, "a.mp4", None, &in_flight, false).is_ok());
        assert_eq!(resolve_delete(&l, 1, "b.mp4", None, &in_flight, false), Err(DeleteError::InFlight), "A's completion cleared B's guard");
    }

    #[test]
    fn dialog_follows_its_row_and_closes_only_when_it_is_gone() {
        let old = vec![e("a.mp4", 1, 0), e("b.mp4", 2, 10)];
        // a row was added above: the dialog row moved from 0 to 1
        let mut new = old.clone();
        new.insert(0, e("c.mp4", 3, 0));
        assert_eq!(remap_dialog(&old, &new, "a.mp4"), Some(1));
        assert_eq!(remap_dialog(&old, &new, "b.mp4"), Some(2));
        assert_eq!(remap_dialog(&new, &new[1..], "c.mp4"), None, "removed row closes the dialog");
    }

    #[test]
    fn dialog_closes_when_the_same_name_is_a_different_file() {
        let old = vec![e("a.mp4", 100, 50), e("b.mp4", 2, 10)];
        // deleted and recreated between two scans: same name, other size or date
        assert_eq!(remap_dialog(&old, &[e("a.mp4", 999, 50), e("b.mp4", 2, 10)], "a.mp4"), None, "different size");
        assert_eq!(remap_dialog(&old, &[e("a.mp4", 100, 5), e("b.mp4", 2, 10)], "a.mp4"), None, "different date");
        assert_eq!(remap_dialog(&old, &old.clone(), "a.mp4"), Some(0), "unchanged file stays");
        // the dialog's file is unknown to the old list (nothing to compare with): the name alone decides
        assert_eq!(remap_dialog(&[], &old, "b.mp4"), Some(1));
    }

    #[test]
    fn a_panicking_delete_becomes_an_error_and_a_good_one_passes_through() {
        assert_eq!(guard_delete(|| Ok(())), Ok(()));
        assert_eq!(guard_delete(|| Err("nope".into())), Err("nope".to_string()));
        let r = guard_delete(|| panic!("trash backend blew up"));
        assert_eq!(r, Err(DELETE_PANICKED.to_string()));
        assert_eq!(DELETE_PANICKED, "Move to the Recycle Bin failed unexpectedly");
    }

    #[test]
    fn probe_slot_runs_one_at_a_time_and_keeps_only_the_newest_request() {
        let mut s = ProbeSlot::default();
        assert_eq!(s.request("a"), Some("a"), "idle: starts at once");
        // Down held over b, c, d while a runs: nothing starts, only d waits
        assert_eq!(s.request("b"), None);
        assert_eq!(s.request("c"), None);
        assert_eq!(s.request("d"), None);
        assert_eq!(s.finish(), Some("d"), "b and c are skipped");
        assert_eq!(s.request("e"), None, "d is running");
        assert_eq!(s.finish(), Some("e"));
        assert_eq!(s.finish(), None, "nothing waiting: slot idle again");
        assert_eq!(s.request("f"), Some("f"));
    }

    #[test]
    fn auto_select_only_while_the_user_kept_their_selection() {
        let a = Path::new("C:/v/a.mp4");
        let b = Path::new("C:/v/b.mp4");
        assert!(auto_select_wanted(Some(a), Some(a)));
        assert!(auto_select_wanted(None, None));
        assert!(!auto_select_wanted(Some(a), Some(b)), "user picked b while the scan ran");
        assert!(!auto_select_wanted(None, Some(b)));
        assert!(!auto_select_wanted(Some(a), None));
    }

    #[test]
    fn run_off_thread_runs_work_elsewhere_and_delivers_the_result() {
        let here = std::thread::current().id();
        let (tx, rx) = std::sync::mpsc::channel();
        let started = run_off_thread("t", move || std::thread::current().id(), move |id| {
            let _ = tx.send((id, std::thread::current().id()));
        });
        assert!(started);
        let (work_id, done_id) = rx.recv_timeout(Duration::from_secs(5)).expect("result");
        assert_ne!(work_id, here, "the slow call ran on the calling (UI) thread");
        assert_eq!(work_id, done_id);
    }

    #[test]
    fn probe_key_tracks_file_changes_but_not_the_growing_recording() {
        let a1 = e("a.mp4", 100, 0);
        let a2 = e("a.mp4", 900, 0);
        let active = a1.path.clone();
        // finished file: a changed size or date is a different file state, so it is probed again
        assert_ne!(probe_key(&a1, None), probe_key(&a2, None));
        assert_eq!(probe_key(&a1, None), probe_key(&a1.clone(), None));
        // the active file keeps one key while it grows
        assert_eq!(probe_key(&a1, Some(&active)), probe_key(&a2, Some(&active)));
    }

    #[test]
    fn late_probe_result_is_ignored_after_selection_change() {
        let a = probe_key(&e("a.mp4", 1, 0), None);
        let b = probe_key(&e("b.mp4", 2, 10), None);
        let a_changed = probe_key(&e("a.mp4", 5, 0), None);
        assert!(keep_result(Some(&a), &a));
        assert!(!keep_result(Some(&b), &a), "result for a must not show while b is selected");
        assert!(!keep_result(Some(&a_changed), &a), "result for the old file state must not show");
        assert!(!keep_result(None, &a), "result must not show with nothing selected");
    }
}
