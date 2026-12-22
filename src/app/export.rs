//! The export job of the editor page for any front end: the Export button's refusals, the worker that runs
//! `editor::flow::run_export_flow`, the progress / Cancel / result bar, and the bounded wait when the app closes.
//! No toolkit.
//!
//! The worker sees nothing but the `Snapshot` taken when Export was pressed, so the page stays consistent whatever
//! happens to the session meanwhile. Workers and the delivery of their messages are parameters, so tests run the
//! whole flow without threads, windows or ffmpeg.

pub use super::dialogs::Spawner;
use crate::editor::flow::{cancel_all, run_export_flow, wait_until_idle, FlowResult, Snapshot, Steps};
use crate::editor::output_ui;
use crate::editor::session::Session;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// How long closing the app waits for the export and the model download to stop after asking them to.
pub const CLOSE_WAIT: Duration = Duration::from_secs(5);

/// What the progress / Cancel / result bar shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExportView {
    pub exporting: bool,
    pub cancelling: bool,
    pub progress: f32,
    pub stage: String,
    pub result: String,
    pub warning: String,
    pub failed: bool,
    pub can_reveal: bool,
    pub blocked: bool,
}

/// Why Export may be refused, as the front end knows it when the button is pressed.
pub struct Gate {
    pub update_blocked: Option<&'static str>,
    pub recording: bool,
    pub agent_busy: bool,
}

/// The one export that runs: its cancel flag, and a flag the worker clears itself when it has stopped (what closing
/// the app waits on; it must work with no event loop left to deliver the result).
struct Run {
    cancel: Arc<AtomicBool>,
    working: Arc<AtomicBool>,
}

/// Messages from the worker to the UI thread.
pub enum Update {
    Progress(f64),
    Stage(String),
    Finished(Outcome),
}

/// How the flow ended, with what the page needs to show it (the size is read on the worker).
pub struct Outcome {
    result: Result<FlowResult, String>,
    megabytes: f64,
}

/// Delivers a worker's message to the UI thread.
pub type Post = Arc<dyn Fn(Update) + Send + Sync>;

/// `Saved <path> (<MB> MB)`, like the recorder's stop line.
pub fn saved_text(video: &Path, megabytes: f64) -> String {
    crate::i18n::trf("Saved {0} ({1} MB)", &[&video.display(), &format!("{megabytes:.1}")])
}

/// The warning line: a temporary file that could not be deleted, then the flow's notes.
pub fn warning_text(r: &FlowResult) -> String {
    let mut lines = Vec::new();
    if let Some(p) = &r.leftover_part {
        lines.push(crate::i18n::trf("Could not delete the temporary file {0}", &[&p.display()]));
    }
    lines.extend(r.notes.iter().cloned());
    lines.join("\n")
}

#[derive(Default)]
pub struct Export {
    pub view: ExportView,
    run: Option<Run>,
    /// The file the last successful export made (what "Show in Videos" selects).
    last_video: Option<PathBuf>,
    /// The result line currently shows "this session cannot be exported" (so it is cleared when that stops being true).
    blocked_shown: bool,
}

impl Export {
    /// The result line for something that was not an export (an error, a refusal): nothing to reveal.
    fn show_failure(&mut self, text: &str) {
        self.view.result = text.into();
        self.view.warning.clear();
        self.view.failed = true;
        self.view.can_reveal = false;
    }

