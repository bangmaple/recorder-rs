//! `AppState` as the front end of the shared recording and screenshot workflow (`recorder::app`). Workers hand their
//! results back through a channel that `start_loops` drains on the UI thread.

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex},
    time::Duration,
};

use gpui::{App, Entity};
#[cfg(unix)]
use recorder::app::{cli::Cmd, local_ctl::Reply};
#[cfg(target_os = "linux")]
use recorder::platform::linux::tray::TrayAction;
use recorder::app::{
    hotkey::HotAction,
    record::{effective_after, tick, Ctx, Host, Job, Post},
    screenshot::{ShotHost, ShotJob, ShotPost, ShotSys},
    source::{window_alive, window_start_note, SourceSys},
};
use recorder::capture::{area::Monitor, screenshot as shot};
use recorder::engine::CaptureSource;
use recorder::i18n::tr;
use recorder::platform::caps::Capability;
use recorder::settings::{AfterRecord, AreaSel, Settings};
use recorder::transcript::Busy;

use crate::state::AppState;

/// What a worker thread hands back to the UI thread.
pub enum Msg {
    Record(Job),
    Shot(ShotJob),
    /// The player did not start; dropped when a newer status replaced the one of the request.
    PlayFailed(u64, String),
    /// A global shortcut or a tray menu entry.
    Hot(HotAction),
    /// What the shortcut portal bound, or why nothing is.
    ShortcutsText(String),
    /// A request on the command socket.
    #[cfg(unix)]
    Command(Cmd, Reply),
    #[cfg(target_os = "linux")]
    Tray(TrayAction),
}

/// The machine facts recording and screenshots ask for; tests put fakes here.
#[derive(Clone, Copy)]
pub struct Sys {
    pub shot: ShotSys,
    pub monitors: fn() -> Vec<Monitor>,
    pub clipboard: fn(&[u8]) -> Result<(), String>,
    pub play: fn(&Path) -> Result<(), usize>,
    /// The desktop's "which screen" dialog; blocks until the user answers.
    pub authorize: fn() -> Result<(), String>,
}

impl Sys {
    pub fn real() -> Sys {
        Sys {
            shot: ShotSys {
                grab: shot::capture_rect,
                settle: std::thread::sleep,
                portal: cfg!(target_os = "linux"),
            },
            monitors: recorder::capture::area::monitors,
            clipboard: |payload| recorder::platform::clipboard::set_image_payload(None, payload),
            play: recorder::app::shell_open::shell_open_worker,
            authorize: || {
                #[cfg(target_os = "linux")]
                return recorder::engine::portal_capture::authorize(recorder::engine::SourceKindSetting::Monitor);
                #[cfg(not(target_os = "linux"))]
                Ok(())
            },
        }
    }
}

/// The area selector and the window picker are not built yet: nothing saved in them counts.
struct NoPickers;

impl SourceSys for NoPickers {
    fn area(&self, _: &AreaSel) -> Option<(u64, [u32; 4])> {
        None
    }
    fn window(&self, _: Option<&str>) -> Option<u64> {
        None
    }
    fn device_ok(&self, _: &str) -> bool {
        false
    }
}

/// What holds a transcript back.
pub fn busy(s: &AppState) -> Busy {
    Busy {
        recording: s.recording || s.busy,
        export: s.ed.export.view.exporting || s.update_blocked.is_some(),
        agent_job: false,
    }
}

/// `AppState` seen through the shared traits for the length of one call.
pub struct UiHost<'a>(RefCell<&'a mut AppState>);

