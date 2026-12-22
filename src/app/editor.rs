//! The editor controller for any front end: the edit `Session`, the loader that says where a probe result may land,
//! the "Replace the current edit?" question and every change a page can make (`Edit`). Probing itself (ffprobe) runs on
//! a worker the front end starts; a result that arrives for a replaced session is dropped (see `editor::open::Loader`).

use super::preview::Target;
use crate::editor::adjust::Adjustments;
use crate::editor::adjust_ui;
use crate::editor::open::{opening, replace_needs_question, unreadable, Landing, Loader, Open, PendingReplace, Ticket};
use crate::editor::output_ui::{self, OutputDraftView};
use crate::editor::preview_state::frame_key;
use crate::editor::probe::MediaInfo;
use crate::editor::session::Session;
use crate::editor::view::{seek_fraction, step_playhead, trim_to_fraction, view, EditorView};
use std::path::{Path, PathBuf};

/// What a probe request does with its files.
#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    /// Start a new session (asks first if it holds work by the time the probe returns).
    Replace,
    /// The user already answered "Replace": start a new session.
    Confirmed,
    /// Join the current session.
    Add,
}

/// What `Editor::open` decided.
#[derive(Debug, PartialEq)]
pub enum OpenStep {
    /// The file is already in the session and is now selected: show the editor.
    Selected,
    /// Probe these files to replace the session.
    Load(Vec<PathBuf>),
    /// Ask "Replace the current edit?".
    Ask,
}

/// A probe the front end has to run on a worker.
#[derive(Debug)]
pub struct Probe {
    pub ticket: Ticket,
    pub paths: Vec<PathBuf>,
    /// "Opening <name>…", for a request that replaces the session.
    pub opening: Option<String>,
}

/// What the front end does after probe results arrived.
#[derive(Debug, Default)]
pub struct Landed {
    /// Status lines to show, in order.
    pub status: Vec<String>,
    /// Put up the "Replace the current edit?" question (nothing else landed).
    pub ask: bool,
    /// The request was replaced meanwhile: nothing of it may show.
    pub stale: bool,
    /// A clip was taken in.
    pub opened: bool,
    pub show_page: bool,
    /// "Opening <name>…" is still the latest status and is done.
    pub clear_opening: bool,
}

/// One change a page makes.
#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    Seek(f32),
    Step(f64),
    Split,
    RemoveSegment(i32),
    /// Part, its start (else its end), fraction of the clip.
    Trim(i32, bool, f32),
    UndoCuts,
    /// The page's slider values; stored inside the engine's ranges.
    Adjust(Adjustments),
    /// `"all"`, a section id or one slider's name.
    ResetAdjust(String),
    SelectClip(i32),
    RemoveClip(i32),
    MoveClip(i32, i32),
    Output(OutputDraftView),
}

impl Edit {
    /// Editing is locked while an export runs. Looking around (seek, select a clip) stays possible, it changes the
    /// view only.
    pub fn locked_by_export(&self) -> bool {
        !matches!(self, Edit::Seek(_) | Edit::Step(_) | Edit::SelectClip(_))
    }
}

fn index(i: i32, what: &str) -> Result<usize, String> {
    usize::try_from(i).map_err(|_| format!("No such {what}"))
}

/// Where one probed clip goes: `None` when its request was replaced meanwhile (ignore it), else the outcome.
fn land_clip(
    session: &mut Option<Session>,
    loader: &mut Loader,
    ticket: Ticket,
    path: &Path,
    info: Result<MediaInfo, String>,
) -> Option<Result<(), String>> {
    let landing = loader.land(ticket, session.is_some());
    if landing == Landing::Drop {
        return None;
    }
    Some(info.and_then(|info| match (landing, session.as_mut()) {
        (Landing::Add, Some(s)) => s.add_clip(path.to_path_buf(), info).map_err(|e| unreadable(path, &e)),
        _ => Session::open(path.to_path_buf(), info).map_err(|e| unreadable(path, &e)).map(|mut s| {
            (s.sub_model, s.sub_language) = crate::transcript::choice();
            *session = Some(s);
            loader.opened(ticket);
        }),
    }))
}

#[derive(Default)]
pub struct Editor {
    pub session: Option<Session>,
    pub loader: Loader,
    /// Files waiting for the "Replace the current edit?" answer.
    pub pending: PendingReplace,
    /// Status generation right after "Opening <name>…" was shown.
    pub opening_gen: Option<u64>,
}

