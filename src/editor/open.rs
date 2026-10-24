//! Opening clips into the editor: probing a path, and deciding where a probe result that arrives later may land.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::probe::{probe, MediaInfo};
use super::session::Session;

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// Status text for a file the editor could not take (unreadable, no duration, too short).
pub fn unreadable(path: &Path, err: &str) -> String {
    format!("Could not read {}: {err}", file_name(path))
}

/// Status text while the first clip of an Edit is being probed.
pub fn opening(paths: &[PathBuf]) -> String {
    match paths {
        [one] => format!("Opening {}…", file_name(one)),
        _ => format!("Opening {} files…", paths.len()),
    }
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
    /// The user already answered "Replace" for this request: it lands over work without asking again.
    confirmed: bool,
}

impl Ticket {
    /// A request that starts a new session (Edit), not one that extends it (Add files).
    pub fn is_replace(&self) -> bool {
        self.replace
    }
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
    /// Probes on workers right now, with the request each was started for.
    probing: HashMap<PathBuf, Ticket>,
}

impl Loader {
    /// A replace request: results of every earlier request are dropped from now on.
    pub fn begin_replace(&mut self) -> Ticket {
        self.gen += 1;
        Ticket { gen: self.gen, replace: true, confirmed: false }
    }

    /// A replace request the user has confirmed ("Replace" in the question).
    pub fn begin_confirmed_replace(&mut self) -> Ticket {
        Ticket { confirmed: true, ..self.begin_replace() }
    }

    pub fn begin_add(&self) -> Ticket {
        Ticket { gen: self.gen, replace: false, confirmed: false }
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

    /// Whether a probe of `path` is running for a request that is still current. A new request for it is redundant;
    /// one whose request was replaced since is not (its result will be dropped, so the file must be asked for again).
    pub fn in_flight(&self, path: &Path) -> bool {
        self.probing.get(path).is_some_and(|t| t.gen == self.gen)
    }

    /// `paths` without the ones already being probed.
    pub fn not_in_flight(&self, paths: Vec<PathBuf>) -> Vec<PathBuf> {
        paths.into_iter().filter(|p| !self.in_flight(p)).collect()
    }

    pub fn probe_started(&mut self, path: &Path, t: Ticket) {
        self.probing.insert(path.to_path_buf(), t);
    }

    /// The probe of `path` for `t` returned (whether or not its result is still wanted).
    pub fn probe_finished(&mut self, path: &Path, t: Ticket) {
        if self.probing.get(path) == Some(&t) {
            self.probing.remove(path);
        }
    }

    /// The session was opened for `t` (a failed open leaves the old session and the next clip may still replace it).
    pub fn opened(&mut self, t: Ticket) {
        if t.replace {
            self.replaced = t.gen;
        }
    }
}

/// Whether a probe result that would start a new session must ask first: the session became dirty after the request
/// was made (the answer was "no work" then), so landing it would throw the new work away. A confirmed request does not.
pub fn replace_needs_question(landing: Landing, ticket: Ticket, session: Option<&Session>) -> bool {
    landing == Landing::Open && !ticket.confirmed && session.is_some_and(Session::is_dirty)
}

/// What an open request (Edit in Videos) does.
#[derive(Debug, PartialEq, Eq)]
pub enum Open {
    /// Start a new session with these files.
    Replace(Vec<PathBuf>),
    /// The file is already in the session: select this clip.
    Select(usize),
    /// The session holds work: ask first (the files wait in `PendingReplace`).
    Ask,
}

/// The files waiting for the "Replace the current edit?" answer.
#[derive(Debug, Default)]
pub struct PendingReplace(Option<Vec<PathBuf>>);

impl PendingReplace {
    /// A newer request while the question is up replaces the waiting files.
    pub fn request(&mut self, session: Option<&Session>, paths: Vec<PathBuf>) -> Open {
        if let (Some(s), [p]) = (session, paths.as_slice()) {
            if let Some(i) = s.index_of(p) {
                return Open::Select(i);
            }
        }
        if session.is_some_and(Session::is_dirty) {
            self.0 = Some(paths);
            Open::Ask
        } else {
            self.0 = None;
            Open::Replace(paths)
        }
    }

    /// "Replace": the files to open, once.
    pub fn confirm(&mut self) -> Option<Vec<PathBuf>> {
        self.0.take()
    }

