//! `AppState` as the front end of the shared recording and screenshot workflow (`recorder::app`). Workers hand their
//! results back through a channel that `start_loops` drains on the UI thread.

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex},
    time::Duration,
};

use gpui::{Window, App, Entity};
use recorder::app::cli::Cmd;
#[cfg(target_os = "linux")]
use recorder::platform::linux::tray::TrayAction;
use recorder::app::{
    agent::AgentJob,
    devices::DeviceEvent,
    games::GamesEvent,
    meeting::MeetingJob,
    area_select::{self, Picked, Purpose},
    hotkey::HotAction,
    indicator,
    overlay::webcam::{self, CamHost, Fail},
    session_hooks,
    record::{effective_after, start_from, tick, unattended_indicator, Ctx, FinishedRec, Host, Job, Origin, Post},
    screenshot::{ShotHost, ShotJob, ShotPost, ShotSys},
    source::{window_alive, window_start_note, SourceSys},
};
use recorder::capture::{area::Monitor, screenshot as shot, webcam::CAMERA_UNAVAILABLE, RectPx};
use recorder::engine::CaptureSource;
use recorder::i18n::{tr, trf};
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
    #[cfg_attr(windows, allow(dead_code))]
    Hot(HotAction),
    /// The area selector closed; with a context the recording it was opened for starts.
    Area(Picked, Option<Ctx>),
    /// A camera lookup or failure.
    Camera(webcam::Job),
    /// What the shortcut portal bound, or why nothing is.
    #[cfg_attr(windows, allow(dead_code))]
    ShortcutsText(String),
    /// The device dialog's workers.
    Devices(DeviceEvent),
    /// The windows the picker asked for.
    Windows(Vec<recorder::capture::windows::WinRow>),
    /// Work from meeting detection.
    Meeting(MeetingJob),
    /// The Games page's workers.
    Games(GamesEvent),
    /// Work from agent access.
    Agent(AgentJob),
    /// A request from a later process of this app.
    Command(Cmd, mpsc::Sender<Result<String, String>>),
    #[cfg(target_os = "linux")]
    Tray(TrayAction),
}

/// The machine facts recording and screenshots ask for; tests put fakes here.
#[derive(Clone, Copy)]
pub struct Sys {
    pub shot: ShotSys,
    pub monitors: fn() -> Vec<Monitor>,
    /// The primary display's pixel size.
    pub display: fn() -> Option<(u32, u32)>,
    pub clipboard: fn(&[u8]) -> Result<(), String>,
    pub play: fn(&Path) -> Result<(), usize>,
    /// The system notification (title, body).
    pub notify: fn(&str, &str),
    pub minimize: fn(&mut Window),
    /// Puts the file itself on the clipboard.
    pub copy_file: fn(&Path) -> Result<(), String>,
    pub copy_text: fn(&str) -> Result<(), String>,
    /// The desktop's "which screen" dialog; blocks until the user answers.
    #[cfg_attr(windows, allow(dead_code))]
    pub authorize: fn() -> Result<(), String>,
    /// The system's dialog picks the window (Wayland), not the app's window list.
    pub portal_window: fn() -> bool,
    /// Where the saved portal permissions are.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub state_dir: fn() -> Option<PathBuf>,
    /// Looks for a camera after a settings change that switched the webcam on.
    pub camera: fn(&dyn CamHost),
    /// The "Preview 10 s" button.
    pub preview: fn(&dyn CamHost),
}

