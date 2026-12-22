//! The Videos / Images / Audios list: the listed entries, rescans, selection and details probe, delete and copy rules.

use crate::i18n::tr;
use crate::videos::{self, MediaKind, SortBy, VideoEntry};
use crate::videos_state::{auto_select_wanted, diff_scan, keep_result, probe_key, remap_dialog, resolve_delete, resolve_edit, DeleteError, ProbeKey, ProbeSlot, ScanDiff};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub const SORTS: [SortBy; 3] = [SortBy::Date, SortBy::Name, SortBy::Size];

/// Largest decoded image (32-bit) put on the clipboard.
pub const COPY_MAX_BYTES: u64 = 32 << 20;

/// Clipboard image payload of a PNG (decode, BGRA swap, `platform::clipboard::image_payload`), all on the calling worker; declines above `max_bytes`.
pub fn copy_payload(path: &Path, max_bytes: u64) -> Result<Vec<u8>, String> {
    let (w, h, mut px) = videos::decode_preview(path, 4096)?;
    if w as u64 * h as u64 * 4 > max_bytes {
        return Err(tr("Image too large to copy").into_owned()); // tr
    }
    px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
    Ok(crate::platform::clipboard::image_payload(w, h, &px))
}

/// Status text for an Edit click that could not open the file (`None`: nothing to say, e.g. it is being deleted).
pub fn edit_refusal(err: &DeleteError, name: &str) -> Option<String> {
    match err {
        DeleteError::Recording => Some(crate::i18n::trf("{0} is being recorded", &[&name])),
        DeleteError::Changed => Some(crate::i18n::tr("That file changed — nothing opened").into_owned()),
        DeleteError::Busy | DeleteError::InFlight => None,
    }
}

/// UI-thread state of the Videos page: the listed entries (in display order) and the selected file.
pub struct Library {
    pub entries: Vec<VideoEntry>,
    pub selected: Option<PathBuf>,
    /// Identity of the file whose details are shown or being probed.
    pub shown: Option<ProbeKey>,
    /// File to select (and re-probe) when the next scan lands, e.g. the recording that just stopped.
    /// With the selection at the time of the request: if the user picks another file meanwhile, it is left alone.
    pub pending_select: Option<(PathBuf, Option<PathBuf>)>,
    /// The recording in progress (cannot be deleted; not re-probed while it grows).
    pub active: Option<PathBuf>,
    /// Files being moved to the Recycle Bin (several deletes can be in flight; each clears only its own mark).
    pub deleting: HashSet<PathBuf>,
    /// Details probes: one at a time, newest wins.
    pub probe: ProbeSlot<(PathBuf, ProbeKey)>,
    /// Bumped per scan; a result from an older scan is dropped.
    pub generation: u64,
    /// Which Home tab's files are listed.
    pub kind: MediaKind,
}

impl Default for Library {
    fn default() -> Self {
        Library { entries: Vec::new(), selected: None, shown: None, pending_select: None, active: None, deleting: HashSet::new(), probe: Default::default(), generation: 0, kind: MediaKind::Video }
    }
}

/// What the newly selected row needs besides being marked. Anything but no change first clears the details and preview.
#[derive(Debug, PartialEq)]
pub enum Selection {
    Clear,
    /// Probe its details (`probe_request`).
    Video(PathBuf, ProbeKey),
    Audio { transcript: bool },
    /// Decode its preview; show it only if `keeps(key)`.
    Image(PathBuf, ProbeKey),
}

/// What a landed scan changed.
pub struct Applied {
    /// `None`: nothing to repaint. The entries are already the new ones.
    pub diff: ScanDiff,
    /// The row to mark (`None`: no row).
    pub selected: Option<usize>,
    /// The open delete dialog follows its file: its new row, or `Some(None)` when it is gone or was replaced.
    pub dialog: Option<Option<usize>>,
}