impl Editor {
    /// Opens `paths` (Edit in Videos). A lone file that is already in the session is just selected. If the session
    /// holds work the user is asked first and nothing changes until they answer; otherwise a new session replaces it.
    pub fn open(&mut self, paths: Vec<PathBuf>) -> OpenStep {
        match self.pending.request(self.session.as_ref(), paths) {
            Open::Select(i) => {
                if let Some(s) = self.session.as_mut() {
                    s.select(i);
                }
                OpenStep::Selected
            }
            Open::Replace(paths) => OpenStep::Load(paths),
            Open::Ask => OpenStep::Ask,
        }
    }

    /// "Replace" was answered: the files to probe as `Mode::Confirmed`.
    pub fn confirm_replace(&mut self) -> Option<Vec<PathBuf>> {
        self.pending.confirm()
    }

    /// "Keep editing" was answered.
    pub fn cancel_replace(&mut self) {
        self.pending.cancel();
    }

    /// A probe of `paths` to be landed as `mode` says; `None` when every file is already being probed.
    /// A file that is already being probed for a current request is not probed again.
    pub fn begin_probe(&mut self, paths: Vec<PathBuf>, mode: Mode) -> Option<Probe> {
        let paths = self.loader.not_in_flight(paths);
        if paths.is_empty() {
            return None;
        }
        let ticket = match mode {
            Mode::Replace => self.loader.begin_replace(),
            Mode::Confirmed => self.loader.begin_confirmed_replace(),
            Mode::Add => self.loader.begin_add(),
        };
        for p in &paths {
            self.loader.probe_started(p, ticket);
        }
        let opening = (mode != Mode::Add).then(|| opening(&paths));
        Some(Probe { ticket, paths, opening })
    }

    /// The status generation right after `Probe::opening` was shown.
    pub fn set_opening_gen(&mut self, gen: u64) {
        self.opening_gen = Some(gen);
    }

    /// The worker for `probe` could not start.
    pub fn probe_failed(&mut self, probe: &Probe) {
        for p in &probe.paths {
            self.loader.probe_finished(p, probe.ticket);
        }
    }

    /// Probe results arrived. Unreadable clips are skipped and named in the status. The first clip of an Edit
    /// (replace) request that lands shows the editor. `status_gen`: the generation of the status shown now.
    pub fn landed(&mut self, ticket: Ticket, results: Vec<(PathBuf, Result<MediaInfo, String>)>, status_gen: u64) -> Landed {
        for (path, _) in &results {
            self.loader.probe_finished(path, ticket);
        }
        if let Some(landed) = self.ask_before_replacing(ticket, &results, status_gen) {
            return landed;
        }
        let mut out = Landed::default();
        let mut failures = Vec::new();
        for (path, info) in results {
            match land_clip(&mut self.session, &mut self.loader, ticket, &path, info) {
                None => {
                    out.stale = true; // the request was replaced: nothing of it may show
                    return out;
                }
                Some(Err(msg)) => failures.push(msg),
                Some(Ok(())) => out.opened = true,
            }
        }
        let failed = !failures.is_empty();
        if failed {
            out.status.push(failures.join("; "));
        }
        if out.opened && ticket.is_replace() {
            out.show_page = true;
            // "Opening <name>…" is done, unless something else has been said since it was shown
            out.clear_opening = self.opening_gen.take() == Some(status_gen) && !failed;
        }
        out
    }

    /// A replace request whose probe returns after the session became dirty must not wipe it: the files go through the
    /// "Replace the current edit?" question like a fresh Edit would (a lone file the session already holds is only
    /// selected). `Some` when that happened (nothing else may land). Only files that probed fine count: a failure has
    /// nothing to replace the session with.
    fn ask_before_replacing(&mut self, ticket: Ticket, results: &[(PathBuf, Result<MediaInfo, String>)], status_gen: u64) -> Option<Landed> {
        let readable: Vec<PathBuf> = results.iter().filter(|(_, info)| info.is_ok()).map(|(p, _)| p.clone()).collect();
        if readable.is_empty() {
            return None; // nothing would replace the session: the failures show as usual
        }
        let ask = ticket.is_replace() && replace_needs_question(self.loader.land(ticket, self.session.is_some()), ticket, self.session.as_ref());
        if !ask {
            return None;
        }
        let decision = self.pending.request(self.session.as_ref(), readable);
        if let (Open::Select(i), Some(s)) = (&decision, self.session.as_mut()) {
            s.select(*i);
        }
        // "Opening <name>…" is done, unless something else has been said since it was shown
        let clear_opening = self.opening_gen.take() == Some(status_gen);
        match decision {
            Open::Replace(_) => None,
            Open::Select(_) => Some(Landed { show_page: true, clear_opening, ..Landed::default() }),
            Open::Ask => Some(Landed { ask: true, clear_opening, ..Landed::default() }),
        }
    }