impl Sys {
    pub fn real() -> Sys {
        Sys {
            shot: ShotSys {
                grab: shot::capture_rect,
                settle: std::thread::sleep,
                portal: cfg!(any(target_os = "linux", target_os = "macos")),
                desktop: recorder::app::screenshot::desktop,
            },
            monitors: recorder::capture::area::monitors,
            display: recorder::platform::primary_size,
            clipboard: |payload| recorder::platform::clipboard::set_image_payload(None, payload),
            play: recorder::app::shell_open::shell_open_worker,
            notify: recorder::platform::notify::notify,
            minimize: |window| window.minimize_window(),
            copy_file: |p| recorder::platform::clipboard::set_file(None, p),
            copy_text: |t| recorder::platform::clipboard::set_text(None, t),
            authorize: || {
                #[cfg(target_os = "linux")]
                return recorder::engine::portal_capture::authorize(recorder::engine::SourceKindSetting::Monitor);
                #[cfg(not(target_os = "linux"))]
                Ok(())
            },
            portal_window: || cfg!(target_os = "linux") && recorder::engine::video_input::wayland_session(),
            state_dir: recorder::platform::paths::state_dir,
            camera: webcam::on_settings,
            preview: webcam::preview,
        }
    }
}

/// The saved choices a recording can use. `area`: this system has the area selector, so a saved area counts.
struct Pickers {
    area: bool,
    portal: bool,
}

impl SourceSys for Pickers {
    fn area(&self, a: &AreaSel) -> Option<(u64, [u32; 4])> {
        let saved = self.area.then(|| area_select::saved_rect(a)).flatten();
        saved.map(|(h, mon, r)| (h, recorder::capture::area::crop_for(mon, r)))
    }
    fn window(&self, exe: Option<&str>) -> Option<u64> {
        crate::devices::chosen_window(exe?)
    }
    fn device_ok(&self, alt: &str) -> bool {
        recorder::engine::ffmpeg_args::dshow_input(alt, None).is_ok()
    }
    fn portal_window(&self) -> bool {
        self.portal
    }
}

/// Opens the area selector; its answer comes back as `Msg::Area`. With `record` the recording starts afterwards,
/// else the area is only saved (the Area tile and "Change area").
pub fn pick_area(state: &AppState, record: Option<Ctx>) {
    if !state.has_area() {
        return;
    }
    let jobs = state.jobs.clone();
    area_select::open(Purpose::Record, Box::new(move |sel| {
        let _ = jobs.send(Msg::Area(sel, record));
    }));
}

fn area_picked(h: &UiHost, picked: Picked, record: Option<Ctx>) {
    let Some((monitor, _, r)) = picked else { return };
    let size = area_select::monitors().iter().find(|m| m.name == monitor).map_or((0, 0), |m| (m.rect.w, m.rect.h));
    h.0.borrow_mut().set_area(AreaSel { monitor, x: r.x, y: r.y, w: r.w, h: r.h, mon_w: size.0, mon_h: size.1 });
    match record {
        // the start saves the settings; a refusal is already on the status line
        Some(c) => {
            let _ = start_from(h, &c, Origin::User, None, None, None);
        }
        None => {
            if let Err(e) = h.persist() {
                h.set_status(e);
            }
        }
    }
}

thread_local! {
    /// The webcam preview's expiry check, run from the drain loop until it returns true.
    static EXPIRE: RefCell<Option<Box<dyn Fn() -> bool>>> = const { RefCell::new(None) };
}

/// Drain turns between two expiry checks (about 250 ms).
const EXPIRE_EVERY: u32 = 13;

fn expire_preview() {
    // taken out: the check may start a new timer
    if let Some(expire) = EXPIRE.with(|e| e.borrow_mut().take()) {
        if !expire() {
            EXPIRE.with(|e| {
                e.borrow_mut().get_or_insert(expire);
            });
        }
    }
}

/// `UiHost` seen by the webcam preview and the camera lookup. Its own type: `CamHost` and `Host` share names.
pub struct Cam<'a, 'b>(pub &'a UiHost<'b>);