    /// "Keep editing": the session stays as it is.
    pub fn cancel(&mut self) {
        self.0 = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(dur: f64) -> MediaInfo {
        MediaInfo {
            duration_s: dur,
            width: 640,
            height: 360,
            fps: 30.0,
            fps_num: 30,
            fps_den: 1,
            pix_fmt: "yuv420p".into(),
            vcodec: "h264".into(),
            acodec: None,
            bit_rate: None,
            size_bytes: 0,
        }
    }

    fn session() -> Session {
        Session::open("D:/v/a.mp4".into(), info(10.0)).unwrap_or_else(|e| panic!("{e}"))
    }

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn pending_replace_state_machine() {
        let mut pending = PendingReplace::default();
        // no session, or a clean one: replace at once, no question
        assert_eq!(pending.request(None, vec![p("D:/v/b.mp4")]), Open::Replace(vec![p("D:/v/b.mp4")]));
        let mut s = session();
        assert_eq!(pending.request(Some(&s), vec![p("D:/v/b.mp4")]), Open::Replace(vec![p("D:/v/b.mp4")]));
        assert_eq!(pending.confirm(), None, "nothing waits after an immediate replace");
        // a file that is already open is only selected, clean or dirty
        assert_eq!(s.add_clip("D:/v/b.mp4".into(), info(5.0)), Ok(()));
        assert_eq!(pending.request(Some(&s), vec![p("D:/v/b.mp4")]), Open::Select(1));
        // a session with work: ask, and keep the files
        assert_eq!(pending.request(Some(&s), vec![p("D:/v/c.mp4")]), Open::Ask);
        // Cancel keeps the session and forgets the files; Replace afterwards has nothing to open
        pending.cancel();
        assert_eq!(pending.confirm(), None);
        // a second request while the question is up replaces the waiting files
        assert_eq!(pending.request(Some(&s), vec![p("D:/v/c.mp4")]), Open::Ask);
        assert_eq!(pending.request(Some(&s), vec![p("D:/v/d.mp4")]), Open::Ask);
        assert_eq!(pending.confirm(), Some(vec![p("D:/v/d.mp4")]));
        assert_eq!(pending.confirm(), None, "the answer is used once");
        // several files at once are never "already open"
        assert_eq!(pending.request(Some(&s), vec![p("D:/v/b.mp4"), p("D:/v/e.mp4")]), Open::Ask);
        // a cut makes a single-clip session dirty too
        let mut one = session();
        one.set_playhead(4.0);
        assert_eq!(one.split_at_playhead(), Ok(()));
        pending.cancel();
        assert_eq!(pending.request(Some(&one), vec![p("D:/v/b.mp4")]), Open::Ask);
    }

    #[test]
    fn a_late_replace_landing_over_a_dirty_session_must_ask() {
        let mut l = Loader::default();
        let t = l.begin_replace();
        let mut s = session();
        assert!(!replace_needs_question(l.land(t, true), t, Some(&s)), "a clean session is replaced without a question");
        s.set_playhead(4.0);
        assert_eq!(s.split_at_playhead(), Ok(())); // work done while the probe was running
        assert!(replace_needs_question(l.land(t, true), t, Some(&s)));
        assert!(!replace_needs_question(l.land(t, false), t, None), "no session: nothing to lose");
        let stale = t;
        let _newer = l.begin_replace();
        assert!(!replace_needs_question(l.land(stale, true), stale, Some(&s)), "a dropped result never asks");
        // the user already said "Replace": the landing opens over the work
        let mut l = Loader::default();
        let ok = l.begin_confirmed_replace();
        assert_eq!(l.land(ok, true), Landing::Open);
        assert!(!replace_needs_question(l.land(ok, true), ok, Some(&s)));
        // an Add landing extends the session and never asks
        let mut l = Loader::default();
        let open = l.begin_replace();
        l.opened(open);
        assert!(!{ let add = l.begin_add(); replace_needs_question(l.land(add, true), add, Some(&s)) });
        assert!(!replace_needs_question(l.land(open, true), open, Some(&s)), "the rest of a replace that opened joins it");
    }

    #[test]
    fn a_probe_for_the_same_path_in_flight_is_not_started_again() {
        let mut l = Loader::default();
        let (a, b) = (p("D:/v/a.mp4"), p("D:/v/b.mp4"));
        let t = l.begin_replace();
        l.probe_started(&a, t);
        assert_eq!(l.not_in_flight(vec![a.clone(), b.clone()]), vec![b.clone()], "the same path is ignored, others go on");
        l.probe_finished(&a, t);
        assert_eq!(l.not_in_flight(vec![a.clone()]), vec![a.clone()], "free again once it returned");
        // a probe whose request was replaced meanwhile is stale: asking for that file again must work
        l.probe_started(&a, t);
        let _newer = l.begin_replace();
        assert_eq!(l.not_in_flight(vec![a.clone()]), vec![a.clone()]);
        // finishing a stale probe does not clear a newer one for the same path
        let t2 = l.begin_replace();
        l.probe_started(&a, t2);
        l.probe_finished(&a, t);
        assert!(l.in_flight(&a));
        l.probe_finished(&a, t2);
        assert!(!l.in_flight(&a));
    }

    #[test]
    fn opening_status_names_the_file() {
        assert_eq!(opening(&[p("D:/v/a.mp4")]), "Opening a.mp4…");
        assert_eq!(opening(&[p("D:/v/a.mp4"), p("b.mp4")]), "Opening 2 files…");
    }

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
