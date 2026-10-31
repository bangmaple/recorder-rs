//! Export glue of the Editor page: the Export button, the worker that runs `editor::flow::run_export_flow`, the
//! progress / Cancel / result bar, "Show in Videos", and the bounded wait when the app closes.
//!
//! `exporting` is only ever changed here (`set_exporting`), and every change is followed by `editor::refresh`.
//! The worker sees nothing but the `Snapshot` taken when Export was pressed, so the page stays consistent whatever
//! happens to the session meanwhile. Workers and the delivery of their messages are parameters, so tests run the
//! whole flow without threads, windows or ffmpeg.

use super::editor::{refresh, with_session};
use super::output::{self, Spawner};
use super::{set_status, videos};
use crate::App;
use recorder::editor::flow::{cancel_all, run_export_flow, wait_until_idle, FlowResult, Real, Snapshot, Steps};
use recorder::editor::output_ui;
use slint::ComponentHandle;
use std::cell::RefCell;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// How long closing the app waits for the export and the model download to stop after asking them to.
pub const CLOSE_WAIT: Duration = Duration::from_secs(5);

/// The one export that runs: its cancel flag, and a flag the worker clears itself when it has stopped (what closing
/// the app waits on; it must work with no event loop left to deliver the result).
struct Run {
    cancel: Arc<AtomicBool>,
    working: Arc<AtomicBool>,
}

#[derive(Default)]
struct State {
    run: Option<Run>,
    /// The file the last successful export made (what "Show in Videos" selects).
    last_video: Option<PathBuf>,
    /// The result line currently shows "this session cannot be exported" (so it is cleared when that stops being true).
    blocked_shown: bool,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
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

/// Delivers a worker's message to the UI thread (the app: `upgrade_in_event_loop`).
pub type Post = Arc<dyn Fn(Update) + Send + Sync>;

/// Lists the Videos page again, selecting a file (`None`: keep the selection).
pub type Lister = fn(&App, Option<PathBuf>);

/// `Saved <path> (<MB> MB)`, like the recorder's stop line.
fn saved_text(video: &Path, megabytes: f64) -> String {
    format!("Saved {} ({megabytes:.1} MB)", video.display())
}

/// The warning line: a temporary file that could not be deleted, then the flow's notes.
fn warning_text(r: &FlowResult) -> String {
    let mut lines = Vec::new();
    if let Some(p) = &r.leftover_part {
        lines.push(format!("Could not delete the temporary file {}", p.display()));
    }
    lines.extend(r.notes.iter().cloned());
    lines.join("\n")
}

/// The result line for something that was not an export (an error, a refusal): nothing to reveal.
fn show_failure(ui: &App, text: &str) {
    ui.set_export_result(text.into());
    ui.set_export_warning("".into());
    ui.set_export_failed(true);
    ui.set_export_can_reveal(false);
}

/// Export was pressed: refuses (with the reason in the result line) while recording, without a session, when the
/// subtitle model is missing or the session cannot be exported; otherwise starts the worker. Never starts a second one.
pub fn start_with(ui: &App, steps: Arc<dyn Steps + Send + Sync>, spawn: Spawner, post: Post) {
    if ui.get_exporting() {
        return;
    }
    if let Some(m) = super::update::start_blocked() {
        show_failure(ui, m);
        return;
    }
    if ui.get_recording() {
        show_failure(ui, "Locked while recording");
        return;
    }
    if super::mcp::agent_job_running() {
        show_failure(ui, recorder::control::JOB_BUSY);
        return;
    }
    // Look at the models folder now: the page's copy of it may be old (a model deleted or added since).
    output::recheck();
    let dir = output::model_folder();
    // where the export goes when the folder of the original refuses new files: the Videos folder
    let videos = super::settings::effective_dir(PathBuf::from(ui.get_out_dir().as_str()));
    let prepared = with_session(|s| match output_ui::missing_model_message(s, output_ui::model_status(&dir, s.sub_model)) {
        Some(msg) => Err(msg),
        None => Snapshot::of(s, Some(videos.clone())),
    });
    let snap = match prepared {
        None => return show_failure(ui, "Nothing to export"),
        Some(Err(msg)) => {
            show_failure(ui, &msg);
            return refresh(ui); // the Subtitles card shows the same truth
        }
        Some(Ok(snap)) => snap,
    };
    let (cancel, working) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(true)));
    STATE.with(|s| s.borrow_mut().run = Some(Run { cancel: cancel.clone(), working: working.clone() }));
    ui.set_exporting(true);
    ui.set_export_cancelling(false);
    ui.set_export_progress(0.0);
    ui.set_export_stage("Exporting 0 %".into());
    ui.set_export_result("".into());
    ui.set_export_warning("".into());
    ui.set_export_failed(false);
    ui.set_export_can_reveal(false);
    refresh(ui);
    let job = {
        let (cancel, working, post) = (cancel.clone(), working.clone(), post.clone());
        Box::new(move || {
            let flow = std::panic::catch_unwind(AssertUnwindSafe(|| {
                let (p, t) = (post.clone(), post.clone());
                run_export_flow(&snap, &dir, &*steps, &cancel, &mut |f| p(Update::Progress(f)), &mut |s| t(Update::Stage(s.to_string())))
            }))
            .unwrap_or_else(|_| Err("the export stopped unexpectedly".to_string()));
            let megabytes = flow.as_ref().ok().and_then(|r| std::fs::metadata(&r.video).ok()).map_or(0.0, |m| m.len() as f64 / 1e6);
            working.store(false, Ordering::SeqCst); // before the delivery: closing the app has no event loop to wait for
            post(Update::Finished(Outcome { result: flow, megabytes }));
        })
    };
    if let Err(e) = spawn(job) {
        STATE.with(|s| s.borrow_mut().run = None);
        ui.set_exporting(false);
        show_failure(ui, &format!("Could not start the export: {e}"));
        refresh(ui);
    }
}

