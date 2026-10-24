//! Opening clips into the editor: probing a path, and deciding where a probe result that arrives later may land.

use std::path::Path;

use super::probe::{probe, MediaInfo};
use super::session::Session;

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// Status text for a file the editor could not take (unreadable, no duration, too short).
pub fn unreadable(path: &Path, err: &str) -> String {
    format!("Could not read {}: {err}", file_name(path))
}

/// ffprobe `path`; the error is already the status text.
pub fn read_clip(path: &Path) -> Result<MediaInfo, String> {
    probe(path).map_err(|e| unreadable(path, &e))
}

/// A new session from one file (blocking: runs ffprobe).
pub fn open_session_from_path(path: &Path) -> Result<Session, String> {
    let info = read_clip(path)?;
    Session::open(path.to_path_buf(), info).map_err(|e| unreadable(path, &e))
}

/// What a probe request was made for. A `replace` request (Edit in Videos) starts a new session; an add request
/// (Add files) extends the current one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticket {
    gen: u64,
    replace: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Landing {
    /// The request was overtaken by a newer replace: ignore the result.
    Drop,
    /// Start a new session with this clip.
    Open,
    /// Append this clip to the current session.
    Add,
}

/// Generation bookkeeping for probes that finish on workers (UI thread only).
#[derive(Debug, Default)]
pub struct Loader {
    gen: u64,
    /// The generation whose first clip has already replaced the session.
    replaced: u64,
}

impl Loader {
    /// A replace request: results of every earlier request are dropped from now on.
    pub fn begin_replace(&mut self) -> Ticket {
        self.gen += 1;
        Ticket { gen: self.gen, replace: true }
    }

    pub fn begin_add(&self) -> Ticket {
        Ticket { gen: self.gen, replace: false }
    }

    /// Where a probed clip goes. The first clip of a replace request opens; the rest of that request, and every add
    /// request, append (or open, when there is no session yet).
    pub fn land(&self, t: Ticket, has_session: bool) -> Landing {
        if t.gen != self.gen {
            Landing::Drop
        } else if (t.replace && self.replaced != t.gen) || !has_session {
            Landing::Open
        } else {
            Landing::Add
        }
    }

    /// The session was opened for `t` (a failed open leaves the old session and the next clip may still replace it).
    pub fn opened(&mut self, t: Ticket) {
        if t.replace {
            self.replaced = t.gen;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreadable_names_the_file_and_keeps_the_reason() {
        assert_eq!(unreadable(Path::new("D:/v/clip.mp4"), "no video stream"), "Could not read clip.mp4: no video stream");
        assert_eq!(unreadable(Path::new("clip.mp4"), "Clip is too short to edit"), "Could not read clip.mp4: Clip is too short to edit");
    }

    #[test]
    fn late_probe_for_a_replaced_session_is_dropped() {
        let mut l = Loader::default();
        let first = l.begin_replace();
        let second = l.begin_replace(); // Edit on another file before the first probe returned
        assert_eq!(l.land(first, false), Landing::Drop);
        assert_eq!(l.land(second, false), Landing::Open);
        l.opened(second);
        assert_eq!(l.land(second, true), Landing::Add, "a later clip of the same request joins");
        assert_eq!(l.land(first, true), Landing::Drop, "still dropped after the new session exists");
    }

    #[test]
    fn add_files_results_die_with_the_session_they_were_picked_for() {
        let mut l = Loader::default();
        let open = l.begin_replace();
        l.opened(open);
        let add = l.begin_add();
        assert_eq!(l.land(add, true), Landing::Add);
        let _ = l.begin_replace(); // another recording opened meanwhile
        assert_eq!(l.land(add, true), Landing::Drop);
    }

    #[test]
    fn add_without_a_session_opens_and_a_failed_open_does_not_burn_the_replace() {
        let mut l = Loader::default();
        assert_eq!(l.land(l.begin_add(), false), Landing::Open);
        let t = l.begin_replace();
        // the first file of the request fails (nothing calls `opened`): the next one still replaces the old session
        assert_eq!(l.land(t, true), Landing::Open);
        assert_eq!(l.land(t, true), Landing::Open);
        l.opened(t);
        assert_eq!(l.land(t, true), Landing::Add);
        // an add made after a failed replace must not wipe the old session
        let mut l = Loader::default();
        let old = l.begin_replace();
        l.opened(old);
        let _failed = l.begin_replace();
        assert_eq!(l.land(l.begin_add(), true), Landing::Add);
    }
}