    /// Applies `edit`. `Ok(true)`: the session may have changed; `Ok(false)`: no session, locked by the export, or an
    /// unknown reset target. `Err`: the refusal for the status line.
    pub fn apply(&mut self, exporting: bool, edit: Edit) -> Result<bool, String> {
        if exporting && edit.locked_by_export() {
            return Ok(false);
        }
        let Some(s) = self.session.as_mut() else { return Ok(false) };
        match edit {
            Edit::Seek(f) => seek_fraction(s, f),
            Edit::Step(d) => step_playhead(s, d),
            Edit::Split => s.split_at_playhead()?,
            Edit::RemoveSegment(i) => s.remove_segment(index(i, "part")?)?,
            Edit::Trim(i, start, f) => trim_to_fraction(s, index(i, "part")?, start, f),
            Edit::UndoCuts => s.undo_cuts(),
            Edit::Adjust(a) => s.adjust = adjust_ui::clamped(&a),
            Edit::ResetAdjust(target) => return Ok(adjust_ui::reset(&mut s.adjust, &target)),
            Edit::SelectClip(i) => {
                s.select(index(i, "clip")?);
            }
            Edit::RemoveClip(i) => s.remove_clip(index(i, "clip")?)?,
            Edit::MoveClip(a, b) => {
                s.move_clip(index(a, "clip")?, index(b, "clip")?);
            }
            Edit::Output(v) => output_ui::apply_output(s, v),
        }
        Ok(true)
    }

    /// What the page shows; `None` without a session.
    pub fn view(&self) -> Option<EditorView> {
        self.session.as_ref().map(view)
    }

    /// What the preview should show.
    pub fn target(&self) -> Option<Target> {
        self.session.as_ref().map(|s| Target { key: frame_key(s), adjust: s.adjust.clone() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(dur: f64) -> MediaInfo {
        MediaInfo { duration_s: dur, width: 1280, height: 720, fps: 30.0, fps_num: 30, fps_den: 1, pix_fmt: "yuv420p".into(), vcodec: "h264".into(), acodec: None, bit_rate: None, size_bytes: 0 }
    }

    fn opened() -> Editor {
        let mut e = Editor::default();
        let p = e.begin_probe(vec!["a.mp4".into()], Mode::Replace).unwrap();
        assert!(e.landed(p.ticket, vec![("a.mp4".into(), Ok(info(10.0)))], 0).opened);
        e
    }

    #[test]
    fn a_locked_editor_ignores_cuts_but_still_seeks() {
        let mut e = opened();
        assert_eq!(e.apply(true, Edit::Split), Ok(false));
        assert_eq!(e.apply(true, Edit::Seek(0.5)), Ok(true));
        assert_eq!(e.view().unwrap().segments.len(), 1);
        assert_eq!(e.apply(false, Edit::Split), Ok(true));
        assert_eq!(e.view().unwrap().segments, vec![(0.0, 0.5), (0.5, 1.0)]);
    }

    #[test]
    fn a_dirty_session_asks_before_a_late_replace() {
        let mut e = opened();
        let p = e.begin_probe(vec!["b.mp4".into()], Mode::Replace).unwrap();
        assert_eq!(p.opening.as_deref(), Some("Opening b.mp4…"));
        e.apply(false, Edit::Seek(0.5)).unwrap();
        e.apply(false, Edit::Split).unwrap();
        let l = e.landed(p.ticket, vec![("b.mp4".into(), Ok(info(10.0)))], 0);
        assert!(l.ask && !l.opened);
        let names: Vec<String> = e.view().unwrap().clips.into_iter().map(|c| c.0).collect();
        assert_eq!(names, ["a.mp4"]);
    }

    #[test]
    fn bad_index_is_refused() {
        assert_eq!(opened().apply(false, Edit::RemoveClip(-1)), Err("No such clip".into()));
    }
}