/// A message from the worker, on the UI thread.
pub fn apply(ui: &App, update: Update, list: Lister) {
    let cancelling = STATE.with(|s| s.borrow().run.as_ref().is_some_and(|r| r.cancel.load(Ordering::SeqCst)));
    match update {
        Update::Progress(f) => ui.set_export_progress(f as f32),
        // "Cancelling…" stays until the worker has stopped
        Update::Stage(t) if !cancelling => ui.set_export_stage(t.into()),
        Update::Stage(_) => {}
        Update::Finished(out) => finished(ui, out, list),
    }
}

fn finished(ui: &App, out: Outcome, list: Lister) {
    STATE.with(|s| s.borrow_mut().run = None);
    ui.set_exporting(false);
    ui.set_export_cancelling(false);
    ui.set_export_progress(0.0);
    ui.set_export_stage("".into());
    match out.result {
        Ok(r) => {
            let text = saved_text(&r.video, out.megabytes);
            ui.set_export_result(text.clone().into());
            ui.set_export_warning(warning_text(&r).into());
            ui.set_export_failed(false);
            ui.set_export_can_reveal(true);
            STATE.with(|s| s.borrow_mut().last_video = Some(r.video));
            set_status(ui, text);
            list(ui, None); // the new file is in the list
        }
        Err(e) if e == "export cancelled" => {
            ui.set_export_result("Export cancelled".into());
            ui.set_export_warning("".into());
            ui.set_export_failed(false);
            ui.set_export_can_reveal(false);
        }
        Err(e) => show_failure(ui, &e),
    }
    refresh(ui);
}

/// `cancel-export`: asks the worker to stop (the engine deletes its `.part.mp4`); the stage line says so meanwhile.
pub fn cancel(ui: &App) {
    let asked = STATE.with(|s| s.borrow().run.as_ref().map(|r| r.cancel.store(true, Ordering::SeqCst)).is_some());
    if asked {
        ui.set_export_stage("Cancelling\u{2026}".into());
        ui.set_export_cancelling(true);
    }
}

/// `reveal-export` ("Show in Videos"): the Videos page, listed again, with the exported file selected.
pub fn reveal_with(ui: &App, list: Lister) {
    let Some(video) = STATE.with(|s| s.borrow().last_video.clone()) else { return };
    ui.set_page(0);
    ui.set_home_tab(1);
    list(ui, Some(video.clone()));
    // the file lands next to its source: that may be outside the folder the Videos page lists
    let folder = super::settings::effective_dir(PathBuf::from(ui.get_out_dir().as_str()));
    if let Some(dir) = video.parent().filter(|d| *d != folder) {
        set_status(ui, format!("Saved in {}, which is not the Videos folder", dir.display()));
    }
}

/// Keeps the Export button honest while idle: a session the engine would refuse (its reason is the result line) blocks
/// it, and the reason goes away when the session is exportable again. Called by every editor refresh.
pub fn sync(ui: &App) {
    if ui.get_exporting() {
        return;
    }
    let reason = with_session(|s| s.to_project().err()).flatten();
    ui.set_export_blocked(reason.is_some());
    match reason {
        Some(e) => {
            show_failure(ui, &e);
            STATE.with(|s| s.borrow_mut().blocked_shown = true);
        }
        None => {
            if STATE.with(|s| std::mem::take(&mut s.borrow_mut().blocked_shown)) {
                ui.set_export_result("".into());
                ui.set_export_failed(false);
            }
        }
    }
}

/// The export and the model download that were told to stop when the app began to close.
pub struct Closing {
    /// (cancel flag, still-working flag) of each
    jobs: Vec<(Arc<AtomicBool>, Arc<AtomicBool>)>,
}

impl Closing {
    /// Waits until both have stopped (or none ran), at most `limit`. True when they stopped in time.
    pub fn wait(&self, limit: Duration, poll: Duration) -> bool {
        let jobs = wait_until_idle(&|| self.jobs.iter().any(|(_, w)| w.load(Ordering::SeqCst)), limit, poll);
        let transcript = super::transcript::join_close(limit);
        jobs && transcript
    }
}