    /// Export was pressed: refuses (with the reason in the result line) while recording, without a session, when the
    /// subtitle model is missing or the session cannot be exported; otherwise starts the worker. Never starts a second
    /// one. `videos` is where the export goes when the folder of the original refuses new files. True when the rest of
    /// the page has to be shown again.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &mut self,
        gate: Gate,
        session: Option<&Session>,
        model_folder: PathBuf,
        videos: PathBuf,
        steps: Arc<dyn Steps + Send + Sync>,
        spawn: Spawner,
        post: Post,
    ) -> bool {
        if self.view.exporting {
            return false;
        }
        let refusal = gate
            .update_blocked
            .or(gate.recording.then_some(
                "Locked while recording", // tr
            ))
            .or(gate.agent_busy.then_some(crate::control::JOB_BUSY));
        if let Some(why) = refusal {
            self.show_failure(&crate::i18n::tr_known(why));
            return false;
        }
        let prepared = session.map(|s| match output_ui::missing_model_message(s, output_ui::model_status(&model_folder, s.sub_model)) {
            Some(msg) => Err(msg),
            None => Snapshot::of(s, Some(videos)),
        });
        let snap = match prepared {
            None => {
                self.show_failure(&crate::i18n::tr("Nothing to export"));
                return false;
            }
            Some(Err(msg)) => {
                self.show_failure(&msg);
                return true; // the Subtitles card shows the same truth
            }
            Some(Ok(snap)) => snap,
        };
        let (cancel, working) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(true)));
        self.run = Some(Run { cancel: cancel.clone(), working: working.clone() });
        self.view = ExportView { exporting: true, stage: crate::i18n::trf("Exporting {0} %", &[&0]).into(), blocked: self.view.blocked, ..ExportView::default() };
        let job = Box::new(move || {
            let flow = std::panic::catch_unwind(AssertUnwindSafe(|| {
                let (p, t) = (post.clone(), post.clone());
                run_export_flow(&snap, &model_folder, &*steps, &cancel, &mut |f| p(Update::Progress(f)), &mut |s| t(Update::Stage(s.to_string())))
            }))
            .unwrap_or_else(|_| Err(crate::i18n::tr("the export stopped unexpectedly").into_owned()));
            let megabytes = flow.as_ref().ok().and_then(|r| std::fs::metadata(&r.video).ok()).map_or(0.0, |m| m.len() as f64 / 1e6);
            working.store(false, Ordering::SeqCst); // before the delivery: closing the app has no event loop to wait for
            post(Update::Finished(Outcome { result: flow, megabytes }));
        });
        if let Err(e) = spawn(job) {
            self.run = None;
            self.view.exporting = false;
            self.show_failure(&crate::i18n::trf("Could not start the export: {0}", &[&e]));
        }
        true
    }

    /// A message from the worker, on the UI thread. After a successful export: its "Saved …" line, for the status line
    /// (the file list is then out of date).
    pub fn apply(&mut self, update: Update) -> Option<String> {
        let cancelling = self.run.as_ref().is_some_and(|r| r.cancel.load(Ordering::SeqCst));
        match update {
            Update::Progress(f) => self.view.progress = f as f32,
            // "Cancelling…" stays until the worker has stopped
            Update::Stage(t) if !cancelling => self.view.stage = t,
            Update::Stage(_) => {}
            Update::Finished(out) => return self.finished(out),
        }
        None
    }

    fn finished(&mut self, out: Outcome) -> Option<String> {
        self.run = None;
        self.view.exporting = false;
        self.view.cancelling = false;
        self.view.progress = 0.0;
        self.view.stage.clear();
        match out.result {
            Ok(r) => {
                let text = saved_text(&r.video, out.megabytes);
                self.view.result = text.clone();
                self.view.warning = warning_text(&r);
                self.view.failed = false;
                self.view.can_reveal = true;
                self.last_video = Some(r.video);
                return Some(text);
            }
            Err(e) if e == "export cancelled" => {
                self.view.result = crate::i18n::tr("Export cancelled").into_owned().into();
                self.view.warning.clear();
                self.view.failed = false;
                self.view.can_reveal = false;
            }
            Err(e) => self.show_failure(&e),
        }
        None
    }

    /// Asks the worker to stop (the engine deletes its `.part.mp4`); the stage line says so meanwhile.
    pub fn cancel(&mut self) {
        if let Some(r) = &self.run {
            r.cancel.store(true, Ordering::SeqCst);
            self.view.stage = crate::i18n::tr("Cancelling\u{2026}").into_owned().into();
            self.view.cancelling = true;
        }
    }

    /// Keeps the Export button honest while idle: a session the engine would refuse (its reason is the result line)
    /// blocks it, and the reason goes away when the session is exportable again.
    pub fn sync(&mut self, session: Option<&Session>) {
        if self.view.exporting {
            return;
        }
        let reason = session.and_then(|s| s.to_project().err());
        self.view.blocked = reason.is_some();
        match reason {
            Some(e) => {
                self.show_failure(&e);
                self.blocked_shown = true;
            }
            None => {
                if std::mem::take(&mut self.blocked_shown) {
                    self.view.result.clear();
                    self.view.failed = false;
                }
            }
        }
    }

    pub fn last_video(&self) -> Option<&Path> {
        self.last_video.as_deref()
    }

    /// The running export's `(cancel flag, still working flag)`, for closing the app.
    pub fn job(&self) -> Option<(Arc<AtomicBool>, Arc<AtomicBool>)> {
        self.run.as_ref().map(|r| (r.cancel.clone(), r.working.clone()))
    }
}

/// The jobs that were told to stop when the app began to close.
pub struct Closing {
    /// (cancel flag, still-working flag) of each
    jobs: Vec<(Arc<AtomicBool>, Arc<AtomicBool>)>,
}

/// Tells every job to stop (their cancel flags), without waiting.
pub fn begin_close(jobs: Vec<(Arc<AtomicBool>, Arc<AtomicBool>)>) -> Closing {
    let cancels: Vec<&AtomicBool> = jobs.iter().map(|(c, _)| &**c).collect();
    cancel_all(&cancels);
    Closing { jobs }
}

