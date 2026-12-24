//! Agent access (MCP): serves the control pipe while it is switched on and runs every request on the UI thread through
//! the same record paths as REC/F12, behind `policy::decide` and the user's consent. A front end implements `AgentHost`.
//!
//! Threads: the pipe thread applies the rate limit, posts the request to the UI thread, waits for the reply and
//! writes the activity log. The UI thread decides and acts in one step; disk and ffprobe reads go to a worker.

use crate::app::consent::showable;
use crate::app::record::{self, Ctx, Host, Origin};
use crate::app::settings::effective_dir;
use crate::app::update::UPDATING;
use crate::control::activity::{entry_for, tagged, ActivityLog};
#[cfg(feature = "remote")]
use crate::control::activity::refusal;
use crate::control::jobs::{self, JobKind, JobState, Jobs, MODEL_MISSING, NO_JOB};
use crate::control::pipe::{self, Config, Server};
use crate::control::volume;
use crate::control::policy::{decide_for, is_mutating, Decision, GuiState, RateLimit, EDITOR_DIRTY};
use crate::control::settings_patch::readable;
use crate::control::settings_patch::SettingsPatch;
use crate::control::Caller;
#[cfg(feature = "remote")]
use crate::control::Gate;
use crate::audio::devices::InputDevice;
use crate::control::{names, wire, RecInfo, Reply, Request, Response, Status, BAD_NAME, BUSY, DENIED, NOT_RUNNING, RATE, TIMED_OUT};
use crate::editor::flow::{Real, Steps};
use crate::editor::output_ui::model_present_in;
use crate::editor::subtitles::model_dir;
use std::path::{Path, PathBuf};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Work for the UI thread from agent access.
pub type AgentJob = Box<dyn FnOnce(&dyn AgentHost) + Send>;
/// Queues an `AgentJob` on the UI thread; false: the UI is gone.
pub type AgentPost = Arc<dyn Fn(AgentJob) -> bool + Send + Sync>;

/// The open editor session, as far as the policy cares; the default is "none".
#[derive(Default)]
pub struct EditorState {
    pub dirty: bool,
    pub name: Option<String>,
    pub clips: Vec<String>,
}

/// What agent access asks of the front end. Every method is called on the UI thread.
pub trait AgentHost: Host {
    fn dispatcher(&self) -> Option<Rc<Dispatcher>>;
    fn agent_post(&self) -> AgentPost;
    fn exporting(&self) -> bool;
    fn mcp_enabled(&self) -> bool;
    fn editor(&self) -> EditorState {
        Default::default()
    }
    /// Opens the editor on `paths`, asking first where it would replace unsaved edits.
    fn open_editor(&self, paths: Vec<PathBuf>) -> Result<(), String>;
    /// The title of the game being recorded.
    fn status_game(&self, ctx: &Ctx) -> Option<String>;
    /// Moves `path` to the Recycle Bin with `trash` off the UI thread; `done` gets the outcome on the worker.
    #[allow(clippy::type_complexity, reason = "boxed or Arc callback types, used once each")]
    fn trash(&self, name: String, path: PathBuf, trash: Box<dyn FnOnce(&Path) -> Result<(), String> + Send>, done: Box<dyn FnOnce(Result<(), String>) + Send>);
    /// Why access does not work, on the Agents page (empty: fine).
    fn set_agent_state(&self, s: &str);
    /// A remote change of settings: applied as the user's own would be, so the page and `settings.json` follow.
    fn apply_patch(&self, _p: &SettingsPatch, _mics: &[InputDevice]) -> Result<(), String> {
        Err("Changing settings is not supported here".into())
    }
    /// Newest first, at most 50.
    fn set_agent_activity(&self, lines: Vec<String>);
    fn copy_text(&self, s: &str) -> Result<(), String>;
}

#[cfg(windows)]
pub const TRASH_FAILED: &str = "Could not move the recording to the Recycle Bin";
#[cfg(not(windows))]
pub const TRASH_FAILED: &str = "Could not move the recording to the Trash";
/// What an agent is told when a start or stop fails: the app's own message holds folder paths and engine text.
pub const RECORD_FAILED: &str = "Recording failed; see the app";
pub use crate::videos::NO_BIN;
pub const CHANGED: &str = "The recording changed while you were asked; nothing was deleted"; // tr
pub const ANOTHER: &str = "Another recorder window serves agents";
pub const STILL_STOPPING: &str = "Agent access is still stopping; turn it on again in a few seconds";
/// Activity lines the Agents page shows, newest first.
const SHOWN_LINES: usize = 50;
/// Longer than the 60 s consent so the dialog's own timeout answers first.
const WAIT: Duration = Duration::from_secs(70);
const TICK: Duration = Duration::from_millis(100);
const DEFAULT_LIMIT: u32 = 50;

/// The file a delete question is about: it must still be this one when the Allow arrives.
#[derive(Debug, PartialEq)]
pub struct Seen {
    path: PathBuf,
    len: u64,
    modified: Option<std::time::SystemTime>,
}