/// Tells the export and a running model download to stop (their cancel flags), without waiting.
pub fn begin_close() -> Closing {
    let mut jobs: Vec<(Arc<AtomicBool>, Arc<AtomicBool>)> = Vec::new();
    STATE.with(|s| jobs.extend(s.borrow().run.as_ref().map(|r| (r.cancel.clone(), r.working.clone()))));
    jobs.extend(output::download_job());
    jobs.extend(super::mcp::agent_job_handles());
    let cancels: Vec<&AtomicBool> = jobs.iter().map(|(c, _)| &**c).collect();
    cancel_all(&cancels);
    super::transcript::begin_close();
    Closing { jobs }
}

/// Closing the app: the export and the model download are told to stop FIRST, then `middle` runs (the recorder's
/// shutdown, which can take a while and must not hold up their clean-up), then they are waited for, at most `limit`.
/// True when they have stopped.
pub fn shutdown_around_with(middle: impl FnOnce(), limit: Duration, poll: Duration) -> bool {
    let closing = begin_close();
    middle();
    closing.wait(limit, poll)
}

/// `shutdown_around_with` for the app (5 s).
pub fn shutdown_around(middle: impl FnOnce()) -> bool {
    shutdown_around_with(middle, CLOSE_WAIT, Duration::from_millis(50))
}

/// `shutdown_around_with` with nothing in between.
#[cfg(test)]
fn shutdown_with(limit: Duration, poll: Duration) -> bool {
    shutdown_around_with(|| {}, limit, poll)
}

pub fn wire(ui: &App) {
    let list: Lister = |ui, select| videos::refresh_videos(ui, select);
    let weak = ui.as_weak();
    ui.on_start_export(move || {
        let Some(ui) = weak.upgrade() else { return };
        let weak = weak.clone();
        let post: Post = Arc::new(move |u| {
            let _ = weak.upgrade_in_event_loop(move |ui| apply(&ui, u, list));
        });
        start_with(&ui, Arc::new(Real::with_pref(super::settings::read_settings(&ui).encoder)), spawn_thread, post);
    });
    let weak = ui.as_weak();
    ui.on_cancel_export(move || {
        if let Some(ui) = weak.upgrade() {
            cancel(&ui);
        }
    });
    let weak = ui.as_weak();
    ui.on_reveal_export(move || {
        if let Some(ui) = weak.upgrade() {
            reveal_with(&ui, list);
        }
    });
}