impl Library {
    /// Starts a rescan: its generation and kind. `select` (if any) is selected when the result lands.
    pub fn begin_scan(&mut self, select: Option<PathBuf>) -> (u64, MediaKind) {
        if let Some(p) = select {
            self.pending_select = Some((p, self.selected.clone()));
        }
        self.generation += 1;
        (self.generation, self.kind)
    }

    /// Takes a scan result (`None`: a newer scan was started since). `dialog_name`: the open delete dialog's file.
    /// The caller then marks `selected` and calls `select` with it.
    pub fn apply_scan(&mut self, gen: u64, mut list: Vec<VideoEntry>, sort: SortBy, dialog_name: Option<&str>) -> Option<Applied> {
        videos::sort(&mut list, sort);
        if gen != self.generation {
            return None;
        }
        let selected_now = self.selected.clone();
        let forced = self.pending_select.take().filter(|(_, at)| auto_select_wanted(at.as_deref(), selected_now.as_deref())).map(|(p, _)| p);
        if forced.is_some() {
            self.shown = None; // re-select and re-probe even if it is the same file
        }
        let want = forced.or_else(|| self.selected.clone());
        let diff = diff_scan(&self.entries, &list);
        let changed = !matches!(diff, ScanDiff::None);
        // the open delete dialog follows its file (by name, size and date) through the change
        let dialog = dialog_name.filter(|_| changed).map(|n| remap_dialog(&self.entries, &list, n));
        if changed {
            self.entries = list;
        }
        Some(Applied { diff, selected: self.position(want.as_deref()), dialog })
    }

    pub fn position(&self, path: Option<&Path>) -> Option<usize> {
        path.and_then(|p| self.entries.iter().position(|e| e.path == p))
    }

    pub fn entry(&self, i: i32) -> Option<VideoEntry> {
        usize::try_from(i).ok().and_then(|i| self.entries.get(i).cloned())
    }

    /// Selects a row. `None`: the same file as before, nothing to do.
    pub fn select(&mut self, index: Option<usize>) -> Option<Selection> {
        let entry = index.and_then(|i| self.entries.get(i));
        let key = entry.map(|e| probe_key(e, self.active.as_deref()));
        self.selected = entry.map(|e| e.path.clone());
        if self.shown == key {
            return None;
        }
        self.shown = key.clone();
        let (Some(entry), Some(key)) = (entry, key) else { return Some(Selection::Clear) };
        Some(match self.kind {
            MediaKind::Video => Selection::Video(entry.path.clone(), key),
            MediaKind::Audio => Selection::Audio { transcript: entry.path.with_extension("srt").is_file() },
            MediaKind::Image => Selection::Image(entry.path.clone(), key),
        })
    }

    /// Re-sorts the entries; the caller repaints every row and marks `selected` again.
    pub fn sort(&mut self, by: SortBy) {
        videos::sort(&mut self.entries, by);
    }

    /// Switches the listed kind: the old entries and selection go. False: already that kind.
    pub fn set_kind(&mut self, k: MediaKind) -> bool {
        if self.kind == k {
            return false;
        }
        self.kind = k;
        self.entries.clear();
        self.selected = None;
        self.shown = None;
        self.pending_select = None;
        true
    }

    pub fn resolve_delete(&self, i: i32, name: &str, busy: bool) -> Result<VideoEntry, DeleteError> {
        resolve_delete(&self.entries, i, name, self.active.as_deref(), &self.deleting, busy)
    }

    pub fn resolve_edit(&self, i: i32, name: &str) -> Result<VideoEntry, DeleteError> {
        resolve_edit(&self.entries, i, name, self.active.as_deref(), &self.deleting)
    }

    /// The row for Copy: like Edit, but the file being recorded is no image and not excluded.
    pub fn resolve_copy(&self, i: i32, name: &str) -> Result<VideoEntry, DeleteError> {
        resolve_edit(&self.entries, i, name, None, &self.deleting)
    }

    pub fn begin_delete(&mut self, p: PathBuf) {
        self.deleting.insert(p);
    }