/// Disk: call it on a worker.
fn seen(path: &Path) -> Option<Seen> {
    let m = path.symlink_metadata().ok().filter(|m| m.is_file())?;
    Some(Seen { path: path.to_path_buf(), len: m.len(), modified: m.modified().ok() })
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The user's answer: `Ok` = allowed, `Err` = `DENIED` or `TIMED_OUT`. Called at most once, on the UI thread.
pub type Answer = Box<dyn FnOnce(&dyn AgentHost, Result<(), &'static str>)>;

/// Asks the user about a request that `policy::decide` marked `AskConsent`. The consent dialog implements this.
pub trait Consent {
    /// `withdrawn` turns true when nobody waits for the answer any more (the client left, the server is closing).
    /// `network`: the agent came over the network, and the question says so.
    fn ask(&self, h: &dyn AgentHost, req: &Request, network: bool, answer: Answer, withdrawn: Rc<dyn Fn() -> bool>);
    /// Answers the open question, if any, with `Err(why)` and closes it (access switched off, the app closing).
    fn cancel(&self, _h: &dyn AgentHost, _why: &'static str) {}
}

/// Reply channel of one request. Dead once the pipe handler stopped waiting or the server is closing: a late
/// consent must then do nothing.
pub struct ReplyTx {
    pub tx: Sender<Reply>,
    pub gone: Arc<AtomicBool>,
    pub closing: Arc<AtomicBool>,
    /// The request came over the network.
    pub network: bool,
}

impl ReplyTx {
    fn dead(&self) -> bool {
        self.gone.load(SeqCst) || self.closing.load(SeqCst)
    }
    /// The same test for a dialog's timer.
    fn watcher(&self) -> Rc<dyn Fn() -> bool> {
        let (g, c) = (self.gone.clone(), self.closing.clone());
        Rc::new(move || g.load(SeqCst) || c.load(SeqCst))
    }
    fn send(self, r: Reply) {
        let _ = self.tx.send(r);
    }
}

pub type Lister = fn(&Path, u32) -> Vec<RecInfo>;
pub type Prober = fn(&Path, &str) -> Result<serde_json::Value, String>;
pub type Poller = fn(&Jobs, u64) -> Option<JobState>;

/// The steps for one agent job: the real ones with the user's encoder setting read now (agents cannot change it).
pub fn job_steps(h: &dyn AgentHost, d: &Dispatcher) -> Arc<dyn Steps + Send + Sync> {
    d.steps.clone().unwrap_or_else(|| Arc::new(Real::with_pref(h.settings().encoder)))
}

/// UI-thread side of agent access. The function and engine fields are what the app really does; tests replace them.
pub struct Dispatcher {
    pub ctx: Ctx,
    pub consent: Box<dyn Consent>,
    /// True while an agent export/transcribe job runs: `jobs` owns the flag, the policy and the editor's Export read it.
    pub agent_job: Arc<AtomicBool>,
    pub jobs: Jobs,
    /// Test double; `None` in the app: the real steps are built per job so they see the current encoder setting.
    pub steps: Option<Arc<dyn Steps + Send + Sync>>,
    pub models: fn() -> PathBuf,
    pub trash: fn(&Path) -> Result<(), String>,
    /// Whether the file's volume has a Recycle Bin (the trash call may delete for good elsewhere).
    pub recycle: fn(&Path) -> bool,
    pub free: fn(&Path) -> Option<u64>,
    pub opener: fn(&dyn AgentHost, Vec<PathBuf>) -> Result<(), String>,
    pub list: Lister,
    pub info: Prober,
    pub poll: Poller,
    /// The input devices; blocking, called on a worker.
    pub mics: fn() -> Result<Vec<InputDevice>, String>,
}

impl Dispatcher {
    pub fn new(ctx: Ctx, consent: Box<dyn Consent>, list: Lister, info: Prober) -> Dispatcher {
        let jobs = Jobs::default();
        Dispatcher {
            ctx,
            consent,
            agent_job: jobs.flag(),
            jobs,
            steps: None,
            models: model_dir,
            trash: crate::videos::delete_to_trash,
            recycle: volume::has_recycle_bin,
            free: volume::free_bytes,
            opener: |h, paths| h.open_editor(paths),
            list,
            info,
            poll: Jobs::state,
            mics: crate::audio::devices::list_inputs,
        }
    }
}

/// Live state for `decide`; every field comes from the flag that really guards that action.
pub fn gui_state(h: &dyn AgentHost, d: &Dispatcher) -> GuiState {
    let EditorState { dirty: editor_dirty, name: editor_name, clips: editor_clips } = h.editor();
    GuiState {
        recording: h.recording(),
        busy: h.busy() || d.ctx.is_busy(),
        exporting: h.exporting(),
        agent_job: d.agent_job.load(SeqCst),
        current_origin: d.ctx.origin(),
        can_stop_user: h.settings().mcp_can_stop_user_recordings,
        // the name the recorder generated in the Videos folder: already the canonical bare name
        active_name: d.ctx.session().map(|(_, n)| n),
        editor_dirty,
        editor_name,
        editor_clips,
    }
}

/// UI thread: decide and act in one step. After consent the state is read and decided again, so a change while
/// the dialog was open (a user recording started, the editor became dirty) refuses instead of acting.
pub fn dispatch(h: &dyn AgentHost, req: Request, rt: ReplyTx) {
    dispatch_as(h, &Caller::Agent, req, rt)
}

/// `dispatch` for any caller. Only an agent is ever asked about (`decide_for` never asks for a phone).
pub fn dispatch_as(h: &dyn AgentHost, caller: &Caller, req: Request, rt: ReplyTx) {
    let Some(d) = h.dispatcher() else { return rt.send(Err(NOT_RUNNING.into())) };
    if rt.dead() {
        return;
    }
    // a name that breaks the rules is refused before the policy and before any consent dialog is opened for it
    let bad_name = match &req {
        Request::DeleteRecording { name, .. } => !jobs::is_mp4(name),
        Request::OpenInEditor { name } => !names::name_ok(name),
        _ => false,
    };
    if bad_name {
        return rt.send(Err(BAD_NAME.into()));
    }
    match decide_for(caller, &req, &gui_state(h, &d), &h.settings()) {
        Decision::Refuse(e) => rt.send(Err(e.into())),
        Decision::Run => act_as(h, &d, caller, req, rt, false, None),
        // a delete that `resolve` will refuse (a link, a missing file) is refused before the user is asked
        Decision::AskConsent => match &req {
            Request::DeleteRecording { name, confirm } => {
                let (dir, name, confirm, post) = (effective_dir(h.settings().output_dir), name.clone(), *confirm, h.agent_post());
                let _ = std::thread::Builder::new().name("mcp-resolve".into()).spawn(move || match names::resolve(&dir, &name) {
                    Err(e) => rt.send(Err(e)),
                    Ok(path) => {
                        let path = jobs::plain(path);
                        // the question names the file as the folder spells it, not as the agent did
                        let req = Request::DeleteRecording { name: bare_name(&path), confirm };
                        match seen(&path) {
                            // gone since `resolve`: its constant error
                            None => rt.send(Err(names::not_found())),
                            seen => {
                                let _ = post(Box::new(move |h| ask_consent(h, req, rt, seen)));
                            }
                        }
                    }
                });
            }
            _ => ask_consent(h, req, rt, None),
        },
    }
}

/// UI thread: asks the user, then reads the state and decides again.
fn ask_consent(h: &dyn AgentHost, mut req: Request, rt: ReplyTx, seen: Option<Seen>) {
    let Some(d) = h.dispatcher() else { return rt.send(Err(NOT_RUNNING.into())) };
    if rt.dead() {
        return;
    }
    // the state may have changed while the worker looked at the disk
    if let Decision::Refuse(e) = decide_for(&Caller::Agent, &req, &gui_state(h, &d), &h.settings()) {
        return rt.send(Err(e.into()));
    }
    if matches!(&req, Request::DeleteRecording { name, .. } | Request::OpenInEditor { name } if !showable(name)) {
        return rt.send(Err(BAD_NAME.into()));
    }
    // the recording uses what the question shows, whatever a phone or the user changes while it is open
    if let Request::StartRecording { audio: audio @ None, .. } = &mut req {
        *audio = Some(h.settings().audio.into());
    }
    let again = d.clone();
    let r = req.clone();
    let watch = rt.watcher();
    let network = rt.network;
    d.consent.ask(
        h,
        &req,
        network,
        Box::new(move |h, answer| {
            if rt.dead() {
                return;
            }
            match answer.map(|()| decide_for(&Caller::Agent, &r, &gui_state(h, &again), &h.settings())) {
                Err(e) | Ok(Decision::Refuse(e)) => rt.send(Err(e.into())),
                Ok(Decision::AskConsent | Decision::Run) => act(h, &again, r, rt, true, seen),
            }
        }),
        watch,
    );
}

fn off_ui(rt: ReplyTx, f: impl FnOnce() -> Reply + Send + 'static) {
    // a failed spawn drops `rt`: the waiting handler sees the channel close
    let _ = std::thread::Builder::new().name("mcp-read".into()).spawn(move || rt.send(f()));
}

/// `names::resolve` on a worker (it touches the disk), then `then` on the UI thread with the canonical path. A request
/// that cannot be resolved is answered with `resolve`'s constant error; a worker that cannot start drops `rt`.
fn resolve_then(h: &dyn AgentHost, dir: PathBuf, name: String, rt: ReplyTx, consented: bool, then: impl FnOnce(&dyn AgentHost, PathBuf, ReplyTx, bool) + Send + 'static) {
    let post = h.agent_post();
    let _ = std::thread::Builder::new().name("mcp-resolve".into()).spawn(move || match names::resolve(&dir, &name) {
        Err(e) => rt.send(Err(e)),
        Ok(path) => {
            let _ = post(Box::new(move |h| then(h, path, rt, consented)));
        }
    });
}

fn bare_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The last UI-thread step of open/delete: the request again, with the canonical name, against the state of this
/// moment. `Run` and (after consent) `AskConsent` go on; an `AskConsent` nobody was asked about is refused.
fn final_check(h: &dyn AgentHost, d: &Dispatcher, req: &Request, consented: bool) -> Result<(), &'static str> {
    match decide_for(&Caller::Agent, req, &gui_state(h, d), &h.settings()) {
        Decision::Refuse(e) => Err(e),
        Decision::Run => Ok(()),
        Decision::AskConsent if consented => Ok(()),
        Decision::AskConsent => Err(EDITOR_DIRTY),
    }
}

pub fn finish_open(h: &dyn AgentHost, path: PathBuf, rt: ReplyTx, consented: bool) {
    let Some(d) = h.dispatcher() else { return rt.send(Err(NOT_RUNNING.into())) };
    if rt.dead() {
        return;
    }
    match final_check(h, &d, &Request::OpenInEditor { name: bare_name(&path) }, consented) {
        Err(e) => rt.send(Err(e.into())),
        Ok(()) => {
            let opened = (d.opener)(h, vec![jobs::plain(path)]);
            rt.send(opened.map(|()| Response::Opened));
        }
    }
}

/// `seen`: what the user was asked about; a file that differs from it is kept.
pub fn finish_delete(h: &dyn AgentHost, path: PathBuf, rt: ReplyTx, consented: bool, seen: Option<Seen>) {
    let Some(d) = h.dispatcher() else { return rt.send(Err(NOT_RUNNING.into())) };
    if rt.dead() {
        return;
    }
    let name = bare_name(&path);
    match final_check(h, &d, &Request::DeleteRecording { name: name.clone(), confirm: true }, consented) {
        Err(e) => rt.send(Err(e.into())),
        // the shell's trash API does not take the verbatim form that `resolve` returns; the Recycle Bin check asks
        // the shell too, so it runs on the worker with the trash call, never on the UI thread
        Ok(()) => {
            let (trash, recycle) = (d.trash, d.recycle);
            let guarded = move |p: &Path| {
                if !recycle(p) {
                    Err(NO_BIN.to_string())
                } else if seen.is_some_and(|s| self::seen(p) != Some(s)) {
                    Err(CHANGED.to_string())
                } else {
                    trash(p)
                }
            };
            h.trash(name, jobs::plain(path), Box::new(guarded), Box::new(move |r| {
                rt.send(match r {
                    Ok(()) => Ok(Response::Deleted),
                    Err(e) if e == NO_BIN || e == CHANGED => Err(e),
                    Err(_) => Err(TRASH_FAILED.to_string()),
                })
            }))
        }
    }
}

/// Starts an agent job; the Videos list is refreshed when it ends (best effort: nobody waits for the UI thread).
fn start_job(h: &dyn AgentHost, d: &Dispatcher, kind: JobKind, run: impl FnOnce(&AtomicBool, &mut dyn FnMut(f64)) -> Result<PathBuf, String> + Send + 'static) -> Reply {
    if let Some(m) = h.start_blocked() {
        return Err(m.into());
    }
    let post = h.agent_post();
    d.jobs
        .start(kind, move |c, p| {
            let r = run(c, p);
            let _ = post(Box::new(|h| h.refresh_videos(None)));
            r
        })
        .map(|id| Response::Job { id })
}

/// The agent's view of a start/stop outcome: constant refusals pass, any other error is `RECORD_FAILED`.
fn scrub(r: Reply) -> Reply {
    r.map_err(|e| if e == record::NOT_RECORDING || e == BUSY || e == UPDATING { e } else { RECORD_FAILED.to_string() })
}

/// `consented`: the user answered Allow to this very request (it is the second run of `act` after the dialog).
pub fn act(h: &dyn AgentHost, d: &Dispatcher, req: Request, rt: ReplyTx, consented: bool, seen: Option<Seen>) {
    act_as(h, d, &Caller::Agent, req, rt, consented, seen)
}

fn act_as(h: &dyn AgentHost, d: &Dispatcher, caller: &Caller, req: Request, rt: ReplyTx, consented: bool, seen: Option<Seen>) {
    let dir = || effective_dir(h.settings().output_dir);
    match req {
        Request::Status => {
            let s = d.ctx.session();
            let engine = serde_json::to_value(h.settings().engine).ok().and_then(|v| v.as_str().map(String::from));
            rt.send(Ok(Response::Status(Status {
                gui_running: true,
                recording: h.recording(),
                elapsed_s: s.as_ref().map_or(0, |s| s.0),
                engine: engine.unwrap_or_default(),
                output_name: s.map(|s| s.1),
                started_by_agent: d.ctx.origin() == Some(Origin::Agent),
                game: h.status_game(&d.ctx),
                recording_game: d.ctx.origin() == Some(Origin::Game),
                busy: h.busy() || d.ctx.is_busy() || h.exporting() || d.agent_job.load(SeqCst),
            })))
        }
        Request::ListRecordings { limit } => {
            let (dir, list) = (dir(), d.list);
            off_ui(rt, move || Ok(Response::Recordings(list(&dir, limit.unwrap_or(DEFAULT_LIMIT)))));
        }
        Request::GetRecordingInfo { name } => {
            let (dir, info) = (dir(), d.info);
            off_ui(rt, move || info(&dir, &name).map(Response::Info));
        }
        Request::StartRecording { audio, max_seconds } => {
            // a phone records what the PC's settings say
            let (origin, audio) = match caller {
                Caller::Agent => (Origin::Agent, audio.map(Into::into)),
                Caller::Remote { .. } => (Origin::Remote, None),
            };
            if let Caller::Remote { device, .. } = caller {
                d.ctx.set_strip_name(device.clone());
            }
            match record::start_from(h, &d.ctx, origin, audio, max_seconds, None) {
                Ok(()) => d.ctx.set_reply(Box::new(move |r| rt.send(scrub(r)))),
                Err(e) => rt.send(scrub(Err(e))),
            }
        }
        // Not recording: `stop_from` answers NOT_RECORDING and touches nothing.
        Request::StopRecording => match record::stop_from(h, &d.ctx) {
            Ok(()) => d.ctx.set_reply(Box::new(move |r| rt.send(scrub(r)))),
            Err(e) => rt.send(scrub(Err(e))),
        },
        // pure checks here, so a bad argument is answered at once; the disk and ffprobe work is the job's own
        Request::ExportVideo(a) => {
            let (dir, steps, free) = (dir(), job_steps(h, d), d.free);
            let r = jobs::check_args(&a).and_then(|()| start_job(h, d, JobKind::Export, move |c, p| jobs::run_export(&dir, &a, &*steps, &free, c, p)));
            rt.send(r)
        }
        Request::TranscribeToSrt { name, language } => {
            let (dir, models, steps, model) = (dir(), (d.models)(), job_steps(h, d), h.settings().transcript_model);
            let r = jobs::check_transcribe(&name, &language)
                .and_then(|()| model_present_in(&models, model).map(drop).ok_or_else(|| MODEL_MISSING.to_string()))
                .and_then(|()| {
                    start_job(h, d, JobKind::Transcribe, move |c, p| jobs::run_transcribe(&dir, &models, model, &name, &language, &*steps, c, p))
                });
            rt.send(r)
        }
        Request::JobStatus { id } => {
            let (jobs, poll) = (d.jobs.clone(), d.poll);
            off_ui(rt, move || match poll(&jobs, id) {
                Some(s) => Ok(Response::JobState { id, done: s.result.is_some(), progress: s.progress, result: s.result }),
                None => Err(NO_JOB.into()),
            });
        }
        Request::OpenInEditor { name } => resolve_then(h, dir(), name, rt, consented, finish_open),
        Request::GetSettings => {
            let (settings, mics) = (readable(&h.settings()), d.mics);
            off_ui(rt, move || Ok(settings_reply(settings, &mics().unwrap_or_default())));
        }
        Request::SetSettings(p) => set_settings(h, d, caller.clone(), p, rt, consented),
        Request::DeleteRecording { name, .. } if !jobs::is_mp4(&name) => rt.send(Err(BAD_NAME.into())),
        Request::DeleteRecording { name, .. } => {
            resolve_then(h, dir(), name, rt, consented, move |h, path, rt, consented| finish_delete(h, path, rt, consented, seen))
        }
    }
}

fn settings_reply(settings: serde_json::Value, mics: &[InputDevice]) -> Response {
    let mics: Vec<_> = mics.iter().map(|m| serde_json::json!({ "id": m.id, "name": m.name })).collect();
    Response::Settings(serde_json::json!({ "settings": settings, "mics": mics }))
}

/// The microphones are listed on a worker; the change is then decided again against the state of that moment.
fn set_settings(h: &dyn AgentHost, d: &Dispatcher, caller: Caller, patch: SettingsPatch, rt: ReplyTx, consented: bool) {
    let (post, mics) = (h.agent_post(), d.mics);
    let _ = std::thread::Builder::new().name("mcp-devices".into()).spawn(move || {
        let mics = mics().unwrap_or_default();
        let _ = post(Box::new(move |h| {
            let Some(d) = h.dispatcher() else { return rt.send(Err(NOT_RUNNING.into())) };
            if rt.dead() {
                return;
            }
            let req = Request::SetSettings(patch.clone());
            let refused = match decide_for(&caller, &req, &gui_state(h, &d), &h.settings()) {
                Decision::Refuse(e) => Some(e),
                Decision::AskConsent if !consented => Some(DENIED),
                Decision::AskConsent | Decision::Run => None,
            };
            rt.send(match refused {
                Some(e) => Err(e.into()),
                None => h.apply_patch(&patch, &mics).map(|()| settings_reply(readable(&h.settings()), &mics)),
            });
        }));
    });
}

/// Server thread: post to the UI thread and wait, polling `closing` so shutdown never waits on the UI thread. `gone` is
/// what a late consent looks at: it turns true when the client left and, at the latest, when this returns.
fn ask_ui(post: &AgentPost, closing: &Arc<AtomicBool>, gone: Arc<AtomicBool>, left: fn() -> bool, caller: &Caller, network: bool, req: Request) -> Reply {
    struct Gone(Arc<AtomicBool>);
    impl Drop for Gone {
        fn drop(&mut self) {
            self.0.store(true, SeqCst);
        }
    }
    let (tx, rx) = channel();
    let gone = Gone(gone);
    let rt = ReplyTx { tx, gone: gone.0.clone(), closing: closing.clone(), network };
    let caller = caller.clone();
    if !post(Box::new(move |h| dispatch_as(h, &caller, req, rt))) {
        return Err(NOT_RUNNING.into());
    }
    let end = Instant::now() + WAIT;
    loop {
        // the client left: nobody is waiting for an answer, so nothing may be done for it
        if closing.load(SeqCst) || gone.0.load(SeqCst) || left() {
            return Err(NOT_RUNNING.into());
        }
        match rx.recv_timeout(TICK) {
            Ok(r) => return r,
            Err(RecvTimeoutError::Timeout) if Instant::now() >= end => return Err(TIMED_OUT.into()),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(NOT_RUNNING.into()),
        }
    }
}

/// The request's wire name.
fn op(req: &Request) -> String {
    serde_json::to_value(req).ok().and_then(|v| Some(v.get("op")?.as_str()?.to_owned())).unwrap_or_default()
}

/// What every transport shares: the log, the Agents page and the way to the UI thread.
#[derive(Clone)]
struct Line {
    post: AgentPost,
    log: Arc<ActivityLog>,
    gen: Arc<AtomicU64>,
    closing: Arc<AtomicBool>,
    /// When each kind of repeatable line was last written (`quiet`).
    said: Arc<Mutex<HashMap<String, Instant>>>,
}

/// How often one client can repeat the same kind of line: the log is short, and a stolen token must not push the
/// pairing and start lines out of it.
const REPEAT: Duration = Duration::from_secs(60);

impl Line {
    /// Rate check, then the UI step, then the log line. A phone's Stop is never limited, and its reads are not logged
    /// (the page polls them). `network`: the token a network agent used.
    fn serve(&self, rate: &Mutex<RateLimit>, caller: &Caller, network: Option<&str>, req: Request, gone: Arc<AtomicBool>, left: fn() -> bool) -> Reply {
        let phone = matches!(caller, Caller::Remote { .. });
        let limited = is_mutating(&req) && !(phone && req == Request::StopRecording);
        let reply = if limited && !lock(rate).allow(Instant::now()) {
            Err(RATE.into())
        } else {
            ask_ui(&self.post, &self.closing, gone, left, caller, network.is_some(), req.clone())
        };
        // a poll that finds the job still running is not worth a line: agents poll every few seconds
        let polling = matches!((&req, &reply), (Request::JobStatus { .. }, Ok(Response::JobState { done: false, .. })));
        let phone_read = phone && matches!(req, Request::Status | Request::ListRecordings { .. } | Request::GetSettings);
        // a phone's refused calls (a Stop with nothing to stop is never rate limited)
        let repeat = match caller {
            Caller::Remote { device, .. } if reply.is_err() => self.quiet(format!("phone {device} {}", op(&req))),
            _ => false,
        };
        if !polling && !phone_read && !repeat {
            let line = entry_for(chrono::Local::now(), caller, &req, &reply);
            self.append(&network.map_or(line.clone(), |token| tagged(&line, "agent", token)));
        }
        reply
    }

    /// True when a line of this kind was written less than `REPEAT` ago; otherwise the caller writes it now.
    fn quiet(&self, kind: String) -> bool {
        let now = Instant::now();
        let mut said = lock(&self.said);
        said.retain(|_, at| now.duration_since(*at) < REPEAT);
        let quiet = said.contains_key(&kind);
        said.entry(kind).or_insert(now);
        quiet
    }

    /// One line into the log and onto the Agents page.
    fn append(&self, line: &str) {
        let g0 = self.gen.load(SeqCst);
        let _ = self.log.append(line); // best-effort
        let lines = self.log.lines();
        let gen = self.gen.clone();
        let _ = (self.post)(Box::new(move |h| show_if_current(h, &gen, g0, lines)));
    }
}

/// One limiter for every connection and every server start.
fn handler(line: Line, rate: Arc<Mutex<RateLimit>>) -> pipe::Handler {
    // the pipe closed by the agent is how it leaves
    Arc::new(move |req: Request| line.serve(&rate, &Caller::Agent, None, req, Default::default(), pipe::client_gone))
}

/// The way in for the in-process server (`/mcp`, `/api`). Make one per `serve` and `shutdown` it with the server:
/// shutting down is final.
#[cfg(feature = "remote")]
pub struct UiGate {
    line: Line,
    /// Apart, so an agent cannot use up the phone's one change a second, nor the other way round.
    agents: Mutex<RateLimit>,
    phones: Mutex<RateLimit>,
    settings_file: PathBuf,
}

#[cfg(feature = "remote")]
impl UiGate {
    /// `log` and `gen` are the Agents page's own (`Mcp::log`, `Mcp::gen`); `settings_file` is the app's `settings.json`.
    pub fn new(post: AgentPost, log: Arc<ActivityLog>, gen: Arc<AtomicU64>, settings_file: PathBuf) -> Self {
        UiGate { line: Line { post, log, gen, closing: Default::default(), said: Default::default() }, agents: Default::default(), phones: Default::default(), settings_file }
    }

    /// Calls in flight answer `NOT_RUNNING` and an open question is taken down; never waits for the UI thread.
    pub fn shutdown(&self) {
        self.line.closing.store(true, SeqCst);
    }

    /// The file, not the UI thread: the server's thread must not wait for it.
    fn saved(&self) -> crate::settings::Settings {
        crate::settings::Settings::peek(&self.settings_file)
    }
}

#[cfg(feature = "remote")]
impl Gate for UiGate {
    fn call(&self, caller: &Caller, req: Request, gone: &Arc<AtomicBool>) -> Reply {
        if self.line.closing.load(SeqCst) {
            return Err(NOT_RUNNING.into());
        }
        let rate = match caller {
            Caller::Agent => &self.agents,
            Caller::Remote { .. } => &self.phones,
        };
        self.line.serve(rate, caller, None, req, gone.clone(), || false)
    }
    fn call_network(&self, token: &str, req: Request, gone: &Arc<AtomicBool>) -> Reply {
        if self.line.closing.load(SeqCst) {
            return Err(NOT_RUNNING.into());
        }
        self.line.serve(&self.agents, &Caller::Agent, Some(token), req, gone.clone(), || false)
    }
    fn read(&self, token: &str, req: &Request) {
        if !self.line.quiet(format!("network {token} {}", op(req))) {
            let line = entry_for(chrono::Local::now(), &Caller::Agent, req, &Ok(Response::Opened));
            self.line.append(&tagged(&line, "agent", token));
        }
    }
    fn refused(&self, status: u16, why: &'static str, unlogged: u64) {
        self.line.append(&refusal(chrono::Local::now(), status, why, unlogged));
    }
    fn videos_dir(&self) -> PathBuf {
        effective_dir(self.saved().output_dir)
    }
    fn settings_json(&self) -> serde_json::Value {
        crate::mcp_tools::public_settings(&self.saved())
    }
}

/// The server's side of agent access. The front end owns the retry timer (`RETRY_STEP`, while `retry_from` is set).
pub struct Mcp {
    post: AgentPost,
    pub pipe: Result<String, String>,
    pub token_file: PathBuf,
    /// No safe token file location (`platform::paths::NO_STATE_DIR` says why): access stays off and the page says why.
    pub token_error: Option<String>,
    pub new_token: fn() -> Result<String, String>,
    pub token: Arc<Mutex<String>>,
    pub rate: Arc<Mutex<RateLimit>>,
    pub log: Arc<ActivityLog>,
    /// Bumped by Clear: a refresh that read the log before it must not put the cleared lines back.
    pub gen: Arc<AtomicU64>,
    pub server: Option<(Server, Arc<AtomicBool>)>,
    /// The last stop timed out and left its thread holding the pipe name: "already" then means ours, not another window.
    pub detached: bool,
    /// App start: set while "already" is retried (every `RETRY_STEP`, by `retry_tick`, for `STARTUP_RETRY` from this
    /// instant), as the instance an update just closed can hold the name a moment longer. Never sleeps.
    pub retry_from: Option<Instant>,
}

pub const STARTUP_RETRY: Duration = Duration::from_secs(5);
pub const RETRY_STEP: Duration = Duration::from_millis(250);
pub const WAITING: &str = "Waiting for the previous recorder instance to let go";

/// The newest `SHOWN_LINES` log lines, newest first, on the Agents page (UI thread; the lines are already sanitised).
pub fn show_activity(h: &dyn AgentHost, mut lines: Vec<String>) {
    lines.reverse();
    lines.truncate(SHOWN_LINES);
    h.set_agent_activity(lines);
}

/// Shows `lines` unless a Clear happened since `g0` was read (UI thread).
pub fn show_if_current(h: &dyn AgentHost, gen: &AtomicU64, g0: u64, lines: Vec<String>) {
    if gen.load(SeqCst) == g0 {
        show_activity(h, lines);
    }
}

/// The Claude Code command that registers `recorder-mcp` (`.exe` on Windows) in `exe_dir` for the user (not just this folder); it
/// holds no secret. Options come before the server name, the command after `--` (code.claude.com/docs/en/mcp).
pub fn copy_command_text(exe_dir: &Path) -> Result<String, String> {
    add_line(&exe_dir.join(format!("recorder-mcp{}", crate::platform::exe_suffix())), "")
}

/// `exe` quoted for the platform's shell, followed by `args`.
fn add_line(exe: &Path, args: &str) -> Result<String, String> {
    let exe = exe.to_str().ok_or("The program folder is not valid UTF-8, so the setup command cannot be copied safely")?;
    #[cfg(windows)]
    let arg = format!("\"{exe}\"");
    // single quotes: a shell expands nothing inside them; an embedded `'` is closed, escaped and reopened
    #[cfg(not(windows))]
    let arg = format!("'{}'", exe.replace('\'', r"'\''"));
    Ok(format!("claude mcp add --transport stdio --scope user recorder -- {arg}{args}"))
}

/// Inside an AppImage the program folder is a mount that is gone when the app exits: the command then names the
/// AppImage file, whose AppRun starts the server for `--mcp`. `appimage` and `appdir` are the runtime's `APPIMAGE` and
/// `APPDIR`; they are inherited by child processes, so they count only when `exe` is inside `appdir`.
fn command_for(exe: &Path, appimage: Option<PathBuf>, appdir: Option<PathBuf>) -> Result<String, String> {
    match (appimage, appdir) {
        (Some(image), Some(dir)) if exe.starts_with(&dir) => add_line(&image, " --mcp"),
        _ => copy_command_text(exe.parent().ok_or("Cannot find this program's folder")?),
    }
}

pub fn copy_command_for_this_exe() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| format!("Cannot find this program: {e}"))?;
    let var = |k| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    command_for(&exe, var("APPIMAGE"), var("APPDIR"))
}