impl CamHost for Cam<'_, '_> {
    fn recording(&self) -> bool {
        self.0.recording()
    }
    fn settings(&self) -> Settings {
        Host::settings(self.0)
    }
    fn webcam_on(&self) -> bool {
        self.0.read(|s| s.controls.webcam)
    }
    fn set_status(&self, s: String) {
        Host::set_status(self.0, s);
    }
    fn found_camera(&self, alt: String) {
        self.0 .0.borrow_mut().found_camera(alt);
    }
    fn no_camera(&self, present: bool) {
        let mut s = self.0 .0.borrow_mut();
        s.controls.webcam = false;
        s.camera_present = present;
    }
    fn save(&self) {
        if let Err(e) = self.0.persist() {
            Host::set_status(self.0, e);
        }
    }
    fn fail(&self) -> Fail {
        let jobs = Mutex::new(self.0.read(|s| s.jobs.clone()));
        Arc::new(move |e: String| {
            let line = trf(CAMERA_UNAVAILABLE, &[&e]);
            let job: webcam::Job = Box::new(move |h| h.set_status(line));
            let _ = jobs.lock().unwrap_or_else(|e| e.into_inner()).send(Msg::Camera(job));
        })
    }
    fn post(&self) -> webcam::Post {
        let jobs = Mutex::new(self.0.read(|s| s.jobs.clone()));
        Arc::new(move |job: webcam::Job| {
            jobs.lock()
                .unwrap_or_else(|e| e.into_inner())
                .send(Msg::Camera(job))
                .is_ok()
        })
    }
    fn every_250ms(&self, expire: Box<dyn Fn() -> bool>) {
        EXPIRE.with(|e| *e.borrow_mut() = Some(expire));
    }
}

/// What holds a transcript back.
pub fn busy(s: &AppState) -> Busy {
    Busy {
        recording: s.recording || s.busy,
        export: s.ed.export.view.exporting || s.update_blocked.is_some(),
        agent_job: s.agent_job_running() || s.runner.busy(),
    }
}