fn spawn_thread(job: Box<dyn FnOnce() + Send>) -> Result<(), String> {
    std::thread::Builder::new().name("editor-export".into()).spawn(job).map(drop).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::super::editor::tests::app_with_session;
    use super::*;
    use recorder::editor::probe::MediaInfo;
    use recorder::editor::project::EditProject;
    use recorder::editor::export::Exported;
    use recorder::editor::session::SubtitleChoice;
    use recorder::editor::subtitles::ModelChoice;
    use std::cell::RefCell as Cell2;
    use std::sync::Mutex;

    thread_local! {
        /// Jobs the test spawner was given and has not run yet.
        static JOBS: Cell2<Vec<Box<dyn FnOnce() + Send>>> = const { Cell2::new(Vec::new()) };
        /// Where the test list goes: what `list` was asked to select.
        static LISTED: Cell2<Vec<Option<PathBuf>>> = const { Cell2::new(Vec::new()) };
    }

    fn defer(job: Box<dyn FnOnce() + Send>) -> Result<(), String> {
        JOBS.with(|j| j.borrow_mut().push(job));
        Ok(())
    }

    fn refuse(_: Box<dyn FnOnce() + Send>) -> Result<(), String> {
        Err("no threads left".into())
    }

    fn run_deferred() -> usize {
        let jobs = JOBS.with(|j| std::mem::take(&mut *j.borrow_mut()));
        let n = jobs.len();
        jobs.into_iter().for_each(|j| j());
        n
    }

    fn list(_: &App, select: Option<PathBuf>) {
        LISTED.with(|l| l.borrow_mut().push(select));
    }

    fn listed() -> Vec<Option<PathBuf>> {
        LISTED.with(|l| std::mem::take(&mut *l.borrow_mut()))
    }

    /// Messages the worker posted, applied by the test itself on the UI thread.
    #[derive(Clone, Default)]
    struct Mailbox(Arc<Mutex<Vec<Update>>>);

    impl Mailbox {
        fn post(&self) -> Post {
            let m = self.0.clone();
            Arc::new(move |u| m.lock().unwrap_or_else(|e| e.into_inner()).push(u))
        }
        fn deliver(&self, ui: &App) -> usize {
            let all = std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()));
            let n = all.len();
            all.into_iter().for_each(|u| apply(ui, u, list));
            n
        }
    }

    /// Steps that record the projects they were given and finish at once (or fail).
    #[derive(Default)]
    struct Recording {
        projects: Mutex<Vec<EditProject>>,
        fallbacks: Mutex<Vec<Option<PathBuf>>>,
        fail: Option<String>,
        leftover: bool,
    }

    impl Steps for Recording {
        fn export(&self, p: &EditProject, fallback: Option<&Path>, on_progress: &mut dyn FnMut(f64), _: &AtomicBool) -> Result<Exported, String> {
            self.fallbacks.lock().unwrap_or_else(|e| e.into_inner()).push(fallback.map(Path::to_path_buf));
            self.projects.lock().unwrap_or_else(|e| e.into_inner()).push(p.clone());
            if let Some(e) = &self.fail {
                return Err(e.clone());
            }
            on_progress(0.5);
            on_progress(1.0);
            Ok(Exported { path: "D:/v/a_edited.mp4".into(), leftover_part: self.leftover.then(|| PathBuf::from("D:/v/a_edited.part.mp4")), note: None })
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

    fn fresh() -> (App, Mailbox) {
        let ui = app_with_session();
        STATE.with(|s| *s.borrow_mut() = State::default());
        JOBS.with(|j| j.borrow_mut().clear());
        listed();
        output::use_model_folder(std::env::temp_dir().join(format!("export_glue_no_models_{}", std::process::id())));
        (ui, Mailbox::default())
    }

    fn start(ui: &App, mail: &Mailbox, steps: Arc<dyn Steps + Send + Sync>) {
        start_with(ui, steps, defer, mail.post());
    }

    fn model_dir(tag: &str, with: Option<ModelChoice>) -> PathBuf {
        let d = std::env::temp_dir().join(format!("export_glue_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert!(std::fs::create_dir_all(&d).is_ok());
        if let Some(c) = with {
            let f = std::fs::File::create(d.join(c.file_name())).unwrap_or_else(|e| panic!("{e}"));
            f.set_len(c.bytes()).unwrap_or_else(|e| panic!("{e}"));
        }
        d
    }

    fn adjust_of_session() -> i32 {
        with_session(|s| s.adjust.brightness).unwrap_or(-999)
    }

    #[test]
    fn export_disabled_while_recording_and_without_session() {
        let (ui, mail) = fresh();
        ui.set_recording(true);
        start(&ui, &mail, Arc::new(Recording::default()));
        assert_eq!((ui.get_exporting(), ui.get_export_result().as_str(), ui.get_export_failed()), (false, "Locked while recording", true));
        assert_eq!(run_deferred(), 0, "no worker started while recording");
        ui.set_recording(false);
        // no session: the same refusal, with a reason
        STATE.with(|s| *s.borrow_mut() = State::default());
        super::super::editor::tests::close_session();
        start(&ui, &mail, Arc::new(Recording::default()));
        assert_eq!((ui.get_exporting(), ui.get_export_result().as_str()), (false, "Nothing to export"));
        assert_eq!(run_deferred(), 0);
    }

    #[test]
    fn a_session_the_engine_refuses_blocks_export_and_shows_why() {
        let (ui, mail) = fresh();
        assert!(!ui.get_export_blocked());
        with_session(|s| s.fps = Some(0));
        refresh(&ui);
        assert!(ui.get_export_blocked());
        assert!(ui.get_export_result().as_str().contains("fps") && ui.get_export_failed(), "{}", ui.get_export_result());
        start(&ui, &mail, Arc::new(Recording::default()));
        assert_eq!(run_deferred(), 0, "a blocked session must not start a worker");
        assert!(!ui.get_exporting());
        // fixed: the block and its message go away
        with_session(|s| s.fps = None);
        refresh(&ui);
        assert_eq!((ui.get_export_blocked(), ui.get_export_result().as_str(), ui.get_export_failed()), (false, "", false));
        // an unrelated result line is not wiped by a refresh
        ui.set_export_result("Saved x".into());
        refresh(&ui);
        assert_eq!(ui.get_export_result().as_str(), "Saved x");
    }

    #[test]
    fn a_model_that_is_missing_now_blocks_export_whatever_the_page_last_saw() {
        let (ui, mail) = fresh();
        with_session(|s| s.subtitles_after_export = Some(SubtitleChoice::Sidecar));
        // the page last saw the model: Ready ...
        let dir = model_dir("stale_present", Some(ModelChoice::TinyEn));
        output::use_model_folder(dir.clone());
        refresh(&ui);
        assert!(ui.get_sub_model_present());
        // ... and then it was deleted
        assert!(std::fs::remove_file(dir.join(ModelChoice::TinyEn.file_name())).is_ok());
        start(&ui, &mail, Arc::new(Recording::default()));
        assert_eq!(ui.get_export_result().as_str(), "Download the tiny.en model to make subtitles");
        assert!(ui.get_export_failed() && !ui.get_exporting());
        assert_eq!(run_deferred(), 0, "no ffmpeg may run before the model check");
        assert!(!ui.get_sub_model_present(), "the page shows what the folder holds now");
        // the other way: the page last saw nothing, then the model was added
        let dir = model_dir("stale_missing", None);
        output::use_model_folder(dir.clone());
        refresh(&ui);
        assert!(!ui.get_sub_model_present());
        let f = std::fs::File::create(dir.join(ModelChoice::TinyEn.file_name())).unwrap_or_else(|e| panic!("{e}"));
        assert!(f.set_len(ModelChoice::TinyEn.bytes()).is_ok());
        start(&ui, &mail, Arc::new(Recording::default()));
        assert!(ui.get_exporting(), "a model that is there must not be refused: {}", ui.get_export_result());
        assert_eq!(run_deferred(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_worker_uses_only_the_snapshot_taken_at_start() {
        let (ui, mail) = fresh();
        with_session(|s| s.adjust.brightness = 20);
        let steps = Arc::new(Recording::default());
        start(&ui, &mail, steps.clone());
        assert!(ui.get_exporting());
        // the session changes after the click (a stale slider event, anything)
        with_session(|s| s.adjust.brightness = -50);
        assert_eq!(run_deferred(), 1);
        let seen = steps.projects.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|p| p.adjust.brightness).collect::<Vec<_>>();
        assert_eq!(seen, [20], "the export saw a later edit");
        assert_eq!(adjust_of_session(), -50);
    }

    #[test]
    fn the_worker_is_given_the_videos_folder_as_the_fallback() {
        let (ui, mail) = fresh();
        ui.set_out_dir("E:/My Videos".into());
        let steps = Arc::new(Recording::default());
        start(&ui, &mail, steps.clone());
        run_deferred();
        let want = super::super::settings::effective_dir(PathBuf::from("E:/My Videos"));
        assert_eq!(*steps.fallbacks.lock().unwrap_or_else(|e| e.into_inner()), [Some(want)], "the Videos folder did not reach the engine");
    }

    #[test]
    fn starting_flips_exporting_and_a_second_start_does_nothing() {
        let (ui, mail) = fresh();
        start(&ui, &mail, Arc::new(Recording::default()));
        assert!(ui.get_exporting());
        assert_eq!((ui.get_export_stage().as_str(), ui.get_export_progress()), ("Exporting 0 %", 0.0));
        start(&ui, &mail, Arc::new(Recording::default()));
        assert_eq!(run_deferred(), 1, "one worker, not two");
        // the worker's messages arrive in order and end the export
        assert!(mail.deliver(&ui) >= 3);
        assert!(!ui.get_exporting());
        assert_eq!(ui.get_export_result().as_str(), "Saved D:/v/a_edited.mp4 (0.0 MB)");
    }

    #[test]
    fn progress_stage_and_the_finished_result_reach_the_page() {
        let (ui, mail) = fresh();
        start(&ui, &mail, Arc::new(Recording { leftover: true, ..Recording::default() }));
        run_deferred();
        let mut seen = Vec::new();
        let all = std::mem::take(&mut *mail.0.lock().unwrap_or_else(|e| e.into_inner()));
        for u in all {
            if let Update::Progress(_) | Update::Stage(_) = &u {
                apply(&ui, u, list);
                seen.push((ui.get_export_progress(), ui.get_export_stage().to_string()));
            } else {
                assert!(ui.get_exporting(), "still exporting until the result arrives");
                apply(&ui, u, list);
            }
        }
        assert!(seen.iter().any(|(p, s)| (*p - 0.5).abs() < 1e-6 && s == "Exporting 50 %"), "{seen:?}");
        assert!(!ui.get_exporting());
        assert_eq!(ui.get_export_progress(), 0.0);
        assert_eq!((ui.get_export_failed(), ui.get_export_can_reveal()), (false, true));
        assert_eq!(ui.get_export_warning().as_str(), "Could not delete the temporary file D:/v/a_edited.part.mp4");
        assert_eq!(ui.get_status().as_str(), ui.get_export_result().as_str(), "the status line says it too");
        assert_eq!(listed(), vec![None], "the Videos list refreshes");
        // the editing controls are live again
        assert!(ui.get_export_result().starts_with("Saved "));
    }

    #[test]
    fn an_error_is_shown_verbatim_and_a_cancel_is_not_an_error() {
        let (ui, mail) = fresh();
        start(&ui, &mail, Arc::new(Recording { fail: Some("ffmpeg exited with 1: boom".into()), ..Recording::default() }));
        run_deferred();
        mail.deliver(&ui);
        assert_eq!((ui.get_export_result().as_str(), ui.get_export_failed(), ui.get_export_can_reveal(), ui.get_exporting()), ("ffmpeg exited with 1: boom", true, false, false));
        assert!(listed().is_empty());
        start(&ui, &mail, Arc::new(Recording { fail: Some("export cancelled".into()), ..Recording::default() }));
        run_deferred();
        mail.deliver(&ui);
        assert_eq!((ui.get_export_result().as_str(), ui.get_export_failed()), ("Export cancelled", false));
    }

    #[test]
    fn a_source_that_was_deleted_is_a_readable_error_not_a_panic() {
        let (ui, mail) = fresh();
        // the real flow with the real engine, on a clip whose file cannot exist (its folder is never created)
        let gone = std::env::temp_dir().join(format!("export_glue_no_such_folder_{}", std::process::id())).join("a.mp4");
        assert!(!gone.exists());
        with_session(|s| *s = recorder::editor::session::Session::open(gone, info()).unwrap_or_else(|e| panic!("{e}")));
        refresh(&ui);
        start(&ui, &mail, Arc::new(Real::software_only()));
        run_deferred();
        mail.deliver(&ui);
        let e = ui.get_export_result();
        assert!(e.starts_with("The source video is missing: ") && e.contains("a.mp4") && ui.get_export_failed(), "{e}");
        assert!(!ui.get_exporting());
    }

    #[test]
    fn a_panicking_worker_still_ends_the_export_with_a_message() {
        struct Panics;
        impl Steps for Panics {
            fn export(&self, _: &EditProject, _: Option<&Path>, _: &mut dyn FnMut(f64), _: &AtomicBool) -> Result<Exported, String> {
                panic!("boom inside ffmpeg glue");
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
        let (ui, mail) = fresh();
        start(&ui, &mail, Arc::new(Panics));
        run_deferred();
        let working = STATE.with(|s| s.borrow().run.as_ref().map(|r| r.working.load(Ordering::SeqCst)));
        assert_eq!(working, Some(false), "a panic left the worker marked as running (closing would wait for nothing)");
        mail.deliver(&ui);
        assert_eq!((ui.get_exporting(), ui.get_export_result().as_str(), ui.get_export_failed()), (false, "the export stopped unexpectedly", true));
    }

    #[test]
    fn export_refuses_while_an_update_installs() {
        let (ui, mail) = fresh();
        super::super::update::set_pending_for_test(true);
        start(&ui, &mail, Arc::new(Recording::default()));
        super::super::update::set_pending_for_test(false);
        assert_eq!((ui.get_exporting(), run_deferred(), ui.get_export_result().as_str()), (false, 0, super::super::update::UPDATING));
    }

    #[test]
    fn a_worker_that_cannot_start_leaves_the_page_idle() {
        let (ui, mail) = fresh();
        start_with(&ui, Arc::new(Recording::default()), refuse, mail.post());
        assert!(!ui.get_exporting());
        assert_eq!(ui.get_export_result().as_str(), "Could not start the export: no threads left");
        assert!(STATE.with(|s| s.borrow().run.is_none()));
        start(&ui, &mail, Arc::new(Recording::default()));
        assert!(ui.get_exporting(), "the next try works");
    }

    #[test]
    fn controls_locked_while_exporting() {
        let (ui, mail) = fresh();
        // a native dialog must never open in a test: Add files gets an opener that opens nothing, on the deferred spawner
        super::super::editor::wire_add_files(&ui, |_| Vec::new(), defer);
        ui.invoke_seek(0.4);
        ui.invoke_split();
        with_session(|s| assert_eq!(s.add_clip("D:/v/b.mp4".into(), info()), Ok(())));
        refresh(&ui);
        let before = with_session(|s| (s.segments_view(), s.clip_count(), s.selected(), s.is_dirty())).unwrap_or_default();
        start(&ui, &mail, Arc::new(Recording::default()));
        assert!(ui.get_exporting());
        ui.invoke_seek(0.6); // away from the split point at 0.4: an unlocked split here would make a third part
        ui.invoke_split();
        ui.invoke_remove_segment(0);
        ui.invoke_trim_segment(1, true, 0.7);
        ui.invoke_undo_cuts();
        ui.invoke_remove_clip(1);
        ui.invoke_move_clip(1, 0);
        ui.invoke_add_clips();
        assert_eq!(JOBS.with(|j| j.borrow().len()), 1, "Add files started a dialog while exporting (only the export worker may be queued)");
        ui.invoke_reset_adjust("all".into());
        ui.set_adjust(crate::Adj { exposure: 33, ..Default::default() });
        ui.invoke_adjust_changed();
        ui.set_out_fps_index(3);
        ui.invoke_output_changed();
        let now = with_session(|s| (s.segments_view(), s.clip_count(), s.selected(), s.is_dirty())).unwrap_or_default();
        assert_eq!(now, before, "an edit got through while exporting");
        assert_eq!(with_session(|s| (s.adjust.exposure, s.fps)), Some((0, None)));
        // looking around stays possible: seeking and selecting only change the view
        ui.invoke_seek(0.1);
        assert!((ui.get_playhead() - 0.1).abs() < 1e-6);
        ui.invoke_select_clip(1);
        assert_eq!(ui.get_selected_clip(), 1);
        // done: every control answers again
        run_deferred();
        mail.deliver(&ui);
        assert!(!ui.get_exporting());
        ui.invoke_undo_cuts();
        assert_eq!(with_session(|s| s.segments_view().len()), Some(1));
    }

    fn info() -> MediaInfo {
        MediaInfo { duration_s: 10.0, width: 1280, height: 720, fps: 30.0, fps_num: 30, fps_den: 1, pix_fmt: "yuv420p".into(), vcodec: "h264".into(), acodec: None, bit_rate: None, size_bytes: 0 }
    }

    #[test]
    fn show_in_videos_switches_page_lists_again_and_selects_the_file() {
        let (ui, mail) = fresh();
        start(&ui, &mail, Arc::new(Recording::default()));
        run_deferred();
        mail.deliver(&ui);
        listed();
        ui.set_page(4);
        ui.set_home_tab(0);
        ui.set_out_dir("D:/v".into());
        reveal_with(&ui, list);
        assert_eq!((ui.get_page(), ui.get_home_tab()), (0, 1));
        assert_eq!(listed(), vec![Some(PathBuf::from("D:/v/a_edited.mp4"))]);
        // a file outside the listed folder says where it is
        ui.set_out_dir("E:/other".into());
        reveal_with(&ui, list);
        assert!(ui.get_status().as_str().starts_with("Saved in D:/v, which is not the Videos folder"), "{}", ui.get_status());
        // nothing exported yet: nothing happens
        STATE.with(|s| s.borrow_mut().last_video = None);
        ui.set_page(4);
        reveal_with(&ui, list);
        assert_eq!(ui.get_page(), 4);
    }

    #[test]
    fn cancel_asks_the_worker_and_the_stage_line_says_so() {
        let (ui, mail) = fresh();
        let flag = Arc::new(AtomicBool::new(false));
        struct Waits(Arc<AtomicBool>);
        impl Steps for Waits {
            fn export(&self, _: &EditProject, _: Option<&Path>, _: &mut dyn FnMut(f64), cancel: &AtomicBool) -> Result<Exported, String> {
                self.0.store(cancel.load(Ordering::SeqCst), Ordering::SeqCst);
                Err("export cancelled".into())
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
        cancel(&ui); // nothing runs: nothing to say
        assert_eq!((ui.get_export_stage().as_str(), ui.get_export_cancelling()), ("", false));
        ui.set_export_cancelling(true); // a leftover from an earlier run does not survive a new start
        start(&ui, &mail, Arc::new(Waits(flag.clone())));
        assert!(!ui.get_export_cancelling(), "start must clear it");
        cancel(&ui);
        assert_eq!(ui.get_export_stage().as_str(), "Cancelling\u{2026}");
        assert!(ui.get_export_cancelling(), "Cancel is disabled until the worker stops");
        // a late stage message does not replace it
        apply(&ui, Update::Stage("Exporting 40 %".into()), list);
        assert_eq!(ui.get_export_stage().as_str(), "Cancelling\u{2026}");
        run_deferred();
        assert!(flag.load(Ordering::SeqCst), "the worker did not see the cancel flag");
        mail.deliver(&ui);
        assert_eq!((ui.get_export_result().as_str(), ui.get_exporting()), ("Export cancelled", false));
        assert!(!ui.get_export_cancelling(), "finished must clear it");
    }

    #[test]
    fn close_cancels_export() {
        let (ui, mail) = fresh();
        // nothing runs: closing is immediate
        assert!(shutdown_with(Duration::from_millis(100), Duration::from_millis(5)));
        // a worker that is deferred (never stops in time): the flag is set, the wait is bounded and says "not stopped"
        start(&ui, &mail, Arc::new(Recording::default()));
        let cancel_flag = STATE.with(|s| s.borrow().run.as_ref().map(|r| r.cancel.clone())).unwrap_or_default();
        assert!(!cancel_flag.load(Ordering::SeqCst));
        let t = std::time::Instant::now();
        assert!(!shutdown_with(Duration::from_millis(150), Duration::from_millis(5)));
        assert!(cancel_flag.load(Ordering::SeqCst), "closing must ask the export to stop");
        assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
        // once the worker ends (it clears its own flag, no event loop needed) the wait is over
        run_deferred();
        assert!(shutdown_with(Duration::from_millis(150), Duration::from_millis(5)), "the worker has stopped");
    }

    #[test]
    fn close_waits_for_a_real_worker_that_stops_on_cancel() {
        struct UntilCancelled;
        impl Steps for UntilCancelled {
            fn export(&self, _: &EditProject, _: Option<&Path>, _: &mut dyn FnMut(f64), cancel: &AtomicBool) -> Result<Exported, String> {
                while !cancel.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                std::thread::sleep(Duration::from_millis(100)); // the engine deleting its part file
                Err("export cancelled".into())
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
        let (ui, mail) = fresh();
        start_with(&ui, Arc::new(UntilCancelled), spawn_thread, mail.post());
        assert!(ui.get_exporting());
        let t = std::time::Instant::now();
        assert!(shutdown_with(Duration::from_secs(5), Duration::from_millis(5)), "the worker did not stop");
        assert!(t.elapsed() >= Duration::from_millis(100), "returned before the worker had finished its clean-up");
        assert!(t.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn close_stops_the_export_before_the_recorder_shutdown_and_waits_after_it() {
        // a worker on a real thread that needs 100 ms of clean-up once it sees the cancel flag
        struct UntilCancelled(Arc<AtomicBool>);
        impl Steps for UntilCancelled {
            fn export(&self, _: &EditProject, _: Option<&Path>, _: &mut dyn FnMut(f64), cancel: &AtomicBool) -> Result<Exported, String> {
                while !cancel.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                // clean-up lasts until the recorder's shutdown says it may end (no timing margin)
                while !self.0.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err("export cancelled".into())
            }
            fn claim_srt(&self, video: &Path) -> Result<PathBuf, String> {
                Ok(video.with_extension("srt"))
            }
            fn transcribe(&self, _: &Path, _: &Path, _: &str, _: bool, _: &Path, _: &AtomicBool) -> Result<(), String> {
                Ok(())
            }
            fn probe(&self, _: &Path) -> Result<MediaInfo, String> {
                Err("not used".into())
            }
        }
        let (ui, mail) = fresh();
        let release: Arc<AtomicBool> = Default::default();
        start_with(&ui, Arc::new(UntilCancelled(release.clone())), spawn_thread, mail.post());
        let cancel_flag = STATE.with(|s| s.borrow().run.as_ref().map(|r| r.cancel.clone())).unwrap_or_default();
        let working = STATE.with(|s| s.borrow().run.as_ref().map(|r| r.working.clone())).unwrap_or_default();
        let mut seen = (false, false);
        let stopped = shutdown_around_with(
            || {
                // the recorder's shutdown runs here; the export is still cleaning up until released
                seen.0 = cancel_flag.load(Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(50));
                seen.1 = working.load(Ordering::SeqCst);
                release.store(true, Ordering::SeqCst);
            },
            Duration::from_secs(5),
            Duration::from_millis(5),
        );
        assert!(stopped);
        assert!(seen.0, "the export was not told to stop before the recorder's shutdown began");
        assert!(seen.1, "the export's clean-up did not overlap the recorder's shutdown");
        assert!(!working.load(Ordering::SeqCst));
        // the wait is bounded when the work never stops
        let (ui, mail) = fresh();
        start(&ui, &mail, Arc::new(Recording::default())); // the worker is deferred and never runs
        let t = std::time::Instant::now();
        assert!(!shutdown_around_with(|| {}, Duration::from_millis(150), Duration::from_millis(5)));
        assert!(t.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn close_also_stops_a_running_model_download() {
        let (ui, _mail) = fresh();
        let dir = model_dir("close_download", None);
        output::use_model_folder(dir.clone());
        let ran = Arc::new(AtomicBool::new(false));
        let r = ran.clone();
        output::start_download(
            &ui,
            ModelChoice::TinyEn,
            move |_, cancel| {
                r.store(cancel.load(Ordering::SeqCst), Ordering::SeqCst);
                Err("cancelled".into())
            },
            defer,
            |_| {},
        );
        let (cancel_flag, working) = output::download_job().unwrap_or_else(|| panic!("no download started"));
        assert!(working.load(Ordering::SeqCst));
        assert!(!shutdown_with(Duration::from_millis(100), Duration::from_millis(5)), "the deferred worker cannot have stopped");
        assert!(cancel_flag.load(Ordering::SeqCst), "closing must cancel the download");
        run_deferred();
        assert!(ran.load(Ordering::SeqCst), "the downloader did not see the cancel flag");
        assert!(!working.load(Ordering::SeqCst), "the worker clears its flag itself");
        assert!(shutdown_with(Duration::from_millis(100), Duration::from_millis(5)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn starting_an_export_does_not_cancel_a_download_and_its_cancel_stays_locked() {
        let (ui, mail) = fresh();
        let dir = model_dir("download_during_export", None);
        output::use_model_folder(dir.clone());
        output::start_download(&ui, recorder::editor::subtitles::ModelChoice::TinyEn, |_, _| Err("never finishes in this test".into()), defer, |_| {});
        let (download_cancel, _) = output::download_job().unwrap_or_else(|| panic!("no download started"));
        start(&ui, &mail, Arc::new(Recording::default()));
        assert!(ui.get_exporting());
        assert!(!download_cancel.load(Ordering::SeqCst), "starting an export cancelled the download");
        ui.invoke_cancel_download();
        assert!(!download_cancel.load(Ordering::SeqCst), "Cancel for the download is locked while exporting");
        // the export ends: Cancel works again
        run_deferred(); // runs the download job too (it fails at once) and the export worker
        mail.deliver(&ui);
        ui.invoke_cancel_download();
        assert!(download_cancel.load(Ordering::SeqCst), "after the export, Cancel works again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recording_may_start_while_an_export_runs() {
        let (ui, mail) = fresh();
        start(&ui, &mail, Arc::new(Recording::default()));
        ui.set_recording(true); // what finish_start does
        assert!(ui.get_exporting());
        run_deferred();
        mail.deliver(&ui);
        assert!(!ui.get_exporting() && ui.get_recording());
        assert!(ui.get_export_result().starts_with("Saved "), "an export started before the recording finishes normally");
    }

    #[test]
    fn saved_and_warning_lines() {
        assert_eq!(saved_text(Path::new("C:/v/a_edited.mp4"), 12.34), "Saved C:/v/a_edited.mp4 (12.3 MB)");
        let r = FlowResult { video: "x".into(), srt: None, leftover_part: Some("C:/v/a.part.mp4".into()), notes: vec!["Kept the version without subtitles: a.mp4".into()] };
        assert_eq!(warning_text(&r), "Could not delete the temporary file C:/v/a.part.mp4\nKept the version without subtitles: a.mp4");
        assert_eq!(warning_text(&FlowResult { leftover_part: None, notes: vec![], ..r }), "");
    }
}