    pub fn end_delete(&mut self, p: &Path) {
        self.deleting.remove(p);
    }

    /// Whether a late probe or preview result still belongs to the shown file.
    pub fn keeps(&self, key: &ProbeKey) -> bool {
        keep_result(self.shown.as_ref(), key)
    }

    /// One ffprobe at a time (holding Down must not spawn one per row, least of all while recording): a request
    /// made while one runs replaces the waiting one, and the newest starts when the running one ends.
    pub fn probe_request(&mut self, job: (PathBuf, ProbeKey)) -> Option<(PathBuf, ProbeKey)> {
        self.probe.request(job)
    }

    pub fn probe_finish(&mut self) -> Option<(PathBuf, ProbeKey)> {
        self.probe.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    fn entry(name: &str) -> VideoEntry {
        VideoEntry { name: name.into(), path: PathBuf::from(name), size_bytes: 1, modified: SystemTime::UNIX_EPOCH }
    }

    #[test]
    fn edit_refusals_are_named() {
        assert_eq!(edit_refusal(&DeleteError::Recording, "a.mp4").as_deref(), Some("a.mp4 is being recorded"));
        assert_eq!(edit_refusal(&DeleteError::Changed, "a.mp4").as_deref(), Some("That file changed — nothing opened"));
        assert_eq!(edit_refusal(&DeleteError::InFlight, "a.mp4"), None);
        assert_eq!(edit_refusal(&DeleteError::Busy, "a.mp4"), None);
    }

    /// The clipboard payload header: a 40-byte BITMAPINFOHEADER on Windows, width and height as two `u32` elsewhere.
    const PAYLOAD_HEADER: usize = if cfg!(windows) { 40 } else { 8 };

    #[test]
    fn copy_declines_above_the_cap_and_builds_the_dib_off_the_ui_thread() {
        let d = std::env::temp_dir().join(format!("recorder-test-{}-copycap", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("a.png");
        let mut enc = png::Encoder::new(std::fs::File::create(&p).unwrap(), 4, 2);
        enc.set_color(png::ColorType::Rgba);
        enc.write_header().unwrap().write_image_data(&[255u8; 32]).unwrap();
        assert_eq!(copy_payload(&p, 31), Err("Image too large to copy".to_string()));
        assert_eq!(copy_payload(&p, 32).unwrap().len(), PAYLOAD_HEADER + 32);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn stale_scan_is_dropped() {
        let mut l = Library::default();
        let (old, _) = l.begin_scan(None);
        let (new, _) = l.begin_scan(None);
        assert!(l.apply_scan(old, vec![entry("a.mp4")], SortBy::Name, None).is_none());
        assert!(l.entries.is_empty());
        assert!(l.apply_scan(new, vec![entry("a.mp4")], SortBy::Name, None).is_some());
        assert_eq!(l.entries.len(), 1);
    }

    #[test]
    fn switching_kind_clears_entries_and_selection() {
        let mut l = Library { entries: vec![entry("a.mp4")], ..Default::default() };
        assert!(matches!(l.select(Some(0)), Some(Selection::Video(..))));
        assert_eq!(l.select(Some(0)), None, "unchanged");
        assert!(!l.set_kind(MediaKind::Video));
        assert!(l.set_kind(MediaKind::Image));
        assert!(l.entries.is_empty() && l.selected.is_none() && l.shown.is_none());
    }

    #[test]
    fn a_deleting_row_cannot_be_deleted_twice() {
        let mut l = Library { entries: vec![entry("a.mp4")], ..Default::default() };
        assert!(l.resolve_delete(0, "a.mp4", false).is_ok());
        l.begin_delete("a.mp4".into());
        assert!(matches!(l.resolve_delete(0, "a.mp4", false), Err(DeleteError::InFlight)));
        l.end_delete(Path::new("a.mp4"));
        assert!(l.resolve_delete(0, "a.mp4", false).is_ok());
    }
}