/// `AppState` seen through the shared traits for the length of one call.
pub struct UiHost<'a>(pub(crate) RefCell<&'a mut AppState>);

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
        // no region grab of our own on Linux: the desktop asks, where the capability says so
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
        self.0.borrow_mut().encoder_line = recorder::i18n::tr_parts(&s);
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
        let s = self.0.borrow();
        match (s.has_area(), (s.sys.portal_window)()) {
            (true, true) => &Pickers { area: true, portal: true },
            (true, false) => &Pickers { area: true, portal: false },
            (false, true) => &Pickers { area: false, portal: true },
            (false, false) => &Pickers { area: false, portal: false },
        }
    }
    fn start_note(&self) -> fn(&CaptureSource) -> Option<String> {
        window_start_note
    }
    fn target_alive(&self, src: &CaptureSource) -> bool {
        window_alive(src)
    }
    /// The updater keeps `update_blocked` while it installs.
    fn start_blocked(&self) -> Option<&'static str> {
        self.0.borrow().update_blocked
    }
    fn open_device(&self) {
        self.0.borrow_mut().open_device();
    }
    fn open_picker(&self) {
        self.0.borrow_mut().open_picker();
    }
    fn open_area_selector(&self, ctx: &Ctx) {
        pick_area(&self.0.borrow(), Some(ctx.clone()));
    }
    fn strip_required(&self) -> bool {
        self.0.borrow().reasons.get(recorder::platform::caps::Capability::RecIndicator).is_empty()
    }
    fn session_locked(&self) -> bool {
        // tests must not depend on whether this desktop is locked right now
        !cfg!(test) && recorder::platform::session_locked()
    }
    fn indicator_shown(&self) -> bool {
        indicator::is_shown()
    }
    fn show_start_indicator(&self, origin: Origin, ctx: &Ctx) -> Result<(), String> {
        let (has_strip, stop, notify) = (self.strip_required(), crate::meetings::strip_stop(self.0.borrow().jobs.clone(), ctx), self.0.borrow().sys.notify);
        unattended_indicator(origin, ctx, has_strip, stop, notify)
    }
    fn hide_indicator(&self) {
        indicator::hide();
    }
    fn close_capture_warning(&self) {
        self.0.borrow_mut().meetings.warning = None;
    }
    fn tick_indicator(&self, secs: u64, paused: bool) {
        indicator::tick(secs, paused);
    }
    fn hook_started(&self, s: &Settings, origin: Origin) {
        {
            let mut state = self.0.borrow_mut();
            // only the user's own start from the panel; agents, meetings and games leave the window alone
            state.minimize_request = origin == Origin::User && state.simple_shown();
        }
        // Linux has no overlays, outline or camera bubble: nothing starts there
        if self.0.borrow().has_area() {
            session_hooks::started(s, origin, Cam(self).fail());
        }
    }
    fn hook_paused(&self) {
        session_hooks::paused();
    }
    fn hook_resumed(&self) {
        session_hooks::resumed(Cam(self).fail());
    }
    fn hook_stopped(&self) {
        session_hooks::stopped();
        let mut s = self.0.borrow_mut();
        s.minimize_request = false;
        // GNOME Wayland may refuse: the "Recording saved" notification is the way back there
        if std::mem::take(&mut s.minimized_for_record) {
            s.devices.activate = true;
        }
    }
    fn set_active_video(&self, p: Option<PathBuf>) {
        self.0.borrow_mut().videos.lib.active = p;
    }
    /// Listing needs the context: `with_host` does that.
    fn refresh_videos(&self, select: Option<PathBuf>) {
        self.0.borrow_mut().relist = Some(select);
    }
    fn open_games(&self) {
        if !self.0.borrow_mut().games_core().record_running() {
            self.set_status(tr(recorder::app::games::REC_FAILED).into_owned());
        }
    }
    fn cancel_art_sync(&self) {
        recorder::app::games::cancel_sync();
    }
    /// The controller needs the context: `with_host` does that.
    fn games_changed(&self, key: Option<recorder::games::GameKey>) {
        self.0.borrow_mut().games.recorded = Some(key);
    }
    fn refresh_display(&self) {
        self.0.borrow_mut().read_display();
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
        // never counting itself; a transcript in progress may be writing the very .srt a step would reuse
        let agent_job = s.agent_job_running() || s.transcriber.is_running();
        let events = s.runner.poll(Busy { agent_job, ..busy });
        s.workflow_events.extend(events);
    }
    fn finished(&self, f: FinishedRec) {
        self.0.borrow_mut().show_finished(f);
    }
    fn after_record(&self, action: AfterRecord, path: PathBuf, saved: String) {
        match effective_after(action, &path) {
            // opening it needs the context: `with_host` does that
            AfterRecord::Editor => return self.0.borrow_mut().edit_next = Some(vec![path]),
            AfterRecord::Nothing | AfterRecord::Guide => return,
            AfterRecord::Play => {}
        }
        let (jobs, play, at) = {
            let s = self.0.borrow();
            (s.jobs.clone(), s.sys.play, s.status_gen.now())
        };
        std::thread::spawn(move || {
            if let Err(code) = play(&path) {
                let line = if cfg!(windows) {
                    trf("{0}; auto-play failed (ShellExecute code {1})", &[&saved, &code])
                } else {
                    trf("{0}; auto-play failed: no app could open it", &[&saved])
                };
                let _ = jobs.send(Msg::PlayFailed(at, line));
            }
        });
    }
}