impl Mcp {
    pub fn new(h: &dyn AgentHost, pipe: Result<String, String>, token_file: PathBuf, log: ActivityLog, new_token: fn() -> Result<String, String>) -> Self {
        let _ = std::fs::remove_file(token_file.with_extension("token.tmp")); // left by a crash mid-write
        Mcp {
            post: h.agent_post(),
            pipe,
            token_file,
            token_error: None,
            new_token,
            token: Default::default(),
            rate: Default::default(),
            log: Arc::new(log),
            gen: Default::default(),
            server: None,
            detached: false,
            retry_from: None,
        }
    }

    /// Why access does not work, on the Agents page (empty: fine).
    pub fn set_state(&self, h: &dyn AgentHost, s: &str) {
        h.set_agent_state(s);
    }

    /// UI thread. On: serve and write the token file; off: stop and remove it, deny an open question and forget
    /// an earlier failure. No restart needed.
    pub fn set_enabled(&mut self, h: &dyn AgentHost, on: bool) {
        match (on, self.server.is_some()) {
            (true, false) => self.start(h),
            (false, _) => {
                self.stop_retry();
                self.stop(h.dispatcher().as_deref(), Some(h));
                self.set_state(h, "");
            }
            _ => {}
        }
    }

    fn start(&mut self, h: &dyn AgentHost) {
        self.set_state(h, "");
        if let Some(e) = &self.token_error {
            return self.set_state(h, &format!("Agent access is off: {e}"));
        }
        let token = match (self.new_token)() {
            Ok(t) => t,
            Err(e) => return self.set_state(h, &format!("Agent access is off: {e}")),
        };
        let name = match &self.pipe {
            Ok(n) => n.clone(),
            Err(e) => return self.set_state(h, &format!("Agent access is off: {e}")),
        };
        // macOS keeps the token in the settings folder, which saving the settings makes with the default mode
        #[cfg(unix)]
        if let Some(dir) = self.token_file.parent() {
            crate::control::unix_token::tighten_own_dir(dir);
        }
        *lock(&self.token) = token.clone();
        let closing = Arc::new(AtomicBool::new(false));
        let line = Line { post: self.post.clone(), log: self.log.clone(), gen: self.gen.clone(), closing: closing.clone(), said: Default::default() };
        let handler = handler(line, self.rate.clone());
        match pipe::serve_with(&name, self.token.clone(), handler, Config::default(), closing.clone()) {
            // the token file only after the pipe is ours: a second window must not overwrite the first's token
            Ok(s) => match wire::write_token(&self.token_file, &token) {
                Ok(()) => {
                    self.detached = false;
                    self.stop_retry();
                    self.server = Some((s, closing));
                }
                Err(e) => {
                    closing.store(true, SeqCst);
                    let _ = s.stop();
                    self.set_state(h, &format!("Agent access is off: {e}"));
                }
            },
            Err(e) if e.contains("already") && self.retry_from.is_some() => self.set_state(h, WAITING),
            Err(e) if e.contains("already") => self.set_state(h, if self.detached { STILL_STOPPING } else { ANOTHER }),
            Err(e) => self.set_state(h, &format!("Agent access is off: {e}")),
        }
    }