impl Closing {
    /// Waits until all have stopped (or none ran), at most `limit`. True when they stopped in time.
    pub fn wait(&self, limit: Duration, poll: Duration) -> bool {
        wait_until_idle(&|| self.jobs.iter().any(|(_, w)| w.load(Ordering::SeqCst)), limit, poll)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::export::Exported;
    use crate::editor::probe::MediaInfo;
    use crate::editor::project::EditProject;
    use std::cell::RefCell;

    thread_local! {
        static JOBS: RefCell<Vec<Box<dyn FnOnce() + Send>>> = const { RefCell::new(Vec::new()) };
    }

    struct Fake;
    impl Steps for Fake {
        fn export(&self, _: &EditProject, _: Option<&Path>, _: &mut dyn FnMut(f64), _: &AtomicBool) -> Result<Exported, String> {
            Ok(Exported { path: "D:/v/a_edited.mp4".into(), leftover_part: None, note: None })
        }
        fn transcribe(&self, _: &Path, _: &Path, _: &str, _: bool, _: &Path, _: &AtomicBool) -> Result<(), String> {
            Ok(())
        }
        fn claim_srt(&self, video: &Path) -> Result<PathBuf, String> {
            Ok(video.with_extension("srt"))
        }
        fn probe(&self, _: &Path) -> Result<MediaInfo, String> {
            Err("not used".into())
        }
    }

    fn queued(job: Box<dyn FnOnce() + Send>) -> Result<(), String> {
        JOBS.with(|j| j.borrow_mut().push(job));
        Ok(())
    }

    fn inline(job: Box<dyn FnOnce() + Send>) -> Result<(), String> {
        job();
        Ok(())
    }

    fn ignore() -> Post {
        Arc::new(|_| {})
    }

    fn open() -> Gate {
        Gate { update_blocked: None, recording: false, agent_busy: false }
    }

    fn session() -> Session {
        let info = MediaInfo { duration_s: 10.0, width: 1280, height: 720, fps: 30.0, fps_num: 30, fps_den: 1, pix_fmt: "yuv420p".into(), vcodec: "h264".into(), acodec: None, bit_rate: None, size_bytes: 0 };
        Session::open("D:/v/a.mp4".into(), info).unwrap_or_else(|e| panic!("{e}"))
    }

    fn start(x: &mut Export, gate: Gate, s: Option<&Session>, spawn: Spawner, post: Post) {
        x.start(gate, s, std::env::temp_dir(), std::env::temp_dir(), Arc::new(Fake), spawn, post);
    }

    #[test]
    fn refused_while_recording_without_touching_anything() {
        let mut x = Export::default();
        start(&mut x, Gate { recording: true, ..open() }, None, inline, ignore());
        assert_eq!((x.view.result.as_str(), x.view.failed, x.view.exporting), ("Locked while recording", true, false));
        assert!(x.job().is_none());
    }

    #[test]
    fn no_session_says_nothing_to_export() {
        let mut x = Export::default();
        start(&mut x, open(), None, inline, ignore());
        assert_eq!((x.view.result.as_str(), x.view.failed), ("Nothing to export", true));
    }

    #[test]
    fn cancel_keeps_its_stage_line() {
        let mut x = Export::default();
        start(&mut x, open(), Some(&session()), queued, ignore());
        assert!(x.view.exporting);
        x.cancel();
        assert_eq!(x.apply(Update::Stage("Exporting 40 %".into())), None);
        assert_eq!((x.view.stage.as_str(), x.view.cancelling), ("Cancelling\u{2026}", true));
        JOBS.with(|j| j.borrow_mut().clear());
    }

    #[test]
    fn a_finished_export_returns_its_status_line() {
        let mut x = Export::default();
        let got: Arc<std::sync::Mutex<Vec<Update>>> = Default::default();
        let g = got.clone();
        start(&mut x, open(), Some(&session()), inline, Arc::new(move |u| g.lock().unwrap_or_else(|e| e.into_inner()).push(u)));
        let all = std::mem::take(&mut *got.lock().unwrap_or_else(|e| e.into_inner()));
        let status: Vec<String> = all.into_iter().filter_map(|u| x.apply(u)).collect();
        assert_eq!(status, ["Saved D:/v/a_edited.mp4 (0.0 MB)"]);
        assert_eq!(x.last_video(), Some(Path::new("D:/v/a_edited.mp4")));
        assert!(!x.view.exporting && x.view.can_reveal);
    }

    #[test]
    fn begin_close_sets_every_cancel_flag_and_wait_times_out_on_a_busy_job() {
        let job = |busy| (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(busy)));
        let (idle, busy) = (job(false), job(true));
        let closing = begin_close(vec![idle.clone(), busy.clone()]);
        assert!(idle.0.load(Ordering::SeqCst) && busy.0.load(Ordering::SeqCst));
        assert!(!closing.wait(Duration::from_millis(30), Duration::from_millis(5)));
        busy.1.store(false, Ordering::SeqCst);
        assert!(closing.wait(Duration::from_millis(30), Duration::from_millis(5)));
    }
}