impl ShotHost for UiHost<'_> {
    fn chosen_window(&self, exe: &str) -> Option<u64> {
        crate::devices::chosen_window(exe)
    }
    fn out_dir(&self) -> PathBuf {
        PathBuf::from(&self.0.borrow().controls.out_dir)
    }
    fn screenshot_copy(&self) -> bool {
        self.0.borrow().controls.screenshot_copy
    }
    fn monitors(&self) -> Vec<Monitor> {
        (self.0.borrow().sys.monitors)()
    }
    fn saved_area(&self, a: &AreaSel) -> Option<RectPx> {
        let has_area = self.0.borrow().has_area();
        has_area.then(|| area_select::saved_rect(a)).flatten().map(|(_, _, r)| r)
    }
    fn select_region(&self, done: Box<dyn FnOnce(Option<RectPx>) + Send>) {
        if !self.0.borrow().has_area() {
            self.set_status(tr("Screenshot failed").into_owned());
            return done(None);
        }
        area_select::open(Purpose::Shot, Box::new(move |sel| {
            // monitor-relative to desktop pixels
            done(sel.and_then(|(name, _, r)| {
                let m = area_select::monitors().into_iter().find(|m| m.name == name)?;
                Some(RectPx { x: m.rect.x + r.x, y: m.rect.y + r.y, w: r.w, h: r.h })
            }))
        }));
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
    let result = state.update(cx, |s, cx| {
        let ctx = s.rec.clone();
        let result = f(&UiHost::new(s), &ctx);
        if let Some(paths) = s.edit_next.take() {
            s.open_editor(paths, cx);
        }
        if let Some(paths) = s.agent_open.take() {
            s.open_editor_allowed(paths, cx);
        }
        if std::mem::take(&mut s.patched) {
            s.changed(cx);
        }
        for (name, path, trash, done) in std::mem::take(&mut s.agents.trash) {
            s.trash(name, path, trash, done, cx);
        }
        // a question from an agent brings an open window forward; a closed one is not reopened
        if s.agents.consent.activate.take() {
            if let Some(texts) = s.agents.consent.texts.borrow().as_ref() {
                (s.sys.notify)(&texts.title, &texts.detail);
            }
            s.devices.activate = true;
        }
        if std::mem::take(&mut s.devices.activate) {
            if let Some(window) = s.window {
                cx.defer(move |cx| {
                    cx.activate(true);
                    let _ = window.update(cx, |_, window, _| window.activate_window());
                });
            }
        }
        if std::mem::take(&mut s.minimize_request) {
            if let Some(window) = s.window {
                s.minimized_for_record = true;
                let minimize = s.sys.minimize;
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, _| minimize(window));
                });
            }
        }
        if let Some(key) = s.games.recorded.take().filter(|_| s.games.core.is_some()) {
            s.games(cx, |g, env| g.recording_changed(env, key));
        }
        for event in std::mem::take(&mut s.workflow_events) {
            s.workflow_event(event, cx);
        }
        s.probe_finished(cx);
        if let Some(select) = s.relist.take() {
            s.list_videos(select, cx);
        }
        cx.notify();
        result
    });
    if state.update(cx, |s, _| std::mem::take(&mut s.show_requested)) {
        cx.activate(true);
        crate::lifecycle::show(state, cx);
    }
    result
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
    let mut turns = 0u32;
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(DRAIN).await;
        turns = turns.wrapping_add(1);
        if turns.is_multiple_of(EXPIRE_EVERY) {
            expire_preview();
        }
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
    let msg = match msg {
        Msg::Games(ev) => return crate::games::deliver(state, ev, cx),
        Msg::Devices(ev) => return state.update(cx, |s, cx| s.device_event(ev, cx)),
        Msg::Windows(rows) => return state.update(cx, |s, cx| s.windows_listed(rows, cx)),
        other => other,
    };
    with_host(state, cx, |h, c| match msg {
        Msg::Hot(action) => crate::shortcuts::run(h, c, action),
        Msg::ShortcutsText(text) => h.0.borrow_mut().shortcuts_text = text,
        Msg::Command(cmd, reply) => {
            let _ = reply.send(crate::local_ctl::on_ui_thread(h, c, cmd));
        }
        #[cfg(target_os = "linux")]
        Msg::Tray(_) => unreachable!("handled above"),
        Msg::Record(job) => job(h),
        Msg::Agent(job) => job(h),
        Msg::Meeting(job) => job(h),
        Msg::Games(_) | Msg::Devices(_) | Msg::Windows(_) => unreachable!("handled above"),
        Msg::Area(picked, record) => area_picked(h, picked, record),
        Msg::Camera(job) => job(&Cam(h)),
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