impl<'a> UiHost<'a> {
    pub fn new(state: &'a mut AppState) -> UiHost<'a> {
        UiHost(RefCell::new(state))
    }

    /// Reads the state between two calls of the workflow.
    pub fn read<R>(&self, f: impl FnOnce(&AppState) -> R) -> R {
        f(&self.0.borrow())
    }

    /// The camera button and the screenshot shortcuts.
    pub fn take_shot(&self, region: bool) {
        let (blocked, sys) = {
            let s = self.0.borrow();
            let why = s.reasons.get(Capability::RegionScreenshot);
            ((region && !why.is_empty()).then(|| why.to_owned()), s.sys.shot)
        };
        // Wayland has no region grab
        match blocked {
            Some(why) => self.set_status(why),
            None => recorder::app::screenshot::take(self, region, sys),
        }
    }
}

impl Host for UiHost<'_> {
    fn post(&self) -> Post {
        let jobs = Mutex::new(self.0.borrow().jobs.clone());
        Arc::new(move |job: Job| {
            jobs.lock()
                .unwrap_or_else(|e| e.into_inner())
                .send(Msg::Record(job))
                .is_ok()
        })
    }
    fn recording(&self) -> bool {
        self.0.borrow().recording
    }
    fn set_recording(&self, v: bool) {
        self.0.borrow_mut().recording = v;
    }
    fn busy(&self) -> bool {
        self.0.borrow().busy
    }
    fn set_busy(&self, v: bool) {
        self.0.borrow_mut().busy = v;
    }
    fn set_paused(&self, v: bool) {
        self.0.borrow_mut().paused = v;
    }
    fn record_mode(&self) -> i32 {
        self.0.borrow().controls.record_mode
    }
    fn set_meter(&self, levels: Option<(f32, f32)>) {
        self.0.borrow_mut().meter = levels;
    }
    fn set_elapsed(&self, s: String) {
        self.0.borrow_mut().elapsed = s.into();
    }
    fn set_file_size(&self, s: String) {
        self.0.borrow_mut().file_size = s.into();
    }
    fn set_recording_name(&self, s: String) {
        self.0.borrow_mut().recording_name = s.into();
    }
    fn set_encoder_line(&self, s: String) {
        self.0.borrow_mut().encoder_line = s;
    }
    fn set_status(&self, s: String) {
        self.0.borrow_mut().put_status(s);
    }
    fn settings(&self) -> Settings {
        self.0.borrow().settings()
    }
    fn persist(&self) -> Result<bool, String> {
        self.0.borrow_mut().persist()
    }
    fn commit_overlay_text(&self) {
        self.0.borrow_mut().apply_overlay_draft();
    }
    fn source_sys(&self) -> &'static (dyn SourceSys + Sync) {
        &NoPickers
    }
    fn start_note(&self) -> fn(&CaptureSource) -> Option<String> {
        window_start_note
    }
    fn target_alive(&self, src: &CaptureSource) -> bool {
        window_alive(src)
    }
    /// There is no updater in this app yet; whatever installs one sets `update_blocked`.
    fn start_blocked(&self) -> Option<&'static str> {
        self.0.borrow().update_blocked
    }
    fn open_games(&self) {
        self.set_status(tr("Choose what to record first").into_owned());
    }
    fn refresh_display(&self) {
        #[cfg(target_os = "linux")]
        self.0.borrow_mut().set_display(recorder::platform::primary_size());
    }
    fn enqueue_transcript(&self, p: PathBuf) {
        self.0.borrow_mut().transcriber.enqueue(p);
    }
    fn poll_transcript(&self) {
        let mut s = self.0.borrow_mut();
        let busy = busy(&s);
        for line in s.transcriber.poll(busy) {
            s.put_status(line);
        }
    }
    fn after_record(&self, action: AfterRecord, path: PathBuf, saved: String) {
        match effective_after(action, &path) {
            // opening it needs the context: `with_host` does that
            AfterRecord::Editor => return self.0.borrow_mut().edit_next = Some(path),
            AfterRecord::Nothing => return,
            AfterRecord::Play => {}
        }
        let (jobs, play, at) = {
            let s = self.0.borrow();
            (s.jobs.clone(), s.sys.play, s.status_gen.now())
        };
        std::thread::spawn(move || {
            if let Err(code) = play(&path) {
                let line = format!("{saved}; auto-play failed (ShellExecute code {code})");
                let _ = jobs.send(Msg::PlayFailed(at, line));
            }
        });
    }
}

impl ShotHost for UiHost<'_> {
    fn out_dir(&self) -> PathBuf {
        PathBuf::from(&self.0.borrow().controls.out_dir)
    }
    fn screenshot_copy(&self) -> bool {
        self.0.borrow().controls.screenshot_copy
    }
    fn monitors(&self) -> Vec<Monitor> {
        (self.0.borrow().sys.monitors)()
    }
    fn put_on_clipboard(&self, payload: &[u8]) -> Result<(), String> {
        (self.0.borrow().sys.clipboard)(payload)
    }
    fn shot_post(&self) -> ShotPost {
        let jobs = Mutex::new(self.0.borrow().jobs.clone());
        Arc::new(move |job: ShotJob| {
            jobs.lock()
                .unwrap_or_else(|e| e.into_inner())
                .send(Msg::Shot(job))
                .is_ok()
        })
    }
}

/// Runs `f` with the state as its host, then redraws.
pub fn with_host<R>(state: &Entity<AppState>, cx: &mut App, f: impl FnOnce(&UiHost, &Ctx) -> R) -> R {
    state.update(cx, |s, cx| {
        let ctx = s.rec.clone();
        let result = f(&UiHost::new(s), &ctx);
        if let Some(path) = s.edit_next.take() {
            s.open_editor(vec![path], cx);
        }
        cx.notify();
        result
    })
}

/// How long a worker's result may wait for the UI thread.
const DRAIN: Duration = Duration::from_millis(20);
const TICK: Duration = Duration::from_millis(500);

/// Delivers what the workers send and ticks the recording. Runs with or without a window.
pub fn start_loops(state: Entity<AppState>, cx: &mut App) {
    let Some(inbox) = state.update(cx, |s, _| s.inbox.take()) else {
        return;
    };
    let weak = state.downgrade();
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(DRAIN).await;
        let Some(state) = weak.upgrade() else { break };
        while let Ok(msg) = inbox.try_recv() {
            cx.update(|cx| deliver(&state, msg, cx));
        }
    })
    .detach();
    let weak = state.downgrade();
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(TICK).await;
        let Some(state) = weak.upgrade() else { break };
        cx.update(|cx| with_host(&state, cx, |h, c| tick(h, c)));
    })
    .detach();
}

fn deliver(state: &Entity<AppState>, msg: Msg, cx: &mut App) {
    #[cfg(target_os = "linux")]
    let msg = match msg {
        // showing the window and quitting need the app itself, not the borrowed state
        Msg::Tray(action) => return crate::tray::apply(state, action, cx),
        other => other,
    };
    with_host(state, cx, |h, c| match msg {
        Msg::Hot(action) => crate::shortcuts::run(h, c, action),
        Msg::ShortcutsText(text) => h.0.borrow_mut().shortcuts_text = text,
        #[cfg(unix)]
        Msg::Command(cmd, reply) => {
            let _ = reply.send(crate::local_ctl::on_ui_thread(h, c, cmd));
        }
        #[cfg(target_os = "linux")]
        Msg::Tray(_) => unreachable!("handled above"),
        Msg::Record(job) => job(h),
        Msg::Shot(job) => job(h),
        Msg::PlayFailed(at, line) => {
            let mut s = h.0.borrow_mut();
            if s.status_gen.now() == at {
                s.put_status(line);
            }
        }
    });
}

/// The channel the workers report through.
pub fn channel() -> (mpsc::Sender<Msg>, mpsc::Receiver<Msg>) {
    mpsc::channel()
}