    pub fn stop_retry(&mut self) {
        self.retry_from = None;
    }

    /// One retry step (UI thread): try again, or give up after `STARTUP_RETRY` (the plain "another window" error
    /// then shows), or stop when access was switched off or is already served.
    pub fn retry_tick(&mut self, h: &dyn AgentHost, now: Instant) {
        let Some(from) = self.retry_from else { return };
        if self.server.is_some() || !h.mcp_enabled() {
            return self.stop_retry();
        }
        if now.saturating_duration_since(from) >= STARTUP_RETRY {
            self.stop_retry();
        }
        self.start(h);
    }

    /// Pending requests are answered `NOT_RUNNING` and late consents become no-ops (`closing`) before the
    /// server is joined; waiting handlers notice within `TICK`, so this never waits on the UI thread. An open
    /// consent question is closed (denied) on the way, also when no server runs any more.
    fn stop(&mut self, d: Option<&Dispatcher>, h: Option<&dyn AgentHost>) {
        if let Some((_, closing)) = &self.server {
            closing.store(true, SeqCst);
        }
        if let (Some(h), Some(d)) = (h, d) {
            d.consent.cancel(h, DENIED);
        }
        // access revoked: an agent job has no one to report to any more
        if let Some(d) = d {
            d.jobs.cancel();
        }
        if let Some((s, _)) = self.server.take() {
            self.detached = s.stop().is_err();
            let _ = std::fs::remove_file(&self.token_file);
        }
    }

