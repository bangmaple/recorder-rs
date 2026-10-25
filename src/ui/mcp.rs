//! Agent access: serves the control pipe while `mcp_enabled` is on and runs every request on the UI thread through
//! the same record paths as REC/F12, behind `policy::decide` and the user's consent.
//!
//! Threads: the pipe thread applies the rate limit, posts the request to the UI thread, waits for the reply and
//! writes the activity log. The UI thread decides and acts in one step; disk and ffprobe reads go to a worker.

use super::consent::DialogConsent;
use super::record::{self, Ctx, Origin};
use super::settings::{effective_dir, read_settings};
use super::{clipboard, dialogs, editor, set_status};
use crate::App;
use recorder::control::activity::{entry, ActivityLog};
use recorder::control::pipe::{self, Config, Server};
use recorder::control::policy::{decide, is_mutating, Decision, GuiState, RateLimit};
use recorder::control::{names, wire, RecInfo, Reply, Request, Response, Status, DENIED, NOT_RUNNING, RATE, TIMED_OUT};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub const NOT_YET: &str = "Not available yet in this version";
pub const ANOTHER: &str = "Another recorder window serves agents";
pub const STILL_STOPPING: &str = "Agent access is still stopping; turn it on again in a few seconds";
/// Activity lines the Agents page shows, newest first.
const SHOWN_LINES: usize = 50;
/// Longer than the 60 s consent so the dialog's own timeout answers first.
const WAIT: Duration = Duration::from_secs(70);
const TICK: Duration = Duration::from_millis(100);
const LOG_LINES: usize = 500;
const DEFAULT_LIMIT: u32 = 50;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The user's answer: `Ok` = allowed, `Err` = `DENIED` or `TIMED_OUT`. Called at most once, on the UI thread.
pub type Answer = Box<dyn FnOnce(&App, Result<(), &'static str>)>;

/// Asks the user about a request that `policy::decide` marked `AskConsent`. The consent dialog implements this.
pub trait Consent {
    fn ask(&self, ui: &App, req: &Request, answer: Answer);
    /// Answers the open question, if any, with `Err(why)` and closes it (access switched off, the app closing).
    fn cancel(&self, _ui: &App, _why: &'static str) {}
}

/// Refuses every consent request (the tests' stand-in for the dialog).
#[cfg(test)]
pub struct DenyAll;
#[cfg(test)]
impl Consent for DenyAll {
    fn ask(&self, ui: &App, _: &Request, answer: Answer) {
        answer(ui, Err(DENIED));
    }
}

/// Reply channel of one request. Dead once the pipe handler stopped waiting or the server is closing: a late
/// consent must then do nothing.
pub struct ReplyTx {
    tx: Sender<Reply>,
    gone: Arc<AtomicBool>,
    closing: Arc<AtomicBool>,
}

impl ReplyTx {
    fn dead(&self) -> bool {
        self.gone.load(SeqCst) || self.closing.load(SeqCst)
    }
    fn send(self, r: Reply) {
        let _ = self.tx.send(r);
    }
}

type Lister = fn(&Path, u32) -> Vec<RecInfo>;
type Prober = fn(&Path, &str) -> Result<serde_json::Value, String>;

/// UI-thread side of agent access.
struct Disp {
    ctx: Ctx,
    consent: Box<dyn Consent>,
    /// Set while an agent export/transcribe job runs (Task 10).
    agent_job: Arc<AtomicBool>,
    list: Lister,
    info: Prober,
}

thread_local! {
    static DISP: RefCell<Option<Rc<Disp>>> = const { RefCell::new(None) };
}

fn install(d: Disp) {
    DISP.with(|x| *x.borrow_mut() = Some(Rc::new(d)));
}

/// Live state for `decide`; every field comes from the flag that really guards that action.
fn gui_state(ui: &App, d: &Disp) -> GuiState {
    let (editor_dirty, editor_name, editor_clips) = editor::with_session(|s| {
        (s.is_dirty(), s.selected_path().file_name().map(|n| n.to_string_lossy().into_owned()), s.clip_list().into_iter().map(|(n, _)| n).collect())
    })
    .unwrap_or((false, None, Vec::new()));
    GuiState {
        recording: ui.get_recording(),
        busy: ui.get_busy() || d.ctx.is_busy(),
        exporting: ui.get_exporting(),
        agent_job: d.agent_job.load(SeqCst),
        current_origin: d.ctx.origin(),
        can_stop_user: read_settings(ui).mcp_can_stop_user_recordings,
        // the name the recorder generated in the Videos folder: already the canonical bare name
        active_name: d.ctx.session().map(|(_, n)| n),
        editor_dirty,
        editor_name,
        editor_clips,
    }
}

/// UI thread: decide and act in one step. After consent the state is read and decided again, so a change while
/// the dialog was open (a user recording started, the editor became dirty) refuses instead of acting.
fn dispatch(ui: &App, req: Request, rt: ReplyTx) {
    let Some(d) = DISP.with(|x| x.borrow().clone()) else { return rt.send(Err(NOT_RUNNING.into())) };
    if rt.dead() {
        return;
    }
    match decide(&req, &gui_state(ui, &d)) {
        Decision::Refuse(e) => rt.send(Err(e.into())),
        Decision::Run => act(ui, &d, req, rt),
        Decision::AskConsent => {
            let again = d.clone();
            let r = req.clone();
            d.consent.ask(
                ui,
                &req,
                Box::new(move |ui, answer| {
                    if rt.dead() {
                        return;
                    }
                    match answer.map(|()| decide(&r, &gui_state(ui, &again))) {
                        Err(e) | Ok(Decision::Refuse(e)) => rt.send(Err(e.into())),
                        Ok(Decision::AskConsent | Decision::Run) => act(ui, &again, r, rt),
                    }
                }),
            );
        }
    }
}

fn off_ui(rt: ReplyTx, f: impl FnOnce() -> Reply + Send + 'static) {
    // a failed spawn drops `rt`: the waiting handler sees the channel close
    let _ = std::thread::Builder::new().name("mcp-read".into()).spawn(move || rt.send(f()));
}

fn act(ui: &App, d: &Disp, req: Request, rt: ReplyTx) {
    let dir = || effective_dir(read_settings(ui).output_dir);
    match req {
        Request::Status => {
            let s = d.ctx.session();
            let engine = serde_json::to_value(read_settings(ui).engine).ok().and_then(|v| v.as_str().map(String::from));
            rt.send(Ok(Response::Status(Status {
                gui_running: true,
                recording: ui.get_recording(),
                elapsed_s: s.as_ref().map_or(0, |s| s.0),
                engine: engine.unwrap_or_default(),
                output_name: s.map(|s| s.1),
                started_by_agent: d.ctx.origin() == Some(Origin::Agent),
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
            match record::start_from(ui, &d.ctx, Origin::Agent, audio.map(Into::into), max_seconds) {
                Ok(()) => d.ctx.set_reply(Box::new(move |r| rt.send(r))),
                Err(e) => rt.send(Err(e)),
            }
        }
        // Not recording: `stop_from` answers NOT_RECORDING and touches nothing.
        Request::StopRecording => match record::stop_from(ui, &d.ctx) {
            Ok(()) => d.ctx.set_reply(Box::new(move |r| rt.send(r))),
            Err(e) => rt.send(Err(e)),
        },
        Request::OpenInEditor { .. }
        | Request::ExportVideo(_)
        | Request::TranscribeToSrt { .. }
        | Request::JobStatus { .. }
        | Request::DeleteRecording { .. } => rt.send(Err(NOT_YET.into())),
    }
}

/// Pipe thread: post to the UI thread and wait, polling `closing` so shutdown never waits on the UI thread.
fn ask_ui(weak: &slint::Weak<App>, closing: &Arc<AtomicBool>, req: Request) -> Reply {
    struct Gone(Arc<AtomicBool>);
    impl Drop for Gone {
        fn drop(&mut self) {
            self.0.store(true, SeqCst);
        }
    }
    let (tx, rx) = channel();
    let gone = Gone(Arc::new(AtomicBool::new(false)));
    let rt = ReplyTx { tx, gone: gone.0.clone(), closing: closing.clone() };
    if weak.upgrade_in_event_loop(move |ui| dispatch(&ui, req, rt)).is_err() {
        return Err(NOT_RUNNING.into());
    }
    let end = Instant::now() + WAIT;
    loop {
        if closing.load(SeqCst) {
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

/// One limiter for every connection and every server start: rate check, then the UI step, then the log line.
fn handler(weak: slint::Weak<App>, rate: Arc<Mutex<RateLimit>>, log: Arc<ActivityLog>, gen: Arc<AtomicU64>, closing: Arc<AtomicBool>) -> pipe::Handler {
    let weak = Mutex::new(weak);
    Arc::new(move |req: Request| {
        let reply = if is_mutating(&req) && !lock(&rate).allow(Instant::now()) {
            Err(RATE.into())
        } else {
            let w = lock(&weak).clone();
            ask_ui(&w, &closing, req.clone())
        };
        let g0 = gen.load(SeqCst);
        let _ = log.append(&entry(chrono::Local::now(), &req, &reply)); // best-effort
        let lines = log.lines();
        let gen = gen.clone();
        let _ = lock(&weak).upgrade_in_event_loop(move |ui| show_if_current(&ui, &gen, g0, lines));
        reply
    })
}

pub struct Mcp {
    weak: slint::Weak<App>,
    pipe: Result<String, String>,
    token_file: PathBuf,
    new_token: fn() -> Result<String, String>,
    token: Arc<Mutex<String>>,
    rate: Arc<Mutex<RateLimit>>,
    log: Arc<ActivityLog>,
    /// Bumped by Clear: a refresh that read the log before it must not put the cleared lines back.
    gen: Arc<AtomicU64>,
    server: Option<(Server, Arc<AtomicBool>)>,
    /// The last stop timed out and left its thread holding the pipe name: "already" then means ours, not another window.
    detached: bool,
}

/// The newest `SHOWN_LINES` log lines, newest first, on the Agents page (UI thread; the lines are already sanitised).
fn show_activity(ui: &App, mut lines: Vec<String>) {
    lines.reverse();
    lines.truncate(SHOWN_LINES);
    ui.set_agent_activity(ModelRc::new(VecModel::from(lines.into_iter().map(SharedString::from).collect::<Vec<_>>())));
}

/// Shows `lines` unless a Clear happened since `g0` was read (UI thread).
fn show_if_current(ui: &App, gen: &AtomicU64, g0: u64, lines: Vec<String>) {
    if gen.load(SeqCst) == g0 {
        show_activity(ui, lines);
    }
}

/// The Claude Code command that registers `recorder-mcp.exe` in `exe_dir` for the user (not just this folder); it
/// holds no secret. Options come before the server name, the command after `--` (code.claude.com/docs/en/mcp).
pub fn copy_command_text(exe_dir: &Path) -> String {
    format!("claude mcp add --transport stdio --scope user recorder -- \"{}\"", exe_dir.join("recorder-mcp.exe").display())
}

fn copy_command_for_this_exe() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| format!("Cannot find this program: {e}"))?;
    Ok(copy_command_text(exe.parent().ok_or("Cannot find this program's folder")?))
}

type Copier = fn(&App, &str) -> Result<(), String>;

/// Wires agent access; the server runs only when the saved `mcp_enabled` is on. The window's callbacks share the
/// returned `Mcp` (the access switch starts and stops it); `main` shuts it down.
pub fn wire(ui: &App, ctx: &Ctx) -> Rc<RefCell<Mcp>> {
    let consent = DialogConsent::new(ui);
    consent.wire(ui);
    install(Disp { ctx: ctx.clone(), consent: Box::new(consent), agent_job: Default::default(), list: names::list, info: names::info });
    let log = ActivityLog::new(ActivityLog::default_path(), LOG_LINES);
    let mut m = Mcp::new(ui, pipe::pipe_name(), wire::token_path(), log, wire::new_token);
    m.set_enabled(ui, read_settings(ui).mcp_enabled);
    wire_page(ui, Rc::new(RefCell::new(m)), |ui, t| clipboard::set_text(dialogs::native_hwnd(ui), t))
}

/// The Agents page's callbacks. `copy` puts text on the clipboard.
fn wire_page(ui: &App, m: Rc<RefCell<Mcp>>, copy: Copier) -> Rc<RefCell<Mcp>> {
    ui.set_mcp_token_path(m.borrow().token_file.display().to_string().into());
    {
        // the file is read off the UI thread like every other refresh
        let (weak, log, gen) = (m.borrow().weak.clone(), m.borrow().log.clone(), m.borrow().gen.clone());
        let g0 = gen.load(SeqCst);
        let _ = std::thread::Builder::new().name("mcp-activity".into()).spawn(move || {
            let lines = log.lines();
            let _ = weak.upgrade_in_event_loop(move |ui| show_if_current(&ui, &gen, g0, lines));
        });
    }
    let mm = m.clone();
    ui.on_mcp_access_changed(move || {
        let Some(ui) = mm.borrow().weak.upgrade() else { return };
        mm.borrow_mut().set_enabled(&ui, ui.get_mcp_enabled());
    });
    let mm = m.clone();
    ui.on_regenerate_token(move || {
        let m = mm.borrow();
        let Some(ui) = m.weak.upgrade() else { return };
        match m.regenerate_token() {
            Ok(()) => set_status(&ui, "Agent access token regenerated"),
            Err(e) => m.set_state(&ui, &format!("Could not regenerate the token: {e}")),
        }
    });
    let mm = m.clone();
    ui.on_clear_activity(move || {
        let m = mm.borrow();
        let Some(ui) = m.weak.upgrade() else { return };
        m.gen.fetch_add(1, SeqCst); // before the file is emptied: refreshes read earlier are now stale
        match m.log.clear() {
            Ok(()) => show_activity(&ui, Vec::new()),
            Err(e) => set_status(&ui, format!("Could not clear the agent activity: {e}")),
        }
    });
    let mm = m.clone();
    ui.on_copy_mcp_command(move || {
        let Some(ui) = mm.borrow().weak.upgrade() else { return };
        match copy_command_for_this_exe().and_then(|t| copy(&ui, &t)) {
            Ok(()) => set_status(&ui, "Setup command copied"),
            Err(e) => set_status(&ui, e),
        }
    });
    m
}

impl Mcp {
    fn new(ui: &App, pipe: Result<String, String>, token_file: PathBuf, log: ActivityLog, new_token: fn() -> Result<String, String>) -> Self {
        let _ = std::fs::remove_file(token_file.with_extension("token.tmp")); // left by a crash mid-write
        Mcp {
            weak: ui.as_weak(),
            pipe,
            token_file,
            new_token,
            token: Default::default(),
            rate: Default::default(),
            log: Arc::new(log),
            gen: Default::default(),
            server: None,
            detached: false,
        }
    }

    /// Why access does not work, on the Agents page (empty: fine).
    fn set_state(&self, ui: &App, s: &str) {
        ui.set_mcp_state(s.into());
    }

    /// UI thread. On: serve and write the token file; off: stop and remove it, deny an open question and forget
    /// an earlier failure. No restart needed.
    pub fn set_enabled(&mut self, ui: &App, on: bool) {
        match (on, self.server.is_some()) {
            (true, false) => self.start(ui),
            (false, _) => {
                self.stop();
                self.set_state(ui, "");
            }
            _ => {}
        }
    }

    fn start(&mut self, ui: &App) {
        self.set_state(ui, "");
        let token = match (self.new_token)() {
            Ok(t) => t,
            Err(e) => return self.set_state(ui, &format!("Agent access is off: {e}")),
        };
        let name = match &self.pipe {
            Ok(n) => n.clone(),
            Err(e) => return self.set_state(ui, &format!("Agent access is off: {e}")),
        };
        *lock(&self.token) = token.clone();
        let closing = Arc::new(AtomicBool::new(false));
        let h = handler(self.weak.clone(), self.rate.clone(), self.log.clone(), self.gen.clone(), closing.clone());
        match pipe::serve_with(&name, self.token.clone(), h, Config::default(), closing.clone()) {
            // the token file only after the pipe is ours: a second window must not overwrite the first's token
            Ok(s) => match wire::write_token(&self.token_file, &token) {
                Ok(()) => {
                    self.detached = false;
                    self.server = Some((s, closing));
                }
                Err(e) => {
                    closing.store(true, SeqCst);
                    let _ = s.stop();
                    self.set_state(ui, &format!("Agent access is off: {e}"));
                }
            },
            Err(e) if e.contains("already") => self.set_state(ui, if self.detached { STILL_STOPPING } else { ANOTHER }),
            Err(e) => self.set_state(ui, &format!("Agent access is off: {e}")),
        }
    }

    /// Pending requests are answered `NOT_RUNNING` and late consents become no-ops (`closing`) before the
    /// server is joined; waiting handlers notice within `TICK`, so this never waits on the UI thread. An open
    /// consent question is closed (denied) on the way, also when no server runs any more.
    fn stop(&mut self) {
        if let Some((_, closing)) = &self.server {
            closing.store(true, SeqCst);
        }
        self.deny_open_question();
        if let Some((s, _)) = self.server.take() {
            self.detached = s.stop().is_err();
            let _ = std::fs::remove_file(&self.token_file);
        }
    }

    fn deny_open_question(&self) {
        let (Some(ui), Some(d)) = (self.weak.upgrade(), DISP.with(|x| x.borrow().clone())) else { return };
        d.consent.cancel(&ui, DENIED);
    }

    /// App exit (and tests): stops serving and denies an open question. Safe to call twice.
    pub fn shutdown(&mut self) {
        self.stop();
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
    use super::super::record::fake::{self, pump_until, Counts, TempDir};
    use super::super::test_support::pump_lock;
    use slint::Model;
    use super::*;
    use recorder::control::policy::EDITOR_DIRTY;
    use recorder::control::{AudioArg, BUSY, NOT_AGENTS};
    use std::sync::atomic::AtomicUsize;
    use std::thread::ThreadId;

    static N: AtomicUsize = AtomicUsize::new(0);

    fn pipe_name() -> String {
        format!(r"\\.\pipe\recorder-rs-test-ui-mcp-{}-{}", std::process::id(), N.fetch_add(1, SeqCst))
    }

    type Held = Rc<RefCell<Vec<(Request, Answer)>>>;
    struct Hold(Held);
    impl Consent for Hold {
        fn ask(&self, _: &App, req: &Request, answer: Answer) {
            self.0.borrow_mut().push((req.clone(), answer));
        }
    }
    struct Allow;
    impl Consent for Allow {
        fn ask(&self, ui: &App, _: &Request, answer: Answer) {
            answer(ui, Ok(()));
        }
    }

    struct H {
        ui: App,
        ctx: Ctx,
        counts: Counts,
        dir: TempDir,
        agent_job: Arc<AtomicBool>,
    }

    fn harness_with(consent: Box<dyn Consent>, list: Lister, info: Prober) -> H {
        let (ui, ctx, counts) = fake::app();
        let _timers = record::wire(&ui, &ctx); // REC button path; the timers never fire offscreen
        let agent_job = Arc::new(AtomicBool::new(false));
        install(Disp { ctx: ctx.clone(), consent, agent_job: agent_job.clone(), list, info });
        H { ui, ctx, counts, dir: TempDir::new("mcp-ui"), agent_job }
    }
    fn harness(consent: Box<dyn Consent>) -> H {
        harness_with(consent, names::list, names::info)
    }

    impl H {
        fn mcp(&self, pipe: &str) -> Mcp {
            self.mcp_with(pipe, wire::new_token)
        }
        fn mcp_with(&self, pipe: &str, tok: fn() -> Result<String, String>) -> Mcp {
            Mcp::new(&self.ui, Ok(pipe.into()), self.token_file(), ActivityLog::new(self.dir.0.join("act.log"), 500), tok)
        }
        fn token_file(&self) -> PathBuf {
            self.dir.0.join("mcp.token")
        }
        fn log_lines(&self) -> Vec<String> {
            ActivityLog::new(self.dir.0.join("act.log"), 500).lines()
        }
        /// A real client call on another thread while this (UI) thread pumps.
        fn call(&self, pipe: &str, req: Request) -> Reply {
            let tok = wire::read_token(&self.token_file()).unwrap_or_else(|_| "0".repeat(64));
            let pipe = pipe.to_string();
            let t = std::thread::spawn(move || pipe::call(&pipe, &tok, &req, Duration::from_secs(10)));
            pump_until(|| t.is_finished());
            t.join().unwrap().unwrap_or_else(Err)
        }
    }

    fn reply_tx() -> (ReplyTx, std::sync::mpsc::Receiver<Reply>) {
        let (tx, rx) = channel();
        (ReplyTx { tx, gone: Default::default(), closing: Default::default() }, rx)
    }
    /// `dispatch` as the pipe thread would post it.
    fn direct(ui: &App, req: Request) -> Reply {
        let (rt, rx) = reply_tx();
        dispatch(ui, req, rt);
        let mut out = None;
        pump_until(|| {
            out = rx.try_recv().ok();
            out.is_some()
        });
        out.unwrap()
    }
    fn start() -> Request {
        Request::StartRecording { audio: Some(AudioArg::None), max_seconds: None }
    }
    fn user_records(h: &H) {
        h.ui.invoke_toggle_record();
        pump_until(|| h.ui.get_recording());
    }
    fn wait_idle(h: &H) {
        pump_until(|| !h.ui.get_busy());
    }

    #[test]
    fn dispatch_status_reads_ui() {
        let _g = pump_lock();
        let h = harness(Box::new(DenyAll));
        h.ui.set_recording(true);
        match direct(&h.ui, Request::Status) {
            Ok(Response::Status(s)) => assert!(s.gui_running && s.recording && !s.started_by_agent, "{s:?}"),
            r => panic!("{r:?}"),
        }
    }

    // R2: REC/F12 records as the user; an agent cannot stop it unless the user allowed that.
    #[test]
    fn rec_button_recording_is_user_origin_and_agent_cannot_stop_it() {
        let _g = pump_lock();
        let h = harness(Box::new(DenyAll));
        user_records(&h);
        assert_eq!(h.ctx.origin(), Some(Origin::User));
        assert_eq!(direct(&h.ui, Request::StopRecording), Err(NOT_AGENTS.into()));
        assert_eq!(h.counts.stops(), 0);
        assert!(h.ui.get_recording());
        h.ui.set_mcp_can_stop_user(true);
        assert!(matches!(direct(&h.ui, Request::StopRecording), Ok(Response::Stopped { .. })));
        assert_eq!((h.counts.stops(), h.ctx.origin()), (1, None));
    }

    // R2: agent start is Agent origin and stoppable by the agent; takeover by the user switches origins.
    #[test]
    fn agent_recording_is_agent_origin_and_takeovers_follow_who_started() {
        let _g = pump_lock();
        let h = harness(Box::new(Allow));
        let Ok(Response::Started { name }) = direct(&h.ui, start()) else { panic!("start") };
        assert!(name.ends_with(".mp4"));
        assert_eq!(h.ctx.origin(), Some(Origin::Agent));
        match direct(&h.ui, Request::Status) {
            Ok(Response::Status(s)) => assert!(s.started_by_agent && s.output_name.as_deref() == Some(name.as_str())),
            r => panic!("{r:?}"),
        }
        assert_eq!(direct(&h.ui, Request::StopRecording), Ok(Response::Stopped { name }));
        assert_eq!(h.ctx.origin(), None);
        // the user records next: the agent's earlier start gives it no right to stop this one
        user_records(&h);
        assert_eq!(h.ctx.origin(), Some(Origin::User));
        assert_eq!(direct(&h.ui, Request::StopRecording), Err(NOT_AGENTS.into()));
        // the user stops an agent recording with REC: origin cleared, the next agent start is Agent again
        h.ui.invoke_toggle_record();
        wait_idle(&h);
        assert!(!h.ui.get_recording());
        assert!(matches!(direct(&h.ui, start()), Ok(Response::Started { .. })));
        h.ui.invoke_toggle_record();
        wait_idle(&h);
        assert_eq!(h.ctx.origin(), None);
        assert_eq!((h.counts.starts(), h.counts.stops()), (3, 3));
    }

    // R1: state changes while the consent is open: decided again, refused, nothing started.
    #[test]
    fn state_change_during_consent_is_decided_again() {
        let _g = pump_lock();
        let held: Held = Default::default();
        let h = harness(Box::new(Hold(held.clone())));
        let (rt, rx) = reply_tx();
        dispatch(&h.ui, start(), rt);
        assert_eq!(held.borrow().len(), 1);
        user_records(&h); // the user presses REC while the dialog is up
        let (_, answer) = held.borrow_mut().pop().unwrap();
        answer(&h.ui, Ok(()));
        assert_eq!(rx.try_recv(), Ok(Err(BUSY.into())));
        assert_eq!(h.counts.starts(), 1, "only the user's recording");

        // a flip only `decide` catches (act would answer NOT_YET): the editor's file becomes dirty
        h.ui.invoke_toggle_record();
        wait_idle(&h);
        let ui2 = super::super::editor::tests::app_with_session(); // session "a.mp4", clean
        let (rt, rx) = reply_tx();
        dispatch(&ui2, Request::DeleteRecording { name: "a.mp4".into(), confirm: true }, rt);
        editor::with_session(|s| s.adjust.exposure = 40);
        let (_, answer) = held.borrow_mut().pop().unwrap();
        answer(&ui2, Ok(()));
        assert_eq!(rx.try_recv(), Ok(Err(EDITOR_DIRTY.into())));
        super::super::editor::tests::close_session();
    }

    // R3: one limiter for all connections, checked before decide, kept across a server restart.
    #[test]
    fn rate_limit_is_shared_by_connections_and_restarts() {
        let _g = pump_lock();
        let h = harness(Box::new(DenyAll));
        let p = pipe_name();
        let mut m = h.mcp(&p);
        m.set_enabled(&h.ui, true);
        assert_eq!(h.call(&p, Request::StopRecording), Err(record::NOT_RECORDING.into()), "refused by the UI, still counted");
        assert_eq!(h.call(&p, Request::StopRecording), Err(RATE.into()), "second connection");
        assert!(matches!(h.call(&p, Request::Status), Ok(Response::Status(_))), "read-only is not limited");
        m.set_enabled(&h.ui, false);
        m.set_enabled(&h.ui, true);
        assert_eq!(h.call(&p, start()), Err(RATE.into()), "a restart does not reset the limiter");
        assert_eq!(h.counts.starts(), 0);
        let lines = h.log_lines();
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert!(lines[1].contains("error: Too many requests"), "{lines:?}");
        m.shutdown();
    }

    // R4: every GuiState field follows its live flag.
    #[test]
    fn gui_state_reads_every_live_flag() {
        let _g = pump_lock();
        let ui = super::super::editor::tests::app_with_session();
        let dir = TempDir::new("mcp-r4");
        ui.set_out_dir(dir.0.to_string_lossy().as_ref().into());
        ui.set_after_record_index(2);
        let (ctx, _c) = fake::ctx();
        let agent_job = Arc::new(AtomicBool::new(false));
        let d = Disp { ctx: ctx.clone(), consent: Box::new(DenyAll), agent_job: agent_job.clone(), list: names::list, info: names::info };
        // no `..`: a new GuiState field fails to compile here until it gets a row below
        let GuiState { recording, busy, exporting, agent_job: job, current_origin, can_stop_user, active_name, editor_dirty, editor_name, editor_clips } =
            gui_state(&ui, &d);
        assert!(!recording && !busy && !exporting && !job && current_origin.is_none() && !can_stop_user && active_name.is_none() && !editor_dirty);
        assert_eq!((editor_name.as_deref(), editor_clips.as_slice()), (Some("a.mp4"), &["a.mp4".to_string()][..]));
        let check = |what: &str, set: &dyn Fn(), get: &dyn Fn(&GuiState) -> bool| {
            set();
            assert!(get(&gui_state(&ui, &d)), "{what} not read from live state");
        };
        check("recording", &|| ui.set_recording(true), &|s| s.recording);
        ui.set_recording(false);
        check("busy (ui)", &|| ui.set_busy(true), &|s| s.busy);
        ui.set_busy(false);
        check("exporting", &|| ui.set_exporting(true), &|s| s.exporting);
        ui.set_exporting(false);
        check("agent_job", &|| agent_job.store(true, SeqCst), &|s| s.agent_job);
        check("can_stop_user", &|| ui.set_mcp_can_stop_user(true), &|s| s.can_stop_user);
        check("editor_dirty", &|| _ = editor::with_session(|s| s.adjust.exposure = 40), &|s| s.editor_dirty);
        // a real start: busy (ctx) while the worker runs, then origin and active name
        record::start_from(&ui, &ctx, Origin::Agent, None, None).unwrap();
        ui.set_busy(false); // only the Ctx flag remains
        assert!(gui_state(&ui, &d).busy, "busy (ctx) not read");
        pump_until(|| ui.get_recording());
        let s = gui_state(&ui, &d);
        assert_eq!(s.current_origin, Some(Origin::Agent));
        assert!(s.active_name.as_deref().is_some_and(|n| n.ends_with(".mp4")), "{s:?}");
        super::super::editor::tests::close_session();
        let _ = record::stop_from(&ui, &ctx);
        pump_until(|| !ui.get_busy());
    }

    // R5: stop while idle is a harmless error; nothing starts, nothing is stopped.
    #[test]
    fn stop_while_idle_is_harmless() {
        let _g = pump_lock();
        let h = harness(Box::new(DenyAll));
        assert_eq!(direct(&h.ui, Request::StopRecording), Err(record::NOT_RECORDING.into()));
        assert_eq!((h.counts.starts(), h.counts.stops()), (0, 0));
        assert!(!h.ui.get_busy() && !h.ui.get_recording() && !h.ctx.is_busy());
    }

    static SEEN: Mutex<Vec<ThreadId>> = Mutex::new(Vec::new());
    fn spy_list(_: &Path, limit: u32) -> Vec<RecInfo> {
        SEEN.lock().unwrap().push(std::thread::current().id());
        vec![RecInfo { name: format!("{limit}.mp4"), size_bytes: 1, modified_unix: 0 }]
    }
    fn spy_info(_: &Path, name: &str) -> Result<serde_json::Value, String> {
        SEEN.lock().unwrap().push(std::thread::current().id());
        Ok(serde_json::json!({ "name": name }))
    }

    // R6: list and info run on a worker, never the UI thread.
    #[test]
    fn list_and_info_run_off_the_ui_thread() {
        let _g = pump_lock();
        let h = harness_with(Box::new(DenyAll), spy_list, spy_info);
        SEEN.lock().unwrap().clear();
        assert_eq!(
            direct(&h.ui, Request::ListRecordings { limit: None }),
            Ok(Response::Recordings(vec![RecInfo { name: "50.mp4".into(), size_bytes: 1, modified_unix: 0 }]))
        );
        assert!(matches!(direct(&h.ui, Request::GetRecordingInfo { name: "a.mp4".into() }), Ok(Response::Info(_))));
        let seen = SEEN.lock().unwrap().clone();
        assert_eq!(seen.len(), 2);
        assert!(seen.iter().all(|t| *t != std::thread::current().id()), "ran on the UI thread");
    }

    fn broken_rng() -> Result<String, String> {
        Err("rng failed".into())
    }

    // R7: no token, no server, no panic; a busy name writes no token file; a stale temp file is removed.
    #[test]
    fn token_failure_and_second_window_write_no_token_file() {
        let _g = pump_lock();
        let h = harness(Box::new(DenyAll));
        let tmp = h.token_file().with_extension("token.tmp");
        std::fs::write(&tmp, "x").unwrap();
        let p = pipe_name();
        let mut m = h.mcp_with(&p, broken_rng);
        assert!(!tmp.exists(), "stale mcp.token.tmp not removed");
        m.set_enabled(&h.ui, true);
        assert!(h.ui.get_mcp_state().contains("rng failed"), "{}", h.ui.get_mcp_state());
        assert!(!h.token_file().exists());
        assert_eq!(h.call(&p, Request::Status), Err(NOT_RUNNING.into()));

        let other = pipe::serve(&p, Default::default(), Arc::new(|_| Err("x".into()))).unwrap();
        let mut m = h.mcp(&p);
        m.set_enabled(&h.ui, true);
        assert_eq!(h.ui.get_mcp_state().as_str(), ANOTHER);
        assert!(!h.token_file().exists(), "token written although another window serves");
        other.stop().unwrap();
        m.shutdown();
    }

    // R8 + default off + runtime toggle.
    #[test]
    fn default_off_then_toggled_on_and_off_at_runtime() {
        let _g = pump_lock();
        let h = harness(Box::new(DenyAll));
        let p = pipe_name();
        let mut m = h.mcp(&p);
        m.set_enabled(&h.ui, false); // what `wire` does with the default settings
        assert_eq!(h.call(&p, Request::Status), Err(NOT_RUNNING.into()));
        assert!(!h.token_file().exists());
        m.set_enabled(&h.ui, true);
        assert!(h.token_file().exists());
        assert!(matches!(h.call(&p, Request::Status), Ok(Response::Status(s)) if s.gui_running));
        m.set_enabled(&h.ui, false);
        assert!(!h.token_file().exists());
        assert_eq!(h.call(&p, Request::Status), Err(NOT_RUNNING.into()));
    }

    #[test]
    fn shutdown_with_pending_consent_and_blocked_handler_is_fast_and_late_allow_does_nothing() {
        let _g = pump_lock();
        let held: Held = Default::default();
        let h = harness(Box::new(Hold(held.clone())));
        let p = pipe_name();
        let mut m = h.mcp(&p);
        m.set_enabled(&h.ui, true);
        let tok = wire::read_token(&h.token_file()).unwrap();
        let (p1, t1) = (p.clone(), tok.clone());
        let consent_call = std::thread::spawn(move || pipe::call(&p1, &t1, &start(), Duration::from_secs(10)));
        pump_until(|| !held.borrow().is_empty());
        // a second request whose closure is never run: its handler blocks on the UI thread
        let blocked = std::thread::spawn(move || pipe::call(&p, &tok, &Request::Status, Duration::from_secs(10)));
        std::thread::sleep(Duration::from_millis(300));
        let t = Instant::now();
        m.shutdown();
        assert!(t.elapsed() < Duration::from_secs(1), "shutdown took {:?}", t.elapsed());
        assert_eq!(consent_call.join().unwrap(), Ok(Err(NOT_RUNNING.into())));
        let b = blocked.join().unwrap();
        assert!(b == Ok(Err(NOT_RUNNING.into())) || b.is_err(), "{b:?}");
        let (_, answer) = held.borrow_mut().pop().unwrap();
        answer(&h.ui, Ok(()));
        super::super::test_support::pump();
        assert_eq!(h.counts.starts(), 0, "late Allow started a recording");
    }

    // Review focus 4: the client is gone; a late Allow must not start a recording for nobody.
    #[test]
    fn reply_to_gone_client_is_dropped_and_allow_does_nothing() {
        let _g = pump_lock();
        let held: Held = Default::default();
        let h = harness(Box::new(Hold(held.clone())));
        let (rt, rx) = reply_tx();
        let gone = rt.gone.clone();
        dispatch(&h.ui, start(), rt);
        drop(rx);
        gone.store(true, SeqCst); // what the handler's guard does when it stops waiting
        let (_, answer) = held.borrow_mut().pop().unwrap();
        answer(&h.ui, Ok(()));
        assert_eq!(h.counts.starts(), 0);
        assert!(!h.ui.get_busy());
    }

    // The handler stopped waiting before the UI ran the request: a Run decision must not act.
    #[test]
    fn request_reaching_the_ui_after_the_client_left_does_nothing() {
        let _g = pump_lock();
        let h = harness(Box::new(Allow));
        assert!(matches!(direct(&h.ui, start()), Ok(Response::Started { .. })));
        let (rt, _rx) = reply_tx();
        rt.gone.store(true, SeqCst);
        dispatch(&h.ui, Request::StopRecording, rt);
        super::super::test_support::pump();
        assert!(h.ui.get_recording() && !h.ui.get_busy());
        assert_eq!(h.counts.stops(), 0);
        h.ui.invoke_toggle_record();
        wait_idle(&h);
    }

    #[test]
    fn deny_stub_refuses_start_and_delete_and_later_ops_are_not_yet() {
        let _g = pump_lock();
        let h = harness(Box::new(DenyAll));
        assert_eq!(direct(&h.ui, start()), Err(DENIED.into()));
        assert_eq!(direct(&h.ui, Request::DeleteRecording { name: "x.mp4".into(), confirm: true }), Err(DENIED.into()));
        assert_eq!(h.counts.starts(), 0);
        let h2 = harness(Box::new(Allow));
        assert_eq!(direct(&h2.ui, Request::DeleteRecording { name: "x.mp4".into(), confirm: true }), Err(NOT_YET.into()));
        assert_eq!(direct(&h2.ui, Request::JobStatus { id: 1 }), Err(NOT_YET.into()));
        h2.agent_job.store(true, SeqCst);
        let ex = Request::TranscribeToSrt { name: "x.mp4".into(), language: "en".into() };
        assert_eq!(direct(&h2.ui, ex), Err(recorder::control::JOB_BUSY.into()), "policy still gates");
    }

    #[test]
    fn dispatch_refusal_is_logged() {
        let _g = pump_lock();
        let h = harness(Box::new(DenyAll));
        user_records(&h);
        let p = pipe_name();
        let mut m = h.mcp(&p);
        m.set_enabled(&h.ui, true);
        assert_eq!(h.call(&p, Request::StopRecording), Err(NOT_AGENTS.into()));
        let lines = h.log_lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("stop_recording") && lines[0].contains("error: Only recordings started by an agent"), "{lines:?}");
        m.shutdown();
    }

    #[test]
    fn restart_while_the_old_server_is_detached_is_not_another_window() {
        let _g = pump_lock();
        let h = harness(Box::new(DenyAll));
        let p = pipe_name();
        let old = pipe::serve(&p, Default::default(), Arc::new(|_| Err("x".into()))).unwrap(); // the detached thread
        let mut m = h.mcp(&p);
        m.detached = true;
        m.set_enabled(&h.ui, true);
        assert_eq!(h.ui.get_mcp_state().as_str(), STILL_STOPPING);
        old.stop().unwrap();
        m.set_enabled(&h.ui, true);
        assert!(m.server.is_some() && !m.detached);
        m.shutdown();
    }

    #[test]
    fn regenerate_token_swaps_file_and_memory() {
        let _g = pump_lock();
        let h = harness(Box::new(DenyAll));
        let p = pipe_name();
        let mut m = h.mcp(&p);
        m.set_enabled(&h.ui, true);
        let old = wire::read_token(&h.token_file()).unwrap();
        m.regenerate_token().unwrap();
        let new = wire::read_token(&h.token_file()).unwrap();
        assert_ne!(old, new);
        assert_eq!(*lock(&m.token), new);
        assert!(matches!(h.call(&p, Request::Status), Ok(Response::Status(_))));
        m.shutdown();
    }

    /// The real consent dialog behind the dispatcher.
    fn dialog_harness() -> (H, DialogConsent) {
        let (ui, ctx, counts) = fake::app();
        let _timers = record::wire(&ui, &ctx);
        let dialog = DialogConsent::new(&ui);
        dialog.wire(&ui);
        let agent_job = Arc::new(AtomicBool::new(false));
        install(Disp { ctx: ctx.clone(), consent: Box::new(dialog.clone()), agent_job: agent_job.clone(), list: names::list, info: names::info });
        (H { ui, ctx, counts, dir: TempDir::new("mcp-ui"), agent_job }, dialog)
    }

    #[test]
    fn dialog_allow_starts_and_deny_starts_nothing() {
        let _g = pump_lock();
        let (h, _d) = dialog_harness();
        let (rt, rx) = reply_tx();
        dispatch(&h.ui, start(), rt);
        assert!(h.ui.get_consent_open());
        assert_eq!(h.ui.get_consent_title(), "An agent wants to start recording");
        h.ui.invoke_consent_answered(false);
        assert_eq!(rx.try_recv(), Ok(Err(DENIED.into())));
        assert_eq!((h.counts.starts(), h.ui.get_consent_open()), (0, false));

        let (rt, rx) = reply_tx();
        dispatch(&h.ui, start(), rt);
        h.ui.invoke_consent_answered(true);
        let mut out = None;
        pump_until(|| {
            out = rx.try_recv().ok();
            out.is_some()
        });
        assert!(matches!(out, Some(Ok(Response::Started { .. }))), "{out:?}");
        assert_eq!(h.counts.starts(), 1);
        h.ui.invoke_toggle_record();
        wait_idle(&h);
    }

    #[test]
    fn consent_times_out_as_deny() {
        let _g = pump_lock();
        let (h, d) = dialog_harness();
        let (rt, rx) = reply_tx();
        dispatch(&h.ui, start(), rt);
        d.tick(&h.ui, Instant::now() + Duration::from_secs(59));
        assert!(rx.try_recv().is_err() && h.ui.get_consent_open(), "answered before the 60 s");
        d.tick(&h.ui, Instant::now() + Duration::from_secs(61));
        assert_eq!(rx.try_recv(), Ok(Err(TIMED_OUT.into())));
        assert_eq!((h.counts.starts(), h.ui.get_consent_open()), (0, false));
    }

    #[test]
    fn pending_consent_is_denied_on_shutdown() {
        let _g = pump_lock();
        let (h, d) = dialog_harness();
        let p = pipe_name();
        let mut m = h.mcp(&p);
        let (rt, rx) = reply_tx();
        dispatch(&h.ui, start(), rt);
        assert!(d.is_open());
        m.shutdown();
        assert_eq!(rx.try_recv(), Ok(Err(DENIED.into())), "denied, once");
        assert_eq!((h.counts.starts(), h.ui.get_consent_open(), d.is_open()), (0, false, false));
        m.shutdown();
        assert!(rx.try_recv().is_err(), "a second shutdown answered again");
    }

    #[test]
    fn toggling_access_starts_and_stops_the_server_and_off_mid_consent_denies() {
        let _g = pump_lock();
        let (h, d) = dialog_harness();
        let p = pipe_name();
        let m = wire_page(&h.ui, Rc::new(RefCell::new(h.mcp(&p))), no_copy);
        assert_eq!(h.call(&p, Request::Status), Err(NOT_RUNNING.into()), "default off: nothing serves");
        h.ui.set_mcp_enabled(true);
        h.ui.invoke_mcp_access_changed();
        assert!(h.token_file().exists());
        assert!(matches!(h.call(&p, Request::Status), Ok(Response::Status(s)) if s.gui_running));

        let (rt, rx) = reply_tx();
        dispatch(&h.ui, start(), rt);
        assert!(d.is_open());
        h.ui.set_mcp_enabled(false);
        h.ui.invoke_mcp_access_changed();
        assert_eq!(rx.try_recv(), Ok(Err(DENIED.into())));
        assert!(!h.token_file().exists() && !h.ui.get_consent_open());
        assert_eq!(h.call(&p, Request::Status), Err(NOT_RUNNING.into()));
        assert_eq!(h.counts.starts(), 0);
        m.borrow_mut().shutdown();
    }

    #[test]
    fn switching_off_forgets_a_failure_shown_on_the_page() {
        let _g = pump_lock();
        let h = harness(Box::new(DenyAll));
        let p = pipe_name();
        let other = pipe::serve(&p, Default::default(), Arc::new(|_| Err("x".into()))).unwrap();
        let m = wire_page(&h.ui, Rc::new(RefCell::new(h.mcp(&p))), no_copy);
        h.ui.set_mcp_enabled(true);
        h.ui.invoke_mcp_access_changed();
        assert_eq!(h.ui.get_mcp_state().as_str(), ANOTHER);
        assert_eq!(h.ui.get_status().as_str(), "", "the failure belongs on the Agents page, not the status line");
        h.ui.set_mcp_enabled(false);
        h.ui.invoke_mcp_access_changed();
        assert_eq!(h.ui.get_mcp_state().as_str(), "");
        other.stop().unwrap();
        m.borrow_mut().shutdown();
    }

    fn lines_of(ui: &App) -> Vec<String> {
        let m = ui.get_agent_activity();
        (0..m.row_count()).filter_map(|i| m.row_data(i)).map(|s| s.to_string()).collect()
    }

    #[test]
    fn activity_list_is_newest_first_capped_and_clear_empties_it() {
        let _g = pump_lock();
        let h = harness(Box::new(DenyAll));
        let mcp = h.mcp(&pipe_name());
        for i in 0..60 {
            mcp.log.append(&format!("line {i}")).unwrap();
        }
        let m = wire_page(&h.ui, Rc::new(RefCell::new(mcp)), no_copy);
        pump_until(|| lines_of(&h.ui).len() == 50); // the first read is on a worker
        let shown = lines_of(&h.ui);
        assert_eq!((shown.len(), shown[0].as_str(), shown[49].as_str()), (50, "line 59", "line 10"));
        h.ui.invoke_clear_activity();
        assert!(lines_of(&h.ui).is_empty());
        assert!(h.log_lines().is_empty(), "the file itself is cleared");
        m.borrow_mut().shutdown();
    }

    #[test]
    fn a_refresh_that_read_the_log_before_a_clear_does_not_restore_the_lines() {
        let _g = pump_lock();
        let h = harness(Box::new(DenyAll));
        let mcp = h.mcp(&pipe_name());
        mcp.log.append("old line").unwrap();
        let (gen, stale) = (mcp.gen.clone(), mcp.gen.load(SeqCst));
        let m = wire_page(&h.ui, Rc::new(RefCell::new(mcp)), no_copy);
        pump_until(|| lines_of(&h.ui).len() == 1);
        h.ui.invoke_clear_activity();
        assert!(lines_of(&h.ui).is_empty());
        // a pipe thread read the log before the Clear and its closure only now reaches the UI thread
        show_if_current(&h.ui, &gen, stale, vec!["old line".into()]);
        assert!(lines_of(&h.ui).is_empty(), "a stale refresh restored the cleared lines");
        show_if_current(&h.ui, &gen, gen.load(SeqCst), vec!["new line".into()]);
        assert_eq!(lines_of(&h.ui), vec!["new line".to_string()], "a current refresh is shown");
        m.borrow_mut().shutdown();
    }

    #[test]
    fn a_request_refreshes_the_activity_list() {
        let _g = pump_lock();
        let h = harness(Box::new(DenyAll));
        let p = pipe_name();
        let m = wire_page(&h.ui, Rc::new(RefCell::new(h.mcp(&p))), no_copy);
        assert!(lines_of(&h.ui).is_empty());
        h.ui.set_mcp_enabled(true);
        h.ui.invoke_mcp_access_changed();
        assert!(matches!(h.call(&p, Request::Status), Ok(Response::Status(_))));
        super::super::test_support::pump();
        let shown = lines_of(&h.ui);
        assert_eq!(shown.len(), 1, "{shown:?}");
        assert!(shown[0].contains("status") && shown[0].ends_with("ok"), "{shown:?}");
        m.borrow_mut().shutdown();
    }

    static COPIED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    fn no_copy(_: &App, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn record_copy(_: &App, t: &str) -> Result<(), String> {
        COPIED.lock().unwrap().push(t.into());
        Ok(())
    }
    fn failing_copy(_: &App, _: &str) -> Result<(), String> {
        Err("clipboard is busy".into())
    }

    #[test]
    fn copy_command_text_is_the_claude_mcp_add_line() {
        assert_eq!(
            copy_command_text(Path::new(r"C:\Program Files\recorder")),
            r#"claude mcp add --transport stdio --scope user recorder -- "C:\Program Files\recorder\recorder-mcp.exe""#
        );
    }

    #[test]
    fn copy_button_copies_exactly_the_command_and_reports_failure() {
        let _g = pump_lock();
        let h = harness(Box::new(DenyAll));
        COPIED.lock().unwrap().clear();
        let m = wire_page(&h.ui, Rc::new(RefCell::new(h.mcp(&pipe_name()))), record_copy);
        h.ui.invoke_copy_mcp_command();
        let want = copy_command_text(std::env::current_exe().unwrap().parent().unwrap());
        assert_eq!(*COPIED.lock().unwrap(), vec![want]);
        assert_eq!(h.ui.get_status().as_str(), "Setup command copied");
        let m2 = wire_page(&h.ui, Rc::new(RefCell::new(h.mcp(&pipe_name()))), failing_copy);
        h.ui.invoke_copy_mcp_command();
        assert_eq!(h.ui.get_status().as_str(), "clipboard is busy");
        m.borrow_mut().shutdown();
        m2.borrow_mut().shutdown();
    }

    #[test]
    fn regenerate_button_swaps_the_token_only_while_access_is_on_and_shows_no_secret() {
        let _g = pump_lock();
        let h = harness(Box::new(DenyAll));
        let p = pipe_name();
        let m = wire_page(&h.ui, Rc::new(RefCell::new(h.mcp(&p))), no_copy);
        h.ui.invoke_regenerate_token();
        assert!(!h.token_file().exists(), "regenerating while off must not create a token file");
        h.ui.set_mcp_enabled(true);
        h.ui.invoke_mcp_access_changed();
        let old = wire::read_token(&h.token_file()).unwrap();
        h.ui.invoke_regenerate_token();
        let new = wire::read_token(&h.token_file()).unwrap();
        assert_ne!(old, new);
        assert!(matches!(h.call(&p, Request::Status), Ok(Response::Status(_))), "the server uses the new token");
        // no secret anywhere the page can show: only the file's path
        let shown = [h.ui.get_mcp_state().to_string(), h.ui.get_status().to_string(), h.ui.get_mcp_token_path().to_string(), lines_of(&h.ui).join("\n")];
        assert!(shown.iter().all(|s| !s.contains(&old) && !s.contains(&new)), "{shown:?}");
        assert_eq!(h.ui.get_mcp_token_path().as_str(), h.token_file().display().to_string());
        m.borrow_mut().shutdown();
    }
}
