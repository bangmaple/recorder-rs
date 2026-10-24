//! Pure decision logic of the Videos page (no UI, no I/O): what a rescan changes, which delete requests are
//! acceptable, which probe results are still current. `src/main.rs` only applies the answers.
use crate::videos::VideoEntry;
use std::collections::HashSet;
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
    in_flight: Option<&Path>,
    busy: bool,
) -> Result<VideoEntry, DeleteError> {
    if busy {
        return Err(DeleteError::Busy);
    }
    let e = usize::try_from(index).ok().and_then(|i| entries.get(i)).filter(|e| e.name == name).ok_or(DeleteError::Changed)?;
    if active == Some(e.path.as_path()) {
        return Err(DeleteError::Recording);
    }
    if in_flight == Some(e.path.as_path()) {
        return Err(DeleteError::InFlight);
    }
    Ok(e.clone())
}

/// Row of `name` after a list change, for the open delete dialog; `None` when that file is gone (dialog closes).
pub fn remap_dialog(entries: &[VideoEntry], name: &str) -> Option<usize> {
    entries.iter().position(|e| e.name == name)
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
        let ok = resolve_delete(&l, 1, "b.mp4", None, None, false).expect("matching row");
        assert_eq!(ok.name, "b.mp4");
        // index points at another file now
        assert_eq!(resolve_delete(&l, 0, "b.mp4", None, None, false), Err(DeleteError::Changed));
        // out of range, negative, gone
        assert_eq!(resolve_delete(&l, 5, "b.mp4", None, None, false), Err(DeleteError::Changed));
        assert_eq!(resolve_delete(&l, -1, "b.mp4", None, None, false), Err(DeleteError::Changed));
        assert_eq!(resolve_delete(&l, 1, "gone.mp4", None, None, false), Err(DeleteError::Changed));
    }

    #[test]
    fn resolve_delete_rejects_active_busy_and_in_flight() {
        let l = vec![e("a.mp4", 1, 0), e("b.mp4", 2, 10)];
        let a = l[0].path.clone();
        let b = l[1].path.clone();
        assert_eq!(resolve_delete(&l, 0, "a.mp4", Some(&a), None, false), Err(DeleteError::Recording));
        assert!(resolve_delete(&l, 1, "b.mp4", Some(&a), None, false).is_ok());
        assert_eq!(resolve_delete(&l, 1, "b.mp4", None, None, true), Err(DeleteError::Busy));
        assert_eq!(resolve_delete(&l, 1, "b.mp4", None, Some(&b), false), Err(DeleteError::InFlight));
        assert!(resolve_delete(&l, 0, "a.mp4", None, Some(&b), false).is_ok(), "another file may be deleted meanwhile");
    }

    #[test]
    fn dialog_follows_its_row_and_closes_only_when_it_is_gone() {
        let l = vec![e("c.mp4", 3, 0), e("a.mp4", 1, 0), e("b.mp4", 2, 10)];
        // a row was added above: the dialog row moved from 0 to 1
        assert_eq!(remap_dialog(&l, "a.mp4"), Some(1));
        assert_eq!(remap_dialog(&l, "b.mp4"), Some(2));
        assert_eq!(remap_dialog(&l[1..], "c.mp4"), None, "removed row closes the dialog");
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