    /// App exit (and tests): stops serving and denies an open question. Safe to call twice.
    pub fn shutdown(&mut self, d: Option<&Dispatcher>, h: Option<&dyn AgentHost>) {
        self.stop(d, h);
    }

    /// UI thread only. Nothing to do while access is off (the next start makes a new token anyway).
    pub fn regenerate_token(&self) -> Result<(), String> {
        if self.server.is_none() {
            return Ok(());
        }
        wire::regenerate_token(&self.token_file, &self.token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::record::host_tests::Mem;
    #[cfg(feature = "remote")]
    use crate::app::record::testkit;
    #[cfg(feature = "remote")]
    use crate::control::policy::REMOTE_NO_START;
    use std::cell::{Cell, RefCell};

    thread_local! {
        static POST: RefCell<Option<AgentPost>> = const { RefCell::new(None) };
        static APPLIED: RefCell<Vec<(SettingsPatch, usize)>> = const { RefCell::new(Vec::new()) };
        static ASKED: RefCell<Vec<(Request, bool)>> = const { RefCell::new(Vec::new()) };
        static HELD: RefCell<Vec<Answer>> = const { RefCell::new(Vec::new()) };
        static DISPATCHER: RefCell<Option<Rc<Dispatcher>>> = const { RefCell::new(None) };
        static OPENS: Cell<u32> = const { Cell::new(0) };
    }

    struct Hold;
    impl Consent for Hold {
        fn ask(&self, _: &dyn AgentHost, req: &Request, network: bool, answer: Answer, _: Rc<dyn Fn() -> bool>) {
            ASKED.with(|a| a.borrow_mut().push((req.clone(), network)));
            HELD.with(|h| h.borrow_mut().push(answer));
        }
    }

    impl AgentHost for Mem {
        fn dispatcher(&self) -> Option<Rc<Dispatcher>> {
            DISPATCHER.with(|d| d.borrow().clone())
        }
        fn agent_post(&self) -> AgentPost {
            POST.with(|p| p.borrow().clone()).unwrap_or_else(|| Arc::new(|_| false))
        }
        fn exporting(&self) -> bool {
            false
        }
        fn mcp_enabled(&self) -> bool {
            true
        }
        fn open_editor(&self, _: Vec<PathBuf>) -> Result<(), String> {
            OPENS.with(|o| o.set(o.get() + 1));
            Err("The editor is not available yet".into())
        }
        fn status_game(&self, _: &Ctx) -> Option<String> {
            None
        }
        fn trash(&self, _: String, _: PathBuf, _: Box<dyn FnOnce(&Path) -> Result<(), String> + Send>, _: Box<dyn FnOnce(Result<(), String>) + Send>) {
            panic!("no test here deletes");
        }
        fn apply_patch(&self, p: &SettingsPatch, mics: &[InputDevice]) -> Result<(), String> {
            APPLIED.with(|a| a.borrow_mut().push((p.clone(), mics.len())));
            Ok(())
        }
        fn set_agent_state(&self, _: &str) {}
        fn set_agent_activity(&self, _: Vec<String>) {}
        fn copy_text(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
    }

    fn fake() -> Mem {
        HELD.with(|h| h.borrow_mut().clear());
        let d = Dispatcher::new(Ctx::default(), Box::new(Hold), names::list, names::info);
        DISPATCHER.with(|x| *x.borrow_mut() = Some(Rc::new(d)));
        Mem::new()
    }

    fn reply_tx(gone: bool) -> (ReplyTx, std::sync::mpsc::Receiver<Reply>) {
        let (tx, rx) = channel();
        (ReplyTx { tx, gone: Arc::new(AtomicBool::new(gone)), closing: Default::default(), network: false }, rx)
    }

    fn start() -> Request {
        Request::StartRecording { audio: None, max_seconds: None }
    }

    #[test]
    fn consent_is_redecided_after_allow() {
        let h = fake();
        let (rt, rx) = reply_tx(false);
        dispatch(&h, start(), rt);
        // the user started a recording while the question was open
        h.st.borrow_mut().recording = true;
        HELD.with(|x| x.borrow_mut().pop()).expect("asked")(&h, Ok(()));
        assert!(rx.try_recv().expect("answered").is_err());
    }

    #[test]
    fn a_dead_reply_does_nothing() {
        let h = fake();
        let (rt, rx) = reply_tx(true);
        dispatch(&h, start(), rt);
        assert!(HELD.with(|x| x.borrow().is_empty()), "nobody is asked");
        // the client leaves while the question is open
        let (rt, rx2) = reply_tx(false);
        let gone = rt.gone.clone();
        dispatch(&h, start(), rt);
        gone.store(true, SeqCst);
        HELD.with(|x| x.borrow_mut().pop()).expect("asked")(&h, Ok(()));
        assert!(rx.try_recv().is_err() && rx2.try_recv().is_err() && !h.st.borrow().busy);
    }

    #[test]
    fn open_editor_error_reaches_the_agent() {
        let h = fake();
        let (rt, rx) = reply_tx(false);
        finish_open(&h, PathBuf::from("a.mp4"), rt, true);
        assert_eq!(rx.try_recv(), Ok(Err("The editor is not available yet".into())));
        assert_eq!(OPENS.with(Cell::get), 1);
    }

    #[cfg(feature = "remote")]
    fn phone(may_start: bool) -> Caller {
        Caller::Remote { device: "Pixel".into(), may_start }
    }

    #[cfg(feature = "remote")]
    fn mics() -> Result<Vec<InputDevice>, String> {
        Ok(vec![InputDevice { id: "usb".into(), name: "USB Mic".into(), is_default: false }])
    }

    #[cfg(feature = "remote")]
    fn patch(v: serde_json::Value) -> Request {
        Request::SetSettings(serde_json::from_value(v).unwrap())
    }

    #[cfg(feature = "remote")]
    /// The phone's world: a fake recorder, a gate, and this thread as the UI thread.
    struct World {
        h: Mem,
        counts: testkit::Counts,
        gate: Arc<UiGate>,
        log: Arc<ActivityLog>,
        jobs: std::sync::mpsc::Receiver<AgentJob>,
        dir: testkit::TempDir,
    }

    #[cfg(feature = "remote")]
    fn world() -> World {
        HELD.with(|h| h.borrow_mut().clear());
        APPLIED.with(|a| a.borrow_mut().clear());
        let (start, counts) = testkit::engine();
        let mut d = Dispatcher::new(Ctx::with_engine(start, testkit::no_persist), Box::new(Hold), names::list, names::info);
        d.mics = mics;
        DISPATCHER.with(|x| *x.borrow_mut() = Some(Rc::new(d)));
        let dir = testkit::TempDir::new("gate");
        let log = Arc::new(ActivityLog::new(dir.0.join("a.log"), 100));
        let (tx, jobs) = channel::<AgentJob>();
        let tx = Mutex::new(tx);
        let post: AgentPost = Arc::new(move |job| lock(&tx).send(job).is_ok());
        POST.with(|p| *p.borrow_mut() = Some(post.clone()));
        let gate = Arc::new(UiGate::new(post, log.clone(), Default::default(), dir.0.join("settings.json")));
        World { h: Mem::new(), counts, gate, log, jobs, dir }
    }

    #[cfg(feature = "remote")]
    impl World {
        /// One request on a server thread while this one runs what it posts.
        fn call(&self, caller: Caller, req: Request) -> Reply {
            let gate = self.gate.clone();
            let t = std::thread::spawn(move || gate.call(&caller, req, &Default::default()));
            while !t.is_finished() {
                if let Ok(job) = self.jobs.recv_timeout(Duration::from_millis(2)) {
                    job(&self.h);
                }
                self.h.pump(|s| !s.busy);
            }
            t.join().unwrap()
        }

        /// Lines of the log, once what was posted has run.
        fn lines(&self) -> Vec<String> {
            self.log.lines()
        }
    }

    #[cfg(feature = "remote")]
    #[test]
    fn a_phone_without_the_right_starts_nothing() {
        let w = world();
        assert_eq!(w.call(phone(false), start()), Err(REMOTE_NO_START.into()));
        assert_eq!(w.counts.starts(), 0);
        assert!(!w.h.st.borrow().recording && !w.h.st.borrow().busy);
        assert!(HELD.with(|x| x.borrow().is_empty()), "nobody is asked");
        assert!(w.lines()[0].contains("  remote:Pixel  start_recording  "), "{:?}", w.lines());
    }

    #[cfg(feature = "remote")]
    #[test]
    fn a_phone_with_the_right_starts_without_a_question_and_stops_at_once() {
        let w = world();
        let Ok(Response::Started { name }) = w.call(phone(true), start()) else { panic!("not started") };
        assert!(HELD.with(|x| x.borrow().is_empty()), "no dialog for the owner's phone");
        assert_eq!(w.counts.starts(), 1);
        // a second tap inside a second: not a second recording
        assert_eq!(w.call(phone(true), start()), Err(RATE.into()));
        std::thread::sleep(Duration::from_millis(1100));
        assert_eq!(w.call(phone(true), start()), Err(BUSY.into()));
        // Stop right after that change: never rate limited
        assert_eq!(w.call(phone(false), Request::StopRecording), Ok(Response::Stopped { name }));
        assert_eq!((w.counts.starts(), w.counts.stops()), (1, 1));
    }

    #[cfg(feature = "remote")]
    #[test]
    fn repeated_stops_and_refusals_from_a_phone_take_one_line_each() {
        let w = world();
        for _ in 0..5 {
            let _ = w.call(phone(false), Request::StopRecording);
            let _ = w.call(phone(false), start());
        }
        assert_eq!(w.lines().len(), 2, "{:?}", w.lines());
        // a real recording in between: its stop is a line again
        std::thread::sleep(Duration::from_millis(1100));
        let Ok(Response::Started { .. }) = w.call(phone(true), start()) else { panic!("not started") };
        w.call(phone(true), Request::StopRecording).unwrap();
        assert_eq!(w.lines().len(), 4, "{:?}", w.lines());
    }

    #[cfg(feature = "remote")]
    #[test]
    fn a_network_read_is_logged_once_a_minute_per_token_and_kind() {
        let w = world();
        let info = |n: &str| Request::GetRecordingInfo { name: n.into() };
        for _ in 0..3 {
            w.gate.read("ci", &Request::ListRecordings { limit: None });
        }
        w.gate.read("ci", &info("a.mp4"));
        w.gate.read("ci", &info("b.mp4"));
        w.gate.read("laptop", &Request::ListRecordings { limit: None });
        let l = w.lines();
        assert_eq!(l.len(), 3, "{l:?}");
        assert!(l[0].ends_with(r#"  agent:ci  list_recordings  {"limit":null}  ok"#), "{l:?}");
        assert!(l[1].ends_with(r#"  agent:ci  get_recording_info  {"name":"a.mp4"}  ok"#), "{l:?}");
        assert!(l[2].contains("agent:laptop"), "{l:?}");
    }

    #[cfg(feature = "remote")]
    #[test]
    fn a_phones_reads_are_not_logged() {
        let w = world();
        for _ in 0..3 {
            assert!(matches!(w.call(phone(false), Request::Status), Ok(Response::Status(_))));
            assert!(matches!(w.call(phone(false), Request::ListRecordings { limit: None }), Ok(Response::Recordings(_))));
            let Ok(Response::Settings(v)) = w.call(phone(false), Request::GetSettings) else { panic!("no settings") };
            assert_eq!(v["mics"], serde_json::json!([{"id": "usb", "name": "USB Mic"}]));
            assert_eq!(v["settings"].as_object().unwrap().len(), 15);
        }
        assert_eq!(w.lines(), Vec::<String>::new());
        // the same from an agent is on the list, as before
        w.call(Caller::Agent, Request::Status).unwrap();
        assert!(w.lines()[0].contains("  status  "), "{:?}", w.lines());
    }

    #[cfg(feature = "remote")]
    #[test]
    fn status_says_when_the_app_is_busy() {
        let w = world();
        let busy = || matches!(w.call(phone(false), Request::Status), Ok(Response::Status(s)) if s.busy);
        assert!(!busy());
        DISPATCHER.with(|d| d.borrow().as_ref().unwrap().agent_job.store(true, SeqCst));
        assert!(busy());
    }

    #[cfg(feature = "remote")]
    #[test]
    fn settings_from_a_phone_are_applied_and_logged() {
        let w = world();
        let r = w.call(phone(false), patch(serde_json::json!({"fps": 30})));
        assert!(matches!(r, Ok(Response::Settings(_))), "{r:?}");
        assert_eq!(APPLIED.with(|a| a.borrow().len()), 1);
        assert!(w.lines()[0].contains("  remote:Pixel  set_settings  {\"fps\":30}  ok"), "{:?}", w.lines());
        std::thread::sleep(Duration::from_millis(1100));
        assert_eq!(w.call(phone(false), patch(serde_json::json!({"webcam": true}))), Err(REMOTE_NO_START.into()));
        assert_eq!(APPLIED.with(|a| a.borrow().len()), 1);
    }

    #[cfg(feature = "remote")]
    #[test]
    fn an_agent_is_asked_before_capture_is_turned_on() {
        let h = fake();
        APPLIED.with(|a| a.borrow_mut().clear());
        let (rt, rx) = reply_tx(false);
        dispatch(&h, patch(serde_json::json!({"webcam": true})), rt);
        assert!(rx.try_recv().is_err(), "waits for the user");
        HELD.with(|x| x.borrow_mut().pop()).expect("asked")(&h, Err(DENIED));
        assert_eq!(rx.try_recv(), Ok(Err(DENIED.into())));
        assert!(APPLIED.with(|a| a.borrow().is_empty()));
    }

    #[cfg(feature = "remote")]
    /// The microphones are listed on a worker: a recording started meanwhile still locks the settings.
    #[test]
    fn a_patch_is_decided_again_after_the_worker() {
        let w = world();
        let gate = w.gate.clone();
        let t = std::thread::spawn(move || gate.call(&phone(false), patch(serde_json::json!({"fps": 30})), &Default::default()));
        w.jobs.recv_timeout(Duration::from_secs(5)).expect("dispatch")(&w.h);
        let apply = w.jobs.recv_timeout(Duration::from_secs(5)).expect("apply");
        w.h.st.borrow_mut().recording = true;
        apply(&w.h);
        assert_eq!(t.join().unwrap(), Err(BUSY.into()));
        assert!(APPLIED.with(|a| a.borrow().is_empty()));
    }

    #[cfg(feature = "remote")]
    #[test]
    fn a_client_that_left_and_a_shut_down_gate_do_nothing() {
        let w = world();
        let gone: Arc<AtomicBool> = Default::default();
        let (gate, g) = (w.gate.clone(), gone.clone());
        let t = std::thread::spawn(move || gate.call(&phone(true), start(), &g));
        let job = w.jobs.recv_timeout(Duration::from_secs(5)).expect("posted");
        gone.store(true, SeqCst);
        job(&w.h);
        assert!(t.join().unwrap().is_err());
        assert_eq!(w.counts.starts(), 0);
        w.gate.shutdown();
        assert_eq!(w.call(Caller::Agent, start()), Err(NOT_RUNNING.into()));
        assert_eq!(w.counts.starts(), 0);
    }

    #[cfg(feature = "remote")]
    #[test]
    fn the_gate_reads_the_videos_folder_and_the_agents_settings_from_the_file() {
        let w = world();
        let file = w.dir.0.join("settings.json");
        let s = crate::settings::Settings { output_dir: w.dir.0.clone(), ..Default::default() };
        s.save(&file).unwrap();
        assert_eq!(w.gate.videos_dir(), w.dir.0);
        let v = w.gate.settings_json();
        assert_eq!(v, crate::mcp_tools::public_settings(&s));
        assert!(v.get("output_dir").is_none());
    }

    #[cfg(feature = "remote")]
    /// The question and the log both tell a network agent from a local one.
    #[test]
    fn a_network_agent_is_named_in_the_question_and_the_log() {
        let w = world();
        ASKED.with(|a| a.borrow_mut().clear());
        let gate = w.gate.clone();
        let t = std::thread::spawn(move || gate.call_network("Claude  laptop", start(), &Default::default()));
        w.jobs.recv_timeout(Duration::from_secs(5)).expect("dispatch")(&w.h);
        let (req, network) = ASKED.with(|a| a.borrow().last().cloned()).expect("asked");
        assert!(network);
        assert_eq!(req, Request::StartRecording { audio: Some(w.h.settings().audio.into()), max_seconds: None });
        HELD.with(|x| x.borrow_mut().pop()).expect("asked")(&w.h, Err(DENIED));
        assert_eq!(t.join().unwrap(), Err(DENIED.into()));
        assert!(w.lines()[0].contains("  agent:Claude laptop  start_recording  "), "{:?}", w.lines());
        w.gate.refused(401, "no valid token", 3);
        assert!(w.lines().last().unwrap().ends_with("  network  refused  401 no valid token (3 more not logged)"), "{:?}", w.lines());
    }

    #[cfg(feature = "remote")]
    /// A name the dialog cannot show must not be allowable: the user would not know what they delete.
    #[test]
    fn a_name_the_question_cannot_show_is_refused_without_asking() {
        let h = fake();
        let dir = effective_dir(h.settings().output_dir);
        std::fs::create_dir_all(&dir).unwrap();
        let name = "keep\u{201d} to the Recycle Bin.mp4";
        std::fs::write(dir.join(name), b"x").unwrap();
        for req in [Request::DeleteRecording { name: name.into(), confirm: true }, Request::OpenInEditor { name: name.into() }] {
            let (rt, rx) = reply_tx(false);
            ask_consent(&h, req, rt, None);
            assert_eq!(rx.try_recv(), Ok(Err(BAD_NAME.into())));
        }
        assert!(HELD.with(|x| x.borrow().is_empty()), "nobody is asked");
    }

    #[cfg(feature = "remote")]
    /// Runs the copied command's argument through a real shell: it must come back as exactly the path, with no
    /// expansion and no injected command.
    #[cfg(unix)]
    fn shell_args(cmd: &str) -> Vec<u8> {
        let rest = cmd.strip_prefix("claude mcp add --transport stdio --scope user recorder -- ").unwrap();
        let out = std::process::Command::new("sh").arg("-c").arg(format!("printf '%s' {rest}")).output().unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{cmd}: {}", String::from_utf8_lossy(&out.stderr));
        out.stdout
    }


    #[cfg(feature = "remote")]
    #[test]
    fn copy_command_text_is_the_claude_mcp_add_line() {
        #[cfg(windows)]
        assert_eq!(
            copy_command_text(Path::new(r"C:\Program Files\recorder")).unwrap(),
            r#"claude mcp add --transport stdio --scope user recorder -- "C:\Program Files\recorder\recorder-mcp.exe""#
        );
        // the `.exe` is the Windows launcher only
        #[cfg(not(windows))]
        assert_eq!(
            copy_command_text(Path::new("/opt/recorder")).unwrap(),
            "claude mcp add --transport stdio --scope user recorder -- '/opt/recorder/recorder-mcp'"
        );
    }

    #[cfg(feature = "remote")]
    #[cfg(unix)]
    #[test]
    fn copy_command_survives_a_shell_for_hostile_folder_names() {
        let marker = std::env::temp_dir().join(format!("lp-f4-inject-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let m = marker.display();
        for dir in [
            "/o'pt/re corder".to_string(),
            "/opt/it's \"quoted\"".to_string(),
            format!("/opt/$(touch {m})"),
            format!("/opt/`touch {m}`"),
            format!("/opt/\"; touch {m}; \""),
            "/opt/line\nbreak".to_string(),
            "/opt/a b  c".to_string(),
            "/opt/$HOME/\\n".to_string(),
        ] {
            let cmd = copy_command_text(Path::new(&dir)).unwrap();
            assert_eq!(shell_args(&cmd), format!("{dir}/recorder-mcp").into_bytes(), "{cmd}");
        }
        assert!(!marker.exists(), "a folder name ran a command");
    }

    #[cfg(feature = "remote")]
    #[cfg(unix)]
    #[cfg(unix)]
    #[test]
    fn copy_command_names_the_appimage_not_its_mount() {
        let (exe, image) = (Path::new("/tmp/.mount_x/usr/bin/recorder-gpui"), PathBuf::from("/home/u/Apps/recorder rs.AppImage"));
        assert_eq!(
            command_for(exe, Some(image.clone()), Some("/tmp/.mount_x".into())).unwrap(),
            "claude mcp add --transport stdio --scope user recorder -- '/home/u/Apps/recorder rs.AppImage' --mcp"
        );
        // APPIMAGE inherited from some other AppImage that started us
        for dir in [Some(PathBuf::from("/tmp/.mount_other")), None] {
            assert_eq!(command_for(exe, Some(image.clone()), dir), copy_command_text(exe.parent().unwrap()));
        }
    }

    #[cfg(feature = "remote")]
    #[test]
    fn copy_command_refuses_a_non_utf8_folder() {
        use std::os::unix::ffi::OsStrExt;
        let p = Path::new(std::ffi::OsStr::from_bytes(b"/opt/bad\xff"));
        assert!(copy_command_text(p).unwrap_err().contains("UTF-8"));
    }
}
