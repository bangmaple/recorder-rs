//! Record page glue: start/stop (REC button, F12 poll), the elapsed/size tick, and the shutdown wait.

use super::settings::{effective_dir, persist_settings, read_settings};
use super::indicator;
use super::set_status;
use super::session_hooks;
use super::source::{self, Need};
use super::videos::{refresh_videos, set_active, shell_off_ui, shell_open_worker};
use crate::App;
pub use recorder::control::policy::Origin;
use recorder::control::{Reply, Response, BUSY};
use recorder::engine::{self, CaptureSource, Recorder};
use recorder::games::record::{cap_size, game_file_name, on_capture_ended, Ended, FULLSCREEN_WARNING};
use recorder::games::run::{any_alive, live_window, GameWin, Stamp, WinRunSources};
use recorder::games::GameKey;
use recorder::settings::{ensure_output_dir, file_name_for, AfterRecord, AudioSource, Codec, Engine as EngineKind, GameCapture, Settings};
use slint::{ComponentHandle, Timer, TimerMode, Weak};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

thread_local! {
    /// The source of the running recording (UI thread), for `source::end_note`.
    static SOURCE: std::cell::RefCell<Option<CaptureSource>> = const { std::cell::RefCell::new(None) };
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

type Rec = Box<dyn Recorder>;
/// Starts the capture (the real engine, or a fake in tests).
pub type StartFn = Arc<dyn Fn(&Settings, &Path) -> Result<Rec, String> + Send + Sync>;
/// Answers the agent request that started or stopped the recording in flight.
pub type ReplyFn = Box<dyn FnOnce(Reply) + Send>;

/// Runs on the UI thread when a start has landed (origin set), only for a meeting recording; dropped otherwise.
pub type Landed = Box<dyn FnOnce(&App, &Ctx) + Send>;

pub const NOT_RECORDING: &str = "Not recording";
const CONTINUING: &str = "Game window changed — continuing in a new file";
/// A game recording continues into at most this many files (a window that dies at once cannot loop forever).
const MAX_PARTS: u32 = 20;
/// A part shorter than this did not end because the game changed its window (a failing capture would loop).
const MIN_PART: Duration = Duration::from_secs(3);
/// Why a game window that no longer exists is not recorded.
const WINDOW_GONE: &str = "The game window is gone";

/// The game being recorded (one file per `part`).
#[derive(Clone, Debug, PartialEq)]
pub struct GameStart {
    pub key: String,
    pub title: String,
    /// Process that owns the window being captured; its tree supplies the audio. Set again for every part.
    pub pid: u32,
    /// The game's processes when it was matched, each with its creation time.
    pub pids: Vec<Stamp>,
    pub hwnd: isize,
    pub part: u32,
}

impl GameStart {
    /// The window owner with its creation time.
    fn stamp(&self) -> Option<Stamp> {
        self.pids.iter().copied().find(|s| s.0 == self.pid)
    }
}

/// Everything a game start and a capture end ask of the machine; tests replace it.
#[derive(Clone)]
pub struct GameHooks {
    /// The window to capture among these processes (those that still run as themselves). Walks the process list and
    /// the windows: worker thread only.
    pub window_finder: Arc<dyn Fn(&[Stamp]) -> Option<GameWin> + Send + Sync>,
    /// Whether any of these processes still runs as itself. Worker thread only.
    pub alive: Arc<dyn Fn(&[Stamp]) -> bool + Send + Sync>,
    pub fullscreen: Arc<dyn Fn(&[u32]) -> bool + Send + Sync>,
    pub window_facts: Arc<dyn Fn(isize) -> Option<(i32, i32, u32)> + Send + Sync>,
    pub gfxcapture: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Process id of the foreground window (Game mode picks the game in front).
    pub foreground_pid: Arc<dyn Fn() -> Option<u32> + Send + Sync>,
    /// A part that ended sooner than this is a failure, not a window change: no continuation.
    pub min_part: Duration,
}

#[cfg(windows)]
use engine::ffmpeg::gfxcapture_available;

/// Window capture (`gfxcapture`) is a Windows-only ffmpeg filter.
#[cfg(not(windows))]
fn gfxcapture_available() -> bool {
    false
}

impl Default for GameHooks {
    fn default() -> Self {
        GameHooks {
            window_finder: Arc::new(|s| live_window(&WinRunSources, s)),
            alive: Arc::new(|s| any_alive(&WinRunSources, s)),
            fullscreen: Arc::new(recorder::games::record::fullscreen_now),
            window_facts: Arc::new(recorder::games::record::window_facts),
            gfxcapture: Arc::new(gfxcapture_available),
            foreground_pid: Arc::new(recorder::games::record::foreground_pid),
            min_part: MIN_PART,
        }
    }
}

/// `busy` gates the UI (cleared on the UI thread); `working` marks a live worker so shutdown can wait for it.
#[derive(Clone)]
pub struct Ctx {
    rec: Arc<Mutex<Option<Rec>>>,
    busy: Arc<AtomicBool>,
    working: Arc<AtomicBool>,
    /// A pause/resume part switch is in flight (only `pause_toggle` sets it); an indicator Stop is queued meanwhile.
    switching: Arc<AtomicBool>,
    session: Arc<Mutex<Option<(Instant, PathBuf)>>>,
    /// Who started the running recording and its `max_seconds` deadline; None while idle.
    origin: Arc<Mutex<Option<(Origin, Option<Instant>)>>>,
    reply: Arc<Mutex<Option<ReplyFn>>>,
    /// Stop was asked for while a start was still in flight; honoured when the start lands.
    stop_requested: Arc<AtomicBool>,
    /// Bumped when a meeting recording is scheduled and when any recording stops; a capture check that finished under
    /// an older value is stale and dropped.
    epoch: Arc<AtomicU64>,
    on_landed: Arc<Mutex<Option<Landed>>>,
    /// The game recording in flight (or running), kept across the files of one session.
    game: Arc<Mutex<Option<GameStart>>>,
    hooks: Arc<Mutex<GameHooks>>,
    /// Why a recording must not start now (the updater), None when free.
    gate: Arc<Mutex<fn() -> Option<&'static str>>>,
    /// Pause clock of the running recording: (paused since, total paused before that).
    pause: Arc<Mutex<(Option<Instant>, Duration)>>,
    start: StartFn,
    persist: fn(&App) -> Result<bool, String>,
}

impl Default for Ctx {
    fn default() -> Self {
        Ctx::with_engine(Arc::new(engine::start), persist_settings)
    }
}

impl Ctx {
    pub fn with_engine(start: StartFn, persist: fn(&App) -> Result<bool, String>) -> Self {
        Ctx {
            rec: Default::default(),
            busy: Default::default(),
            working: Default::default(),
            switching: Default::default(),
            session: Default::default(),
            origin: Default::default(),
            reply: Default::default(),
            stop_requested: Default::default(),
            epoch: Default::default(),
            on_landed: Default::default(),
            game: Default::default(),
            hooks: Default::default(),
            gate: Arc::new(Mutex::new(updater_blocks_start)),
            pause: Default::default(),
            start,
            persist,
        }
    }

    #[cfg(test)]
    pub(super) fn stop_requested(&self, on: Option<bool>) -> bool {
        on.map_or_else(|| self.stop_requested.load(SeqCst), |v| {
            self.stop_requested.store(v, SeqCst);
            v
        })
    }

    pub fn game(&self) -> Option<GameStart> {
        lock(&self.game).clone()
    }

    pub fn hooks(&self) -> GameHooks {
        lock(&self.hooks).clone()
    }

    #[cfg(test)]
    pub fn set_game_hooks(&self, h: GameHooks) {
        *lock(&self.hooks) = h;
    }

    #[cfg(test)]
    pub fn set_gate(&self, g: fn() -> Option<&'static str>) {
        *lock(&self.gate) = g;
    }

    pub fn origin(&self) -> Option<Origin> {
        lock(&self.origin).map(|(o, _)| o)
    }

    pub fn set_origin(&self, o: Origin, max_seconds: Option<u32>, now: Instant) {
        *lock(&self.origin) = Some((o, max_seconds.map(|s| now + Duration::from_secs(s.into()))));
    }

    pub fn clear_origin(&self) {
        lock(&self.origin).take();
        lock(&self.on_landed).take();
        self.next_epoch();
    }

    /// Work to do once the start in flight lands as a meeting recording; None discards it.
    pub fn set_landed(&self, f: Option<Landed>) {
        *lock(&self.on_landed) = f;
    }

    /// Runs the armed work as a landing would.
    #[cfg(test)]
    pub(super) fn land(&self, ui: &App) {
        let f = lock(&self.on_landed).take();
        if let Some(f) = f {
            f(ui, self);
        }
    }

    #[cfg(test)]
    pub(super) fn has_landed(&self) -> bool {
        lock(&self.on_landed).is_some()
    }

    pub fn next_epoch(&self) -> u64 {
        self.epoch.fetch_add(1, SeqCst) + 1
    }

    pub fn epoch(&self) -> u64 {
        self.epoch.load(SeqCst)
    }

    pub fn max_reached(&self, now: Instant) -> bool {
        lock(&self.origin).is_some_and(|(_, d)| d.is_some_and(|d| now >= d))
    }

    /// Saves the live settings through the same path REC uses (a no-op writer in tests).
    pub fn persist(&self, ui: &App) -> Result<bool, String> {
        (self.persist)(ui)
    }

    pub fn paused(&self) -> bool {
        lock(&self.pause).0.is_some()
    }

    pub fn is_busy(&self) -> bool {
        self.busy.load(SeqCst)
    }

    /// Seconds recorded and the file name of the running recording.
    pub fn session(&self) -> Option<(u64, String)> {
        lock(&self.session).as_ref().map(|(t, p)| (t.elapsed().as_secs(), file_name_of(p)))
    }

    /// Set right after a successful `start_from`/`stop_from` (same UI step); taken by `finish_start`/`finish_stop`.
    pub fn set_reply(&self, f: ReplyFn) {
        *lock(&self.reply) = Some(f);
    }

    fn answer(&self, r: Reply) {
        let f = lock(&self.reply).take();
        if let Some(f) = f {
            f(r);
        }
    }

    /// Closing mid-start/stop: let the worker finish so no ffmpeg child is orphaned.
    pub fn shutdown(&self) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.working.load(SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        indicator::hide();
        let rec = lock(&self.rec).take();
        if let Some(rec) = rec {
            let _ = rec.stop();
        }
    }
}

/// Recorded time: wall time minus finished pauses minus the pause still running.
fn elapsed_excluding(wall: Duration, (since, total): (Option<Instant>, Duration), now: Instant) -> Duration {
    wall.saturating_sub(total).saturating_sub(since.map_or(Duration::ZERO, |t| now.saturating_duration_since(t)))
}

/// Pause button and Shift+F12: ends the running part (or starts the next) on a worker; refused while busy and for
/// agent or game recordings. A stop asked for meanwhile is applied when the switch lands.
pub fn pause_toggle(ui: &App, c: &Ctx) -> Result<(), String> {
    if !ui.get_recording() {
        return Err(NOT_RECORDING.into());
    }
    // fail closed: a recording whose starter is unknown might be an agent's
    if let Err(why) = c.origin().map_or(Err(recorder::control::policy::UNKNOWN_NO_PAUSE), recorder::control::policy::can_pause) {
        let e = recorder::i18n::tr_known(why).into_owned();
        set_status(ui, e.clone());
        return Err(e);
    }
    if c.busy.swap(true, SeqCst) {
        return Err(BUSY.into());
    }
    // taken out so the 500 ms tick never waits on the lock while a part ends (up to 10 s)
    let Some(mut rec) = lock(&c.rec).take() else {
        c.busy.store(false, SeqCst);
        return Err(NOT_RECORDING.into());
    };
    let resume = c.paused();
    ui.set_busy(true);
    c.working.store(true, SeqCst);
    let (weak, c) = (ui.as_weak(), c.clone());
    c.switching.store(true, SeqCst);
    std::thread::spawn(move || {
        let _clear = ClearOnDrop(c.switching.clone()); // also on a panic
        let r = if resume { rec.resume() } else { rec.pause() };
        *lock(&c.rec) = Some(rec);
        c.working.store(false, SeqCst);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            c.busy.store(false, SeqCst);
            ui.set_busy(false);
            match r {
                Ok(()) => {
                    let now = Instant::now();
                    let mut p = lock(&c.pause);
                    *p = match (resume, p.0) {
                        (true, Some(t)) => (None, p.1 + now.saturating_duration_since(t)),
                        (false, None) => (Some(now), p.1),
                        _ => *p,
                    };
                    drop(p);
                    ui.set_paused(!resume);
                    if resume { session_hooks::resumed(&ui) } else { session_hooks::paused() }
                    set_status(&ui, if resume { recorder::i18n::tr("Recording resumed") } else { recorder::i18n::tr("Paused") }.into_owned());
                }
                Err(e) => set_status(&ui, e),
            }
            if c.stop_requested.swap(false, SeqCst) {
                let _ = stop_from(&ui, &c);
            }
        });
    });
    Ok(())
}

/// Clears the flag when dropped (every exit path of a worker, panics included).
struct ClearOnDrop(Arc<AtomicBool>);
impl Drop for ClearOnDrop {
    fn drop(&mut self) {
        self.0.store(false, SeqCst);
    }
}

/// The configured folder and the default Videos folder. shortcut: a recording paused into a folder that is no longer
/// configured is not swept (its parts stay hidden `.part` files); upgrade to a remembered folder list if that bites.
fn sweep_dirs(configured: PathBuf) -> Vec<PathBuf> {
    let mut d = vec![effective_dir(configured)];
    let def = Settings::default().output_dir;
    if !d.contains(&def) {
        d.push(def);
    }
    d
}

/// Startup: parts left by a crash or a kill while paused become visible files (worker thread; one folder, bounded).
/// Only the first instance sweeps: a second one would rename the parts of the first one's paused recording.
pub fn sweep_on_start(ui: &App) {
    if !recorder::platform::single_instance::lock(&recorder::platform::single_instance::parts_sweep_name()) {
        return;
    }
    let dirs = sweep_dirs(read_settings(ui).output_dir);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let n: usize = dirs.iter().map(|d| engine::segments::sweep_orphans(d).len()).sum();
        if n > 0 {
            let _ = weak.upgrade_in_event_loop(move |ui| {
                set_status(&ui, recorder::i18n::trf("Recovered {0} parts of an interrupted recording", &[&n]));
                refresh_videos(&ui, None);
            });
        }
    });
}

fn file_name_of(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// REC button and F12: always a user recording.
fn toggle(ui: &App, c: &Ctx) {
    if lock(&c.rec).is_some() {
        let _ = stop_from(ui, c);
    } else {
        let _ = start_from(ui, c, Origin::User, None, None, None);
    }
}

/// Spawns the start worker; `finish_start` records `origin` in the UI step that sets recording=true.
/// `audio` overrides the saved audio source and `loopback_pid` limits system sound to one process tree, for this
/// recording only (never saved).
pub fn start_from(
    ui: &App,
    c: &Ctx,
    origin: Origin,
    audio: Option<AudioSource>,
    max_seconds: Option<u32>,
    loopback_pid: Option<u32>,
) -> Result<(), String> {
    ui.invoke_overlay_text_committed(); // text typed but not yet committed (no Enter, no focus loss) is part of this recording, whoever starts it
    if let Some(m) = super::update::start_blocked() {
        set_status(ui, m);
        return Err(m.into());
    }
    if origin == Origin::Meeting && !indicator::is_shown() {
        return Err("A meeting recording needs its indicator".into());
    }
    start_with(
        ui,
        c,
        origin,
        max_seconds,
        None,
        Box::new(move |s| {
            if let Some(a) = audio {
                s.audio = a;
            }
            s.loopback_pid = loopback_pid;
            Ok((s.output_dir.join(file_name_for(s.record_mode, SystemTime::now())), source::start_note(&s.source)))
        }),
    )
}

/// Record the game window (UI thread). The settings, the capture probe and the file name are made on the start worker.
pub fn start_game(ui: &App, c: &Ctx, g: GameStart) -> Result<(), String> {
    let h = c.hooks();
    let g2 = g.clone();
    start_with(
        ui,
        c,
        Origin::Game,
        None,
        Some(g),
        Box::new(move |s| {
            // a window that is gone must not start a capture of nothing
            let Some((w, ht, monitor_idx)) = (h.window_facts)(g2.hwnd) else { return Err(WINDOW_GONE.into()) };
            s.audio = AudioSource::Both;
            s.loopback_pid = Some(g2.pid);
            s.codec = Codec::H264;
            s.engine = EngineKind::Ffmpeg;
            s.game = Some(GameCapture { hwnd: g2.hwnd, window: (h.gfxcapture)(), monitor_idx, out_size: cap_size(w.max(0) as u32, ht.max(0) as u32) });
            let mut notes = Vec::new();
            if g2.part > 1 {
                notes.push(CONTINUING);
            }
            if (h.fullscreen)(&g2.pids.iter().map(|s| s.0).collect::<Vec<_>>()) {
                notes.push(FULLSCREEN_WARNING);
            }
            Ok((s.output_dir.join(game_file_name(&g2.title, SystemTime::now(), g2.part)), (!notes.is_empty()).then(|| notes.join(" · "))))
        }),
    )
}

/// Makes the settings of one recording and returns its path and a note for the status line.
type Prepare = Box<dyn FnOnce(&mut Settings) -> Result<(PathBuf, Option<String>), String> + Send>;

/// A recording (any origin, games included) must not start while an update installs.
fn updater_blocks_start() -> Option<&'static str> {
    super::update::start_blocked()
}

fn start_with(ui: &App, c: &Ctx, origin: Origin, max_seconds: Option<u32>, game: Option<GameStart>, prepare: Prepare) -> Result<(), String> {
    let gate = *lock(&c.gate);
    if let Some(why) = gate() {
        return Err(why.into());
    }
    if c.busy.swap(true, SeqCst) {
        return Err(BUSY.into());
    }
    if lock(&c.rec).is_some() {
        c.busy.store(false, SeqCst);
        return Err(BUSY.into());
    }
    // origin rules first (agents and meetings: Fullscreen, no camera), then the user's mode
    let mut s = read_settings(ui);
    source::apply_origin_rules(&mut s, origin);
    if origin == Origin::User {
        let need = source::resolve(s.record_mode, &s, &source::RealSys);
        match need.clone() {
            Need::Ready(src) => {
                if let Some(n) = source::audio_note(&s, &source::RealSys) {
                    set_status(ui, n.to_string());
                }
                // only the ffmpeg engine takes AudioOnly (the native one records Fullscreen only)
                if src == CaptureSource::AudioOnly {
                    s.engine = EngineKind::Ffmpeg;
                }
                s.source = src
            }
            Need::Refuse(t) => {
                c.busy.store(false, SeqCst);
                set_status(ui, t.clone());
                return Err(t);
            }
            // the selector, picker, device dialog and Games page arrive with their tasks. This User branch is reached by
            // `toggle` (REC button, hotkey, tray), which never registers a reply slot (only mcp.rs does, for Agent, which
            // records Fullscreen), so `answer` is a no-op today and keeps a future caller from hanging.
            Need::OpenDevice => {
                c.busy.store(false, SeqCst);
                set_status(ui, recorder::i18n::tr("Choose a capture device first").into_owned());
                super::device::open(ui);
                c.answer(Err("Choose what to record first".into())); // tr
                return Ok(());
            }
            Need::OpenGames => {
                c.busy.store(false, SeqCst);
                c.answer(Err("Choose what to record first".into())); // tr
                super::games::record_running(ui);
                return Ok(());
            }
            need @ (Need::OpenSelector | Need::OpenPicker) => {
                c.busy.store(false, SeqCst);
                set_status(ui, recorder::i18n::tr("Choose what to record first").as_ref());
                if need == Need::OpenPicker {
                    let _ = ui.show(); // hotkey or tray while hidden
                    super::consent::bring_to_front(ui);
                    super::window_pick::open(ui);
                }
                c.answer(Err("Choose what to record first".into())); // tr
                set_status(ui, recorder::i18n::tr("Choose what to record first").into_owned());
                if need == Need::OpenSelector {
                    super::area_select::pick(ui, Some(c.clone()));
                }
                return Ok(());
            }
        }
    }
    c.stop_requested.store(false, SeqCst);
    recorder::audio::meter::METER.take(); // a stale peak from the last recording must not show
    // a running art sync must not compete with the recording
    super::games::cancel_sync();
    *lock(&c.game) = game;
    ui.set_busy(true);
    let weak = ui.as_weak();
    let c = c.clone();
    c.working.store(true, SeqCst);
    set_status(ui, "Starting…");
    if let Err(e) = c.persist(ui) {
        eprintln!("{e}"); // not fatal for recording; the same save is retried on the next change and at exit
    }
    s.output_dir = effective_dir(s.output_dir);
    let src = s.source.clone();
    std::thread::spawn(move || {
        let res = ensure_output_dir(&s.output_dir)
            .and_then(|_| {
                let (path, note) = prepare(&mut s)?;
                (c.start)(&s, &path).map(|r| (r, path, note))
            })
            .map(|(r, path, note)| {
                let mut info = r.info();
                if let Some(n) = note {
                    info.push_str(" · ");
                    info.push_str(&n);
                }
                *lock(&c.rec) = Some(r);
                (path, info)
            });
        c.working.store(false, SeqCst);
        finish_start(weak, c, res, origin, max_seconds, src);
    });
    Ok(())
}

/// Stop from the indicator: a stop that arrives while the start is still in flight is kept and applied when it lands.
pub fn stop_when_ready(ui: &App, c: &Ctx) {
    if stop_from(ui, c).is_err_and(|e| e == BUSY) && (!ui.get_recording() || c.switching.load(SeqCst)) {
        c.stop_requested.store(true, SeqCst);
        set_status(ui, "Starting… Stop will apply when ready");
    }
}

/// Spawns the stop worker; `Err(NOT_RECORDING)` (nothing touched) when no capture runs.
pub fn stop_from(ui: &App, c: &Ctx) -> Result<(), String> {
    stop_inner(ui, c, false)
}

/// `capture_ended`: the capture died by itself (not a user stop), so a game recording may continue in a new file.
fn stop_inner(ui: &App, c: &Ctx, capture_ended: bool) -> Result<(), String> {
    if c.busy.swap(true, SeqCst) {
        return Err(BUSY.into());
    }
    let Some(rec) = lock(&c.rec).take() else {
        c.busy.store(false, SeqCst);
        return Err(NOT_RECORDING.into());
    };
    ui.set_busy(true);
    let weak = ui.as_weak();
    let c = c.clone();
    c.working.store(true, SeqCst);
    set_status(ui, "Saving…");
    let game = (c.origin() == Some(Origin::Game)).then(|| c.game()).flatten();
    let (ran, path) = lock(&c.session).as_ref().map(|(t, p)| (t.elapsed(), p.clone())).unzip();
    let dropped = rec.dropped_flag();
    let warning = rec.warning_slot();
    std::thread::spawn(move || {
        let res = rec.stop();
        let dropped = dropped.is_some_and(|d| d.load(SeqCst));
        // the process snapshot and window enumeration of the next part stay off the UI thread
        let next = game.as_ref().filter(|_| capture_ended).and_then(|g| next_game_part(&c.hooks(), g.clone(), ran.unwrap_or_default()));
        if game.is_some() {
            drop_empty(path.as_deref());
        }
        c.working.store(false, SeqCst);
        let warning = warning.and_then(|w| w.lock().unwrap_or_else(|e| e.into_inner()).take());
        finish_stop(weak, c, res, next, dropped, warning);
    });
    Ok(())
}

fn finish_start(weak: Weak<App>, c: Ctx, res: Result<(PathBuf, String), String>, origin: Origin, max_seconds: Option<u32>, src: CaptureSource) {
    let _ = weak.upgrade_in_event_loop(move |ui| {
        c.busy.store(false, SeqCst);
        ui.set_busy(false);
        match res {
            Ok((path, info)) => {
                let name = file_name_of(&path);
                *lock(&c.session) = Some((Instant::now(), path.clone()));
                *lock(&c.pause) = Default::default();
                ui.set_paused(false);
                set_active(Some(path.clone()));
                ui.set_recording_name(name.clone().into());
                ui.set_elapsed("00:00:00".into());
                ui.set_file_size("0.0".into());
                c.set_origin(origin, max_seconds, Instant::now());
                let landed = lock(&c.on_landed).take();
                if let (Origin::Meeting, Some(f)) = (origin, landed) {
                    f(&ui, &c);
                }
                ui.set_recording(true);
                #[cfg(target_os = "linux")]
                super::settings::refresh_display(&ui, recorder::platform::primary_size());
                set_status(&ui, format!("Recording {} · {info}", path.display()));
                ui.set_encoder_line(info.into());
                session_hooks::started(&ui, &Settings { source: src.clone(), ..read_settings(&ui) }, origin);
                SOURCE.with(|x| *x.borrow_mut() = Some(src));
                c.answer(Ok(Response::Started { name }));
                sync_games(&ui, &c);
                if c.stop_requested.swap(false, SeqCst) {
                    let _ = stop_from(&ui, &c);
                }
            }
            Err(e) => {
                c.stop_requested.store(false, SeqCst);
                lock(&c.game).take();
                sync_games(&ui, &c);
                lock(&c.on_landed).take();
                if origin == Origin::Meeting {
                    indicator::hide();
                }
                set_status(&ui, e.clone());
                c.answer(Err(e));
            }
        }
    });
}

/// `file_len` is None when the file is missing. A failed stop with a non-empty file is still a usable recording.
fn stop_status(res: &Result<(), String>, path: &std::path::Path, file_len: Option<u64>) -> String {
    let mb = file_len.unwrap_or(0) as f64 / 1e6;
    match (res, file_len) {
        (Ok(()), _) => format!("Saved {} ({mb:.1} MB)", path.display()),
        (Err(e), Some(n)) if n > 0 => format!("Saved {} (ended early: {e})", path.display()),
        (Err(e), _) => e.clone(),
    }
}

/// The Games page shows REC on the game being recorded and polls no processes meanwhile.
fn sync_games(ui: &App, c: &Ctx) {
    super::games::recording_changed(ui, c.game().and_then(|g| GameKey::parse(&g.key)));
}

/// A game output that holds nothing is removed (a capture that never produced a frame leaves a 0-byte file).
fn drop_empty(path: Option<&Path>) {
    if let Some(p) = path.filter(|p| std::fs::metadata(p).is_ok_and(|m| m.len() == 0)) {
        let _ = std::fs::remove_file(p);
    }
}

/// The game file to continue into after its capture ended by itself, None when the recording is over. It goes on only
/// when the part ran at least `min_part` (a failing capture would loop), the process that owns the captured window
/// still runs as itself (a surviving launcher or helper does not count) and now shows another window. Worker thread.
fn next_game_part(h: &GameHooks, g: GameStart, ran: Duration) -> Option<GameStart> {
    if g.part >= MAX_PARTS || ran < h.min_part {
        return None;
    }
    let me = g.stamp()?;
    let alive = (h.alive)(&[me]);
    let window = if alive { (h.window_finder)(&[me]).filter(|w| w.pid == g.pid && w.hwnd != g.hwnd) } else { None };
    match (on_capture_ended(alive, window.map(|w| w.hwnd)), window) {
        (Ended::Continue(hwnd), Some(w)) => Some(GameStart { hwnd, pid: w.pid, part: g.part + 1, ..g }),
        _ => None,
    }
}

fn finish_stop(weak: Weak<App>, c: Ctx, res: Result<(), String>, next: Option<GameStart>, dropped: bool, warning: Option<String>) {
    let _ = weak.upgrade_in_event_loop(move |ui| {
        session_hooks::stopped(&ui);
        indicator::hide();
        ui.set_capture_warning_open(false);
        c.stop_requested.store(false, SeqCst);
        c.busy.store(false, SeqCst);
        ui.set_busy(false);
        ui.set_recording(false);
        ui.set_paused(false);
        *lock(&c.pause) = Default::default();
        ui.set_recording_name("".into());
        set_active(None);
        let origin = c.origin();
        c.clear_origin();
        if next.is_none() {
            lock(&c.game).take();
        }
        let session = lock(&c.session).take();
        let Some((_, path)) = session else {
            sync_games(&ui, &c);
            match res {
                Err(e) => {
                    set_status(&ui, e.clone());
                    c.answer(Err(e));
                }
                Ok(()) => c.answer(Err(NOT_RECORDING.into())),
            }
            return;
        };
        let len = std::fs::metadata(&path).ok().map(|m| m.len());
        let status = stop_status(&res, &path, len);
        let src = SOURCE.with(|x| x.borrow_mut().take());
        let note = src.as_ref().and_then(|src| source::end_note(src, source::target_alive(src)));
        let shown = note.map_or_else(|| status.clone(), String::from);
        let shown = source::with_dropped(shown, src.as_ref(), dropped);
        // a failed join: every part is saved; the editor/player get part 1, a transcript of part 1 alone would mislead
        let shown = match &warning {
            Some(w) if read_settings(&ui).auto_transcript => format!("{shown} · {w} · {}", recorder::i18n::tr("Transcript skipped: the recording is in parts")),
            Some(w) => format!("{shown} · {w}"),
            None => shown,
        };
        set_status(&ui, shown);
        let usable = res.is_ok() || len.is_some_and(|n| n > 0);
        c.answer(if usable { Ok(Response::Stopped { name: file_name_of(&path) }) } else { Err(status) });
        if len.is_some_and(|n| n > 0) {
            refresh_videos(&ui, Some(path.clone()));
        }
        if res.is_ok() && warning.is_none() && len.is_some_and(|n| n > 0) && read_settings(&ui).auto_transcript {
            super::transcript::enqueue(path.clone());
        }
        // only the last file of a game session opens the editor or plays
        if opens_after_record(res.is_ok(), next.is_some()) {
            let saved = stop_status(&res, &path, len);
            route_after_record(&ui, after_action(origin, &read_settings(&ui)), path, saved, super::editor::open_editor_with, play_off_ui);
        }
        if let Some(g) = next {
            if let Err(e) = start_game(&ui, &c, g) {
                lock(&c.game).take();
                set_status(&ui, e);
            }
        }
        sync_games(&ui, &c);
    });
}

/// A game session that goes on in a new file saves the finished one without opening or playing it.
fn opens_after_record(saved_ok: bool, continuing: bool) -> bool {
    saved_ok && !continuing
}

fn play_off_ui(ui: &App, path: PathBuf, saved: String) {
    shell_off_ui(ui, move || {
        shell_open_worker(&path).map_err(|code| format!("{saved}; auto-play failed (ShellExecute code {code})"))
    });
}

/// Which setting rules a finished recording: an agent's own, or the user's `after_record` for REC, F12, meetings.
fn after_action(origin: Option<Origin>, s: &Settings) -> AfterRecord {
    match origin {
        Some(Origin::Agent) => s.after_record_agent,
        _ => s.after_record,
    }
}

/// What a successfully finished recording triggers. `editor` goes through the same entry as Videos > Edit (it asks
/// before replacing an edit that holds unsaved work, and a file that cannot be probed is reported in the status line).
fn route_after_record(
    ui: &App,
    action: AfterRecord,
    path: PathBuf,
    saved: String,
    editor: impl FnOnce(&App, Vec<PathBuf>),
    play: impl FnOnce(&App, PathBuf, String),
) {
    // the editor opens video only: audio goes to the player
    let action = if action == AfterRecord::Editor && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("m4a")) { AfterRecord::Play } else { action };
    match action {
        AfterRecord::Editor => editor(ui, vec![path]),
        AfterRecord::Play => play(ui, path, saved),
        AfterRecord::Nothing => {}
    }
}

/// What a decoded hotkey does; the Windows key poll and the Wayland shortcut portal both end here (UI thread).
pub fn run_action(ui: &App, ctx: &Ctx, a: super::hotkey::HotAction) {
    match super::hotkey::dispatch(a) {
        super::hotkey::Do::Toggle => toggle(ui, ctx),
        super::hotkey::Do::Take { region } => super::screenshot::take(ui, region),
        super::hotkey::Do::Pause => {
            let _ = pause_toggle(ui, ctx);
        }
    }
}

/// Status after the Select screen button: the portal's own words when it failed or was cancelled.
#[cfg(target_os = "linux")]
fn select_status(res: &Result<(), String>) -> String {
    match res {
        Ok(()) => recorder::i18n::tr(SCREEN_SELECTED).into_owned(),
        Err(e) => e.clone(),
    }
}

#[cfg(target_os = "linux")]
pub const SCREEN_SELECTED: &str = "Screen chosen. Recordings reuse it and will not ask again"; // tr

/// The Select screen button (Wayland): shows the portal's picker once so that later recordings reuse the answer. `authorize`
/// blocks until the user answers, so it runs on a worker; the busy flag keeps REC from starting meanwhile.
#[cfg(target_os = "linux")]
pub fn wire_select_screen(ui: &App, c: &Ctx, authorize: fn() -> Result<(), String>) {
    use crate::Portal;
    let (weak, c) = (ui.as_weak(), c.clone());
    ui.global::<Portal>().on_select_screen(move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_recording() || c.busy.swap(true, SeqCst) {
            return;
        }
        ui.set_busy(true);
        set_status(&ui, "Choose the screen in the dialog of your desktop…");
        let (weak, c) = (weak.clone(), c.clone());
        std::thread::spawn(move || {
            let res = authorize();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                c.busy.store(false, SeqCst);
                ui.set_busy(false);
                set_status(&ui, select_status(&res));
            });
        });
    });
}

/// Linux only, called from `main` (never from `wire`, so tests do not open portal dialogs): the Wayland screen button and the
/// global shortcuts.
#[cfg(target_os = "linux")]
pub fn wire_linux(ui: &App, ctx: &Ctx) {
    use crate::Portal;
    ui.global::<Portal>().set_available(engine::video_input::wayland_session());
    wire_select_screen(ui, ctx, || engine::portal_capture::authorize(engine::SourceKindSetting::Monitor));
    let ctx = ctx.clone();
    super::hotkey::wire_portal(ui, move |ui, a| run_action(ui, &ctx, a));
}

/// Starts the status-notifier tray (menu: Record/Stop, Pause, Screenshot, Show window, Quit) and mirrors the recording state
/// into it, with a desktop notification on start and stop. `None` when the desktop has no tray (stock GNOME without the
/// AppIndicator extension): the caller then keeps the plain window-close-quits behaviour. The tray lives as long as the
/// returned timer.
#[cfg(target_os = "linux")]
pub fn wire_tray(ui: &App, ctx: &Ctx) -> Option<Timer> {
    use recorder::platform::linux::tray::{self, TrayAction};
    let (weak, c) = (ui.as_weak(), ctx.clone());
    let handle = tray::start(Box::new(move |a| {
        let c = c.clone();
        let _ = weak.upgrade_in_event_loop(move |ui| match a {
            TrayAction::Hot(h) => run_action(&ui, &c, super::hotkey::from_portal(h)),
            TrayAction::ShowWindow => {
                let _ = ui.show();
                ui.window().set_minimized(false);
            }
            TrayAction::Quit => {
                let _ = slint::quit_event_loop();
            }
        });
    }))?;
    let (weak, c) = (ui.as_weak(), ctx.clone());
    let was = Cell::new(false);
    let timer = Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(500), move || {
        let Some(ui) = weak.upgrade() else { return };
        let recording = ui.get_recording();
        let pause = *lock(&c.pause);
        let secs = lock(&c.session).as_ref().map_or(0, |(start, _)| elapsed_excluding(start.elapsed(), pause, Instant::now()).as_secs());
        handle.set_recording(recording, secs);
        if let Some(n) = tray::transition(was.replace(recording), recording) {
            let (title, body) = tray::note_text(n);
            tray::notify(&title, &body);
        }
    });
    Some(timer)
}

pub(super) fn tick(ui: &App, c: &Ctx) {
    super::transcript::poll(ui);
    // Capture died by itself (ffmpeg exited, native worker ended): take the normal stop path so the reason is shown.
    if lock(&c.rec).as_ref().is_some_and(|r| !r.alive()) {
        // a game window that closed or changed may continue in a new file; any other capture just stops
        let _ = stop_inner(ui, c, c.origin() == Some(Origin::Game));
        return;
    }
    // `max_seconds` reached: the normal stop path, as if the user pressed REC.
    if ui.get_recording() && c.max_reached(Instant::now()) {
        let _ = stop_from(ui, c);
        return;
    }
    let (ml, mr) = recorder::audio::meter::METER.take();
    let vis = ui.get_recording() && ui.get_record_mode() == 5;
    ui.set_meter_visible(vis);
    if vis {
        ui.set_meter_left(ml);
        ui.set_meter_right(mr);
    }
    let pause = *lock(&c.pause);
    if let Some((start, path)) = lock(&c.session).as_ref() {
        let s = elapsed_excluding(start.elapsed(), pause, Instant::now()).as_secs();
        ui.set_elapsed(format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60).into());
        indicator::tick(s, pause.0.is_some());
        let mb = std::fs::metadata(path).map(|m| m.len() as f64 / 1e6).unwrap_or(0.0);
        ui.set_file_size(format!("{mb:.1}").into());
    }
}

/// Wires REC, the 500 ms tick and the F12 poll; the returned timers must live as long as the UI runs.
pub fn wire(ui: &App, ctx: &Ctx) -> [Timer; 2] {
    {
        let weak = ui.as_weak();
        let ctx = ctx.clone();
        ui.on_toggle_record(move || {
            if let Some(ui) = weak.upgrade() {
                toggle(&ui, &ctx);
            }
        });
    }

    {
        let weak = ui.as_weak();
        let ctx = ctx.clone();
        ui.on_toggle_pause(move || {
            if let Some(ui) = weak.upgrade() {
                let _ = pause_toggle(&ui, &ctx);
            }
        });
    }

    let timer = Timer::default();
    {
        let weak = ui.as_weak();
        let ctx = ctx.clone();
        timer.start(TimerMode::Repeated, Duration::from_millis(500), move || {
            if let Some(ui) = weak.upgrade() {
                tick(&ui, &ctx);
            }
        });
    }

    // Polled, not registered: RegisterHotKey fails when another process owns F12.
    let key_timer = Timer::default();
    {
        let weak = ui.as_weak();
        let ctx = ctx.clone();
        let was_down = Cell::new(false);
        let poll = move || {
            let down = recorder::platform::hotkey::key_down(recorder::platform::hotkey::VK_F12);
            use super::hotkey::decode;
            let action = decode(down && !was_down.get(), super::hotkey::shift_down(), super::hotkey::ctrl_down(), super::hotkey::alt_or_win_down());
            if let (Some(a), Some(ui)) = (action, weak.upgrade()) {
                run_action(&ui, &ctx, a);
            }
            was_down.set(down);
        };
        // nothing is polled off Windows: the timer would only wake every 30 ms to read `false`
        if cfg!(windows) {
            key_timer.start(TimerMode::Repeated, Duration::from_millis(30), poll);
        }
    }
    [timer, key_timer]
}

/// A recorder that captures nothing, for tests that drive start/stop without GPU or devices.
#[cfg(test)]
pub(in crate::ui) mod fake {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    static N: AtomicUsize = AtomicUsize::new(0);

    /// A unique temp folder, removed on drop.
    pub struct TempDir(pub PathBuf);
    impl TempDir {
        pub fn new(tag: &str) -> Self {
            let d = std::env::temp_dir().join(format!("rec-{tag}-{}-{}", std::process::id(), N.fetch_add(1, SeqCst)));
            std::fs::create_dir_all(&d).unwrap();
            TempDir(d)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Start/stop counters; the last clone also removes the App's recording folder.
    #[derive(Clone, Default)]
    pub struct Counts {
        starts: Arc<AtomicUsize>,
        stops: Arc<AtomicUsize>,
        dir: Option<Arc<TempDir>>,
        last: Arc<Mutex<Option<Settings>>>,
    }
    impl Counts {
        pub fn last_settings(&self) -> Option<Settings> {
            lock(&self.last).clone()
        }
        pub fn starts(&self) -> usize {
            self.starts.load(SeqCst)
        }
        pub fn stops(&self) -> usize {
            self.stops.load(SeqCst)
        }
    }

    struct Fake(Arc<AtomicUsize>, Option<&'static str>);
    impl Recorder for Fake {
        fn stop(self: Box<Self>) -> Result<(), String> {
            self.0.fetch_add(1, SeqCst);
            self.1.map_or(Ok(()), |e| Err(e.to_string()))
        }
        fn alive(&self) -> bool {
            true
        }
        fn info(&self) -> String {
            "fake".into()
        }
        fn pause(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn resume(&mut self) -> Result<(), String> {
            Ok(())
        }
    }

    /// Never writes settings.json.
    fn no_persist(_: &App) -> Result<bool, String> {
        Ok(false)
    }

    pub fn ctx() -> (Ctx, Counts) {
        let c = Counts::default();
        let cc = c.clone();
        let start: StartFn = Arc::new(move |s, _| {
            cc.starts.fetch_add(1, SeqCst);
            *lock(&cc.last) = Some(s.clone());
            Ok(Box::new(Fake(cc.stops.clone(), None)) as Rec)
        });
        (Ctx::with_engine(start, no_persist), c)
    }

    /// An engine that fails to start (`start_err`) or whose stop fails (`stop_err`) with the given message.
    pub fn failing_ctx(start_err: Option<&'static str>, stop_err: Option<&'static str>) -> Ctx {
        let start: StartFn = Arc::new(move |_, _| match start_err {
            Some(e) => Err(e.to_string()),
            None => Ok(Box::new(Fake(Arc::default(), stop_err)) as Rec),
        });
        Ctx::with_engine(start, no_persist)
    }

    /// Offscreen App whose recordings go to a temp folder and trigger nothing after stop.
    pub fn app() -> (App, Ctx, Counts) {
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        let dir = TempDir::new("fake");
        ui.set_out_dir(dir.0.to_string_lossy().as_ref().into());
        ui.set_after_record_index(2); // Nothing
        let (ctx, mut c) = ctx();
        c.dir = Some(Arc::new(dir));
        (ui, ctx, c)
    }

    /// Hooks with no game: no window, not running, no fullscreen; a 4K window on monitor 1 and a gfxcapture ffmpeg.
    pub fn hooks() -> GameHooks {
        GameHooks {
            window_finder: Arc::new(|_| None),
            alive: Arc::new(|_| false),
            fullscreen: Arc::new(|_| false),
            window_facts: Arc::new(|_| Some((3840, 2160, 1))),
            gfxcapture: Arc::new(|| true),
            foreground_pid: Arc::new(|| None),
            min_part: Duration::ZERO,
        }
    }

    /// A window of pid 77 (the pid of `game_start`).
    pub fn gw(hwnd: isize) -> GameWin {
        GameWin { pid: 77, hwnd, w: 800, h: 600, cloaked: false, minimized: false, tool: false, overlay: false }
    }

    pub fn game_start(part: u32) -> GameStart {
        GameStart { key: "steam:7".into(), title: "Portal 2: Beta".into(), pid: 77, pids: vec![(77, 1), (78, 2)], hwnd: 5, part }
    }

    /// Pumps posted closures until `done` (5 s cap).
    pub fn pump_until(mut done: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < end, "timed out pumping");
            super::super::test_support::pump();
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support;
    use super::*;
    use std::path::Path;

    #[test]
    fn elapsed_excludes_pauses() {
        let now = Instant::now();
        let s = Duration::from_secs;
        assert_eq!(elapsed_excluding(s(100), (None, s(30)), now), s(70));
        assert_eq!(elapsed_excluding(s(100), (Some(now - s(20)), s(30)), now), s(50));
        assert_eq!(elapsed_excluding(s(10), (None, s(30)), now), Duration::ZERO);
    }

    /// Recorder whose pause/resume waits for `release`, then fails (`fail`) or panics (`boom`) or succeeds.
    struct Switchy {
        stops: Arc<std::sync::atomic::AtomicUsize>,
        release: Arc<AtomicBool>,
        fail: bool,
        boom: bool,
    }
    impl Switchy {
        fn switch(&self) -> Result<(), String> {
            while !self.release.load(SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(!self.boom, "switch worker panic (expected by the test)");
            if self.fail { Err("switch failed".into()) } else { Ok(()) }
        }
    }
    impl Recorder for Switchy {
        fn stop(self: Box<Self>) -> Result<(), String> {
            self.stops.fetch_add(1, SeqCst);
            Ok(())
        }
        fn alive(&self) -> bool {
            true
        }
        fn info(&self) -> String {
            "switchy".into()
        }
        fn pause(&mut self) -> Result<(), String> {
            self.switch()
        }
        fn resume(&mut self) -> Result<(), String> {
            self.switch()
        }
    }

    fn quiet_persist(_: &App) -> Result<bool, String> {
        Ok(false)
    }

    /// A recording whose pause waits for `release`; returns the stop counter.
    fn switchy(fail: bool, boom: bool) -> (App, Ctx, Arc<AtomicBool>, Arc<std::sync::atomic::AtomicUsize>, fake::TempDir) {
        test_support::install_platform();
        let ui = App::new().expect("app");
        let dir = fake::TempDir::new("switchy");
        ui.set_out_dir(dir.0.to_string_lossy().as_ref().into());
        ui.set_after_record_index(2);
        let (release, stops) = (Arc::new(AtomicBool::new(false)), Arc::new(std::sync::atomic::AtomicUsize::new(0)));
        let (r, st) = (release.clone(), stops.clone());
        let start: StartFn = Arc::new(move |_, _| Ok(Box::new(Switchy { stops: st.clone(), release: r.clone(), fail, boom }) as Rec));
        let ctx = Ctx::with_engine(start, quiet_persist);
        start_from(&ui, &ctx, Origin::User, None, None, None).unwrap();
        fake::pump_until(|| ui.get_recording() && !ui.get_busy());
        (ui, ctx, release, stops, dir)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn select_screen_status_says_what_happened() {
        assert_eq!(select_status(&Ok(())), recorder::i18n::tr(SCREEN_SELECTED));
        let cancelled = recorder::i18n::tr(recorder::engine::portal_capture::PORTAL_CANCELLED).into_owned();
        assert_eq!(select_status(&Err(cancelled.clone())), cancelled);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn select_screen_button_runs_the_portal_off_the_ui_thread_and_reports() {
        let _g = test_support::pump_lock();
        let (ui, ctx, _c) = fake::app();
        wire_select_screen(&ui, &ctx, || Ok(()));
        ui.global::<crate::Portal>().invoke_select_screen();
        assert!(ui.get_busy(), "REC is locked while the picker is open");
        fake::pump_until(|| !ui.get_busy());
        assert_eq!(ui.get_status().as_str(), recorder::i18n::tr(SCREEN_SELECTED));
        // a recording in flight is never disturbed
        ui.set_recording(true);
        ui.global::<crate::Portal>().invoke_select_screen();
        assert!(!ui.get_busy());
        ui.set_recording(false);
    }

    #[test]
    fn stop_during_a_part_switch_is_queued_and_applied_once() {
        let _g = test_support::pump_lock();
        let (ui, ctx, release, stops, _d) = switchy(false, false);
        pause_toggle(&ui, &ctx).unwrap();
        stop_when_ready(&ui, &ctx);
        assert!(ctx.stop_requested(None), "a Stop during the switch is remembered");
        release.store(true, SeqCst);
        fake::pump_until(|| !ui.get_recording() && !ui.get_busy());
        assert_eq!(stops.load(SeqCst), 1);
        assert!(!ctx.stop_requested(None));
        start_from(&ui, &ctx, Origin::User, None, None, None).unwrap();
        fake::pump_until(|| ui.get_recording() && !ui.get_busy());
        assert_eq!(stops.load(SeqCst), 1, "the new recording was stopped by the old request");
    }

    #[test]
    fn second_stop_during_plain_stop_is_not_remembered_across_next_start() {
        let _g = test_support::pump_lock();
        let (ui, ctx, _release, stops, _d) = switchy(false, false);
        stop_when_ready(&ui, &ctx); // plain stop in flight
        stop_when_ready(&ui, &ctx); // second click: BUSY while the stop worker runs
        assert!(!ctx.stop_requested(None), "a second Stop during the plain stop was remembered");
        fake::pump_until(|| !ui.get_recording() && !ui.get_busy());
        start_from(&ui, &ctx, Origin::User, None, None, None).unwrap();
        fake::pump_until(|| ui.get_recording() && !ui.get_busy());
        assert_eq!(stops.load(SeqCst), 1, "a second Stop during the plain stop hit the next recording");
        assert!(ui.get_recording());
    }

    #[test]
    fn switching_is_cleared_when_the_switch_fails() {
        let _g = test_support::pump_lock();
        let (ui, ctx, release, _stops, _d) = switchy(true, false);
        pause_toggle(&ui, &ctx).unwrap();
        assert!(ctx.switching.load(SeqCst));
        release.store(true, SeqCst);
        fake::pump_until(|| !ui.get_busy());
        assert!(!ctx.switching.load(SeqCst));
    }

    #[test]
    fn switching_is_cleared_when_the_switch_worker_panics() {
        let _g = test_support::pump_lock();
        let (ui, ctx, release, _stops, _d) = switchy(false, true);
        pause_toggle(&ui, &ctx).unwrap();
        assert!(ctx.switching.load(SeqCst));
        release.store(true, SeqCst);
        let end = Instant::now() + Duration::from_secs(5);
        while ctx.switching.load(SeqCst) {
            assert!(Instant::now() < end, "switching stayed set after a panic");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn pause_toggle_flips_and_is_refused_for_agents_games_and_while_busy() {
        let _g = test_support::pump_lock();
        let (ui, ctx, _c) = fake::app();
        assert_eq!(pause_toggle(&ui, &ctx), Err(NOT_RECORDING.into()));
        start_from(&ui, &ctx, Origin::User, None, None, None).unwrap();
        fake::pump_until(|| ui.get_recording() && !ui.get_busy());
        pause_toggle(&ui, &ctx).unwrap();
        assert_eq!(pause_toggle(&ui, &ctx), Err(BUSY.into()), "a second press while the part switches is refused");
        fake::pump_until(|| ui.get_paused() && !ui.get_busy());
        assert!(ctx.paused());
        assert_eq!(ui.get_status().as_str(), "Paused");
        pause_toggle(&ui, &ctx).unwrap();
        fake::pump_until(|| !ui.get_paused() && !ui.get_busy());
        assert!(!ctx.paused());
        pause_toggle(&ui, &ctx).unwrap();
        fake::pump_until(|| ui.get_paused() && !ui.get_busy());
        stop_from(&ui, &ctx).unwrap();
        fake::pump_until(|| !ui.get_recording() && !ui.get_busy());
        assert!(!ui.get_paused() && !ctx.paused(), "stop while paused clears the pause");

        let (ui, ctx, _c) = fake::app();
        ui.set_recording(true);
        ctx.set_origin(Origin::Agent, Some(60), Instant::now());
        assert_eq!(pause_toggle(&ui, &ctx), Err("Recordings started by an agent cannot be paused".into()));
        ctx.set_origin(Origin::Game, None, Instant::now());
        assert_eq!(pause_toggle(&ui, &ctx), Err("Game recordings cannot be paused".into()));
        assert!(!ui.get_busy());
        ctx.clear_origin();
        assert_eq!(pause_toggle(&ui, &ctx), Err("Who started this recording is unknown; it cannot be paused".into()), "fails closed");
        assert!(!ui.get_busy());
    }

    #[test]
    fn after_record_routes_to_exactly_one_opener() {
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        for (action, want) in [(AfterRecord::Editor, "editor:a.mp4"), (AfterRecord::Play, "play:a.mp4:saved"), (AfterRecord::Nothing, "")] {
            let calls = std::cell::RefCell::new(Vec::new());
            route_after_record(
                &ui,
                action,
                PathBuf::from("a.mp4"),
                "saved".into(),
                |_, p| calls.borrow_mut().push(format!("editor:{}", p[0].display())),
                |_, p, s| calls.borrow_mut().push(format!("play:{}:{s}", p.display())),
            );
            assert_eq!(calls.borrow().join(","), want, "{action:?}");
        }
    }

    #[test]
    fn editor_after_record_plays_audio() {
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        let calls = std::cell::RefCell::new(Vec::new());
        route_after_record(&ui, AfterRecord::Editor, PathBuf::from("a.m4a"), "s".into(), |_, _| calls.borrow_mut().push("editor"), |_, _, _| calls.borrow_mut().push("play"));
        assert_eq!(calls.borrow().join(","), "play");
    }

    #[test]
    fn meter_bars_visible_only_while_recording_audio_only() {
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        let c = Ctx::default();
        for (rec, mode, want) in [(true, 5, true), (true, 1, false), (false, 5, false)] {
            ui.set_recording(rec);
            ui.set_record_mode(mode);
            tick(&ui, &c);
            assert_eq!(ui.get_meter_visible(), want, "{rec} {mode}");
        }
    }

    /// The real stop path: the dropped-frames note shows for a Device recording whose flag is set, only then.
    #[test]
    fn finish_stop_adds_the_dropped_note_for_device_recordings_only() {
        let _g = test_support::pump_lock();
        let dev = CaptureSource::Device { video: "@v".into(), audio: None, fmt: None };
        for (src, dropped, want) in [(dev.clone(), true, true), (dev, false, false), (CaptureSource::Fullscreen, true, false)] {
            let (ui, ctx, _) = fake::app();
            let dir = fake::TempDir::new("dropped");
            let path = dir.0.join("a.mp4");
            std::fs::write(&path, "v").unwrap();
            *lock(&ctx.session) = Some((Instant::now(), path));
            SOURCE.with(|x| *x.borrow_mut() = Some(src.clone()));
            ui.set_recording(true);
            finish_stop(ui.as_weak(), ctx, Ok(()), None, dropped, None);
            fake::pump_until(|| !ui.get_recording());
            let note = recorder::capture::dshow::DROPPED_NOTE;
            assert_eq!(ui.get_status().contains(note), want, "{src:?} dropped={dropped}: {}", ui.get_status());
        }
    }

    /// A join that failed saved the parts: the stop is a success with the warning shown, the transcript is skipped.
    #[test]
    fn failed_join_warns_and_skips_the_transcript() {
        let _g = test_support::pump_lock();
        let (ui, ctx, _) = fake::app();
        ui.set_auto_transcript(true);
        let dir = fake::TempDir::new("joinwarn");
        let path = dir.0.join("a.mp4");
        std::fs::write(&path, "v").unwrap();
        *lock(&ctx.session) = Some((Instant::now(), path));
        ui.set_recording(true);
        let queued = super::super::transcript::queued();
        finish_stop(ui.as_weak(), ctx, Ok(()), None, false, Some("Saved as 2 parts (joining failed: boom)".into()));
        fake::pump_until(|| !ui.get_recording());
        let st = ui.get_status().to_string();
        assert!(st.contains("Saved as 2 parts (joining failed: boom)"), "{st}");
        assert!(st.contains("Transcript skipped: the recording is in parts"), "{st}");
        assert_eq!(super::super::transcript::queued(), queued, "nothing queued");
    }

    #[test]
    fn sweep_dirs_are_the_configured_and_the_default_folder_once() {
        let def = Settings::default().output_dir;
        assert_eq!(sweep_dirs(PathBuf::from(r"D:\Clips")), [PathBuf::from(r"D:\Clips"), def.clone()]);
        assert_eq!(sweep_dirs(def.clone()), [def.clone()]);
        assert_eq!(sweep_dirs(PathBuf::new()), [def]);
    }

    #[test]
    fn only_the_first_instance_owns_the_sweep_lock() {
        let name = format!("recorder-rs-test-sweep-{}", std::process::id());
        assert!(recorder::platform::single_instance::lock(&name), "first owner");
        assert!(!recorder::platform::single_instance::lock(&name), "a second instance must not sweep");
    }

    #[test]
    fn after_action_picks_the_setting_by_origin() {
        let all = [AfterRecord::Editor, AfterRecord::Play, AfterRecord::Nothing];
        for user in all {
            for agent in all {
                let s = Settings { after_record: user, after_record_agent: agent, ..Settings::default() };
                for (origin, want) in [(Some(Origin::User), user), (Some(Origin::Meeting), user), (Some(Origin::Game), user), (None, user), (Some(Origin::Agent), agent)] {
                    assert_eq!(after_action(origin, &s), want, "{origin:?} user={user:?} agent={agent:?}");
                }
            }
        }
    }

    #[test]
    fn a_finished_recording_follows_the_setting_of_the_origin_that_started_it() {
        struct Quiet;
        impl Recorder for Quiet {
            fn stop(self: Box<Self>) -> Result<(), String> {
                Ok(())
            }
            fn alive(&self) -> bool {
                true
            }
            fn info(&self) -> String {
                "fake".into()
            }
        }
        let _g = test_support::pump_lock();
        // an agent's recording opens the editor (its status line leaves "Saved"), your own and a meeting's do nothing
        for (origin, user, agent, opens) in [
            (Origin::Agent, 2, 1, true),
            (Origin::User, 2, 1, false),
            (Origin::Agent, 0, 0, false),
            (Origin::User, 0, 2, true),
        ] {
            let (ui, _, _) = fake::app();
            ui.set_after_record_index(user); // 0 editor, 2 nothing
            ui.set_after_record_agent_index(agent); // 0 nothing, 1 editor
            let start: StartFn = Arc::new(|_, path| {
                std::fs::write(path, "v").map_err(|e| e.to_string())?;
                Ok(Box::new(Quiet) as Rec)
            });
            let ctx = Ctx::with_engine(start, |_| Ok(false));
            start_from(&ui, &ctx, origin, None, None, None).unwrap();
            fake::pump_until(|| ui.get_recording());
            stop_from(&ui, &ctx).unwrap();
            fake::pump_until(|| !ui.get_recording() && !ui.get_busy());
            let status = ui.get_status().to_string();
            assert_eq!(!status.starts_with("Saved "), opens, "{origin:?} user={user} agent={agent}: {status}");
        }
    }

    /// Records every start (settings and path, the file is written); recorders report dead when `dead` is set
    /// (`dead_on_start`: from the start on).
    struct GameRig {
        ctx: Ctx,
        log: Arc<Mutex<Vec<(Settings, PathBuf)>>>,
        stops: Arc<std::sync::atomic::AtomicUsize>,
        dead: Arc<AtomicBool>,
        window: Arc<Mutex<Option<isize>>>,
        alive: Arc<AtomicBool>,
        dead_on_start: Arc<AtomicBool>,
    }

    struct Flag(Arc<AtomicBool>, Arc<std::sync::atomic::AtomicUsize>);
    impl Recorder for Flag {
        fn stop(self: Box<Self>) -> Result<(), String> {
            self.1.fetch_add(1, SeqCst);
            Ok(())
        }
        fn alive(&self) -> bool {
            !self.0.load(SeqCst)
        }
        fn info(&self) -> String {
            "fake".into()
        }
    }

    fn game_rig() -> GameRig {
        let log: Arc<Mutex<Vec<(Settings, PathBuf)>>> = Default::default();
        let stops: Arc<std::sync::atomic::AtomicUsize> = Default::default();
        let (dead, dead_on_start) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (l2, s2, d2, dos) = (log.clone(), stops.clone(), dead.clone(), dead_on_start.clone());
        let start: StartFn = Arc::new(move |s, p| {
            std::fs::write(p, "v").map_err(|e| e.to_string())?;
            lock(&l2).push((s.clone(), p.to_path_buf()));
            d2.store(dos.load(SeqCst), SeqCst);
            Ok(Box::new(Flag(d2.clone(), s2.clone())) as Rec)
        });
        let ctx = Ctx::with_engine(start, |_| Ok(false));
        let (window, alive) = (Arc::new(Mutex::new(None)), Arc::new(AtomicBool::new(true)));
        let (w2, a2) = (window.clone(), alive.clone());
        ctx.set_game_hooks(GameHooks { window_finder: Arc::new(move |_| lock(&w2).map(fake::gw)), alive: Arc::new(move |_| a2.load(SeqCst)), ..fake::hooks() });
        GameRig { ctx, log, stops, dead, window, alive, dead_on_start }
    }

    fn game_app() -> (App, fake::TempDir) {
        let (ui, _, _) = fake::app();
        let dir = fake::TempDir::new("game");
        ui.set_out_dir(dir.0.to_string_lossy().as_ref().into());
        (ui, dir)
    }

    fn idle(ui: &App) -> bool {
        !ui.get_recording() && !ui.get_busy()
    }

    #[test]
    fn start_game_sets_origin_game_settings_and_file_name() {
        let _g = test_support::pump_lock();
        let (ui, _dir) = game_app();
        let r = game_rig();
        start_game(&ui, &r.ctx, fake::game_start(1)).unwrap();
        fake::pump_until(|| ui.get_recording());
        assert_eq!(r.ctx.origin(), Some(Origin::Game));
        assert_eq!(r.ctx.game().map(|g| g.hwnd), Some(5));
        let log = lock(&r.log);
        let (s, path) = &log[0];
        assert_eq!((s.audio, s.loopback_pid, s.codec, s.engine), (AudioSource::Both, Some(77), Codec::H264, EngineKind::Ffmpeg));
        assert_eq!(s.game, Some(GameCapture { hwnd: 5, window: true, monitor_idx: 1, out_size: Some((1920, 1080)) }));
        let name = file_name_of(path);
        assert!(name.starts_with("Portal 2 Beta - ") && name.ends_with(".mp4") && !name.contains('('), "{name}");
    }

    #[test]
    fn start_game_refused_while_busy_or_recording() {
        let _g = test_support::pump_lock();
        let (ui, _dir) = game_app();
        let r = game_rig();
        start_game(&ui, &r.ctx, fake::game_start(1)).unwrap();
        assert_eq!(start_game(&ui, &r.ctx, fake::game_start(1)), Err(BUSY.into()), "starting");
        fake::pump_until(|| ui.get_recording());
        assert_eq!(start_game(&ui, &r.ctx, fake::game_start(1)), Err(BUSY.into()), "recording");
        assert_eq!(lock(&r.log).len(), 1);
    }

    #[test]
    fn typed_overlay_text_is_used_when_recording_starts_before_enter() {
        let _lang = test_support::lang_lock(); // `wire_at` applies a language (process-wide)
        let _o = test_support::overlay_lock();
        let _g = test_support::pump_lock();
        let (ui, dir) = game_app();
        let r = game_rig();
        super::super::settings::stash_mut(|s| *s = Settings::default());
        super::super::settings::wire_at(&ui, None, dir.0.join("settings.json"));
        ui.set_text_overlay(true);
        ui.set_overlay_text("Li\u{202E}ve".into()); // typed, no Enter, no focus loss
        toggle(&ui, &r.ctx);
        fake::pump_until(|| ui.get_recording());
        assert_eq!(lock(&r.log)[0].0.overlay_text, "Live");
        assert_eq!(ui.get_overlay_text().as_str(), "Live");
        assert!(super::super::overlay::running(), "the text overlay runs while recording");
        stop_from(&ui, &r.ctx).unwrap();
        fake::pump_until(|| idle(&ui));
        assert!(!super::super::overlay::running(), "no overlay outlives the test");
    }

    #[test]
    fn typed_overlay_text_is_committed_for_agent_starts_too() {
        let _lang = test_support::lang_lock(); // `wire_at` applies a language (process-wide)
        let _o = test_support::overlay_lock();
        let _g = test_support::pump_lock();
        let (ui, dir) = game_app();
        let r = game_rig();
        super::super::settings::stash_mut(|s| *s = Settings::default());
        super::super::settings::wire_at(&ui, None, dir.0.join("settings.json"));
        ui.set_text_overlay(true);
        ui.set_overlay_text("Li\u{202E}ve".into());
        start_from(&ui, &r.ctx, Origin::Agent, None, None, None).unwrap();
        fake::pump_until(|| ui.get_recording());
        assert_eq!(lock(&r.log)[0].0.overlay_text, "Live");
        stop_from(&ui, &r.ctx).unwrap();
        fake::pump_until(|| idle(&ui));
        assert!(!super::super::overlay::running());
    }

    #[test]
    fn capture_end_continues_into_next_part() {
        let _g = test_support::pump_lock();
        let (ui, _dir) = game_app();
        let r = game_rig();
        *lock(&r.window) = Some(9);
        start_game(&ui, &r.ctx, fake::game_start(1)).unwrap();
        fake::pump_until(|| ui.get_recording());
        r.dead.store(true, SeqCst);
        tick(&ui, &r.ctx);
        fake::pump_until(|| lock(&r.log).len() == 2 && ui.get_recording() && !ui.get_busy());
        assert_eq!((r.stops.load(SeqCst), r.ctx.origin()), (1, Some(Origin::Game)));
        let g = r.ctx.game().unwrap();
        assert_eq!((g.part, g.hwnd), (2, 9));
        let log = lock(&r.log);
        assert_eq!(log[1].0.game.map(|g| g.hwnd), Some(9));
        assert!(file_name_of(&log[1].1).ends_with(" (2).mp4"), "{:?}", log[1].1);
        assert!(ui.get_status().to_string().contains("continuing in a new file"), "{}", ui.get_status());
    }

    fn window_rig(fw: source::FakeWin) -> (App, GameRig, fake::TempDir) {
        let (ui, dir) = game_app();
        *source::FAKE.lock().unwrap() = Some(fw);
        super::super::settings::stash_mut(|s| s.window_exe = Some("notepad.exe".into()));
        ui.set_record_mode(2);
        (ui, game_rig(), dir)
    }

    #[test]
    fn audio_mode_uses_audio_only_source_and_m4a_path() {
        let _g = test_support::pump_lock();
        let (ui, r, _d) = window_rig(source::FakeWin { window: None, alive: false, blocks: false });
        for engine in [0, 1] {
            ui.set_record_mode(5);
            ui.set_engine_index(engine);
            ui.set_audio_index(1); // system sound
            start_from(&ui, &r.ctx, Origin::User, None, None, None).unwrap();
            fake::pump_until(|| ui.get_recording());
            stop_from(&ui, &r.ctx).unwrap();
            fake::pump_until(|| idle(&ui));
        }
        *source::FAKE.lock().unwrap() = None;
        let log = lock(&r.log);
        assert_eq!(log.len(), 2);
        for (s, p) in log.iter() {
            assert_eq!((s.engine, &s.source), (EngineKind::Ffmpeg, &CaptureSource::AudioOnly));
            assert!(file_name_of(p).starts_with("audio_") && file_name_of(p).ends_with(".m4a"), "{p:?}");
            let a = recorder::engine::ffmpeg_args::build_args(s, recorder::engine::ffmpeg_args::Encoder::Software, true, p, &Default::default()).unwrap();
            assert!(!a.iter().any(|x| x == "0:v" || x == "-c:v") && a.iter().any(|x| x == "pipe:0"), "{a:?}");
        }
    }

    #[test]
    fn a_new_recording_starts_with_a_zero_meter() {
        let _g = test_support::pump_lock();
        let (ui, r, _d) = window_rig(source::FakeWin { window: None, alive: false, blocks: false });
        recorder::audio::meter::METER.update(0.9, 0.9);
        ui.set_record_mode(5);
        ui.set_audio_index(1);
        start_from(&ui, &r.ctx, Origin::User, None, None, None).unwrap();
        fake::pump_until(|| ui.get_recording());
        let peak = recorder::audio::meter::METER.take();
        *source::FAKE.lock().unwrap() = None;
        stop_from(&ui, &r.ctx).unwrap();
        fake::pump_until(|| idle(&ui));
        assert_eq!(peak, (0.0, 0.0));
    }

    #[test]
    fn eof_stops_with_window_closed_status() {
        let _g = test_support::pump_lock();
        let (ui, r, _d) = window_rig(source::FakeWin { window: Some(7), alive: false, blocks: false });
        start_from(&ui, &r.ctx, Origin::User, None, None, None).unwrap();
        fake::pump_until(|| ui.get_recording());
        assert_eq!(lock(&r.log)[0].0.source, CaptureSource::Window { hwnd: 7 });
        r.dead.store(true, SeqCst);
        tick(&ui, &r.ctx);
        fake::pump_until(|| idle(&ui));
        *source::FAKE.lock().unwrap() = None;
        assert_eq!(ui.get_status().as_str(), recorder::capture::windows::WINDOW_CLOSED);
        assert_eq!(r.stops.load(SeqCst), 1);
    }

    #[test]
    fn protected_window_warns_and_still_starts() {
        let _g = test_support::pump_lock();
        let (ui, r, _d) = window_rig(source::FakeWin { window: Some(7), alive: true, blocks: true });
        start_from(&ui, &r.ctx, Origin::User, None, None, None).unwrap();
        fake::pump_until(|| ui.get_recording());
        assert!(ui.get_status().contains(recorder::capture::windows::WINDOW_BLOCKS), "{}", ui.get_status());
        stop_from(&ui, &r.ctx).unwrap();
        fake::pump_until(|| idle(&ui));
        *source::FAKE.lock().unwrap() = None;
        assert_ne!(ui.get_status().as_str(), recorder::capture::windows::WINDOW_CLOSED, "window still there");
    }

    #[test]
    fn window_gone_shows_status_and_records_nothing() {
        let _g = test_support::pump_lock();
        let (ui, r, _d) = window_rig(source::FakeWin { window: None, alive: false, blocks: false });
        start_from(&ui, &r.ctx, Origin::User, None, None, None).unwrap();
        *source::FAKE.lock().unwrap() = None;
        assert_eq!(ui.get_status().as_str(), "Choose what to record first");
        assert!(!ui.get_recording() && !r.ctx.is_busy());
        assert!(lock(&r.log).is_empty());
        fake::pump_until(|| ui.get_picker_open());
    }

    #[test]
    fn capture_end_without_window_finishes_normally() {
        let _g = test_support::pump_lock();
        let (ui, _dir) = game_app();
        let r = game_rig();
        // the game still runs but shows no window, then: a window is found but the game is gone
        for (alive, win) in [(true, None), (false, Some(9))] {
            r.alive.store(alive, SeqCst);
            *lock(&r.window) = win;
            let before = lock(&r.log).len();
            start_game(&ui, &r.ctx, fake::game_start(1)).unwrap();
            fake::pump_until(|| ui.get_recording());
            r.dead.store(true, SeqCst);
            tick(&ui, &r.ctx);
            fake::pump_until(|| idle(&ui));
            assert_eq!(lock(&r.log).len(), before + 1, "no new file");
            assert_eq!((r.ctx.origin(), r.ctx.game()), (None, None));
        }
        assert_eq!(r.stops.load(SeqCst), 2);
    }

    #[test]
    fn continuation_stops_after_20_parts() {
        let _g = test_support::pump_lock();
        let (ui, _dir) = game_app();
        let r = game_rig();
        // every part sees a new window, so only the part cap ends the session
        let n = Arc::new(std::sync::atomic::AtomicIsize::new(100));
        r.ctx.set_game_hooks(GameHooks { window_finder: Arc::new(move |_| Some(fake::gw(n.fetch_add(1, SeqCst)))), alive: Arc::new(|_| true), ..fake::hooks() });
        r.dead_on_start.store(true, SeqCst);
        start_game(&ui, &r.ctx, fake::game_start(1)).unwrap();
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            test_support::pump();
            if ui.get_recording() && !ui.get_busy() {
                tick(&ui, &r.ctx);
            }
            if idle(&ui) && r.ctx.game().is_none() {
                break;
            }
            assert!(Instant::now() < end, "never ended: {} starts", lock(&r.log).len());
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(lock(&r.log).len(), 20, "part 21 must never start");
        assert_eq!(r.stops.load(SeqCst), 20);
    }

    #[test]
    fn user_stop_never_continues() {
        let _g = test_support::pump_lock();
        let (ui, _dir) = game_app();
        let r = game_rig();
        *lock(&r.window) = Some(9);
        start_game(&ui, &r.ctx, fake::game_start(1)).unwrap();
        fake::pump_until(|| ui.get_recording());
        r.dead.store(true, SeqCst);
        toggle(&ui, &r.ctx); // REC or F12, even when the capture happens to be dead as well
        fake::pump_until(|| idle(&ui));
        assert_eq!((lock(&r.log).len(), r.stops.load(SeqCst), r.ctx.game()), (1, 1, None));
    }

    fn hooks_with(alive: impl Fn(&[Stamp]) -> bool + Send + Sync + 'static, finder: impl Fn(&[Stamp]) -> Option<GameWin> + Send + Sync + 'static, min_part: Duration) -> GameHooks {
        GameHooks { alive: Arc::new(alive), window_finder: Arc::new(finder), min_part, ..fake::hooks() }
    }

    #[test]
    fn continuation_needs_the_window_owner_alive_not_a_surviving_launcher() {
        // the game (77) exited; its launcher (78) still runs and shows a window
        let h = hooks_with(|s| s.iter().any(|x| x.0 == 78), |s| s.iter().any(|x| x.0 == 78).then(|| GameWin { pid: 78, ..fake::gw(9) }), Duration::ZERO);
        assert_eq!(next_game_part(&h, fake::game_start(1), Duration::from_secs(60)), None, "only the window owner's own pid is asked");
        // the finder would offer a window of another pid of the game: not the same pid, no continuation
        let h = hooks_with(|_| true, |_| Some(GameWin { pid: 78, ..fake::gw(9) }), Duration::ZERO);
        assert_eq!(next_game_part(&h, fake::game_start(1), Duration::from_secs(60)), None, "another pid's window");
        let h = hooks_with(|_| false, |_| Some(fake::gw(9)), Duration::ZERO);
        assert_eq!(next_game_part(&h, fake::game_start(1), Duration::from_secs(60)), None, "owner gone");
        let h = hooks_with(|s| s == [(77, 1)], |s| (s == [(77, 1)]).then(|| fake::gw(9)), Duration::ZERO);
        let n = next_game_part(&h, fake::game_start(1), Duration::from_secs(60)).unwrap();
        assert_eq!((n.pid, n.hwnd, n.part), (77, 9, 2));
    }

    #[test]
    fn continuation_loop_guard_needs_three_seconds_and_a_new_window() {
        let h = hooks_with(|_| true, |_| Some(fake::gw(9)), MIN_PART);
        assert_eq!(next_game_part(&h, fake::game_start(1), Duration::from_millis(2999)), None, "died at once: a failure, not a window change");
        assert!(next_game_part(&h, fake::game_start(1), MIN_PART).is_some());
        let same = hooks_with(|_| true, |_| Some(fake::gw(5)), MIN_PART);
        assert_eq!(next_game_part(&same, fake::game_start(1), Duration::from_secs(60)), None, "the same window: the capture itself failed");
        assert_eq!(GameHooks::default().min_part, MIN_PART);
    }

    #[test]
    fn a_dead_window_never_starts_and_an_empty_output_is_deleted() {
        let _g = test_support::pump_lock();
        let (ui, dir) = game_app();
        let r = game_rig();
        r.ctx.set_game_hooks(GameHooks { window_facts: Arc::new(|_| None), ..fake::hooks() });
        start_game(&ui, &r.ctx, fake::game_start(1)).unwrap();
        fake::pump_until(|| idle(&ui) && ui.get_status().to_string() == WINDOW_GONE);
        assert_eq!((lock(&r.log).len(), r.ctx.game()), (0, None), "no engine start for a dead handle");
        // a capture that produced nothing leaves no 0-byte file behind
        let start: StartFn = Arc::new(|_, p| {
            std::fs::write(p, "").map_err(|e| e.to_string())?;
            Ok(Box::new(Flag(Arc::default(), Arc::default())) as Rec)
        });
        let ctx = Ctx::with_engine(start, |_| Ok(false));
        ctx.set_game_hooks(fake::hooks());
        start_game(&ui, &ctx, fake::game_start(1)).unwrap();
        fake::pump_until(|| ui.get_recording());
        stop_from(&ui, &ctx).unwrap();
        fake::pump_until(|| idle(&ui));
        let left: Vec<_> = std::fs::read_dir(&dir.0).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "mp4")).collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn the_updater_gate_is_asked_by_every_start() {
        let _g = test_support::pump_lock();
        let (ui, ctx, f) = fake::app();
        ctx.set_gate(|| Some("An update is installing"));
        assert_eq!(start_from(&ui, &ctx, Origin::User, None, None, None), Err("An update is installing".into()));
        toggle(&ui, &ctx); // REC and F12 take the same path
        assert_eq!(f.starts(), 0);
        assert_eq!(start_game(&ui, &ctx, fake::game_start(1)), Err("An update is installing".into()));
        assert_eq!((f.starts(), ctx.is_busy(), ui.get_busy()), (0, false, false), "refused before anything started");
        ctx.set_gate(|| None);
        start_from(&ui, &ctx, Origin::User, None, None, None).unwrap();
        fake::pump_until(|| ui.get_recording());
        assert_eq!(f.starts(), 1);
    }

    #[test]
    fn a_game_recording_is_refused_while_an_update_installs() {
        let _g = test_support::pump_lock();
        let (ui, ctx, f) = fake::app();
        super::super::update::set_pending_for_test(true);
        let r = start_game(&ui, &ctx, fake::game_start(1));
        super::super::update::set_pending_for_test(false);
        assert_eq!(r, Err(super::super::update::UPDATING.into()));
        assert_eq!((f.starts(), ctx.is_busy()), (0, false));
    }

    #[test]
    fn the_editor_opens_only_after_the_last_file() {
        assert!(opens_after_record(true, false));
        assert!(!opens_after_record(true, true), "a part that continues");
        assert!(!opens_after_record(false, false), "a failed save");
    }

    #[test]
    fn ctx_tracks_origin_and_deadline() {
        let ctx = Ctx::default();
        let t0 = Instant::now();
        assert_eq!(ctx.origin(), None);
        ctx.set_origin(Origin::Agent, Some(60), t0);
        assert_eq!(ctx.origin(), Some(Origin::Agent));
        assert!(ctx.max_reached(t0 + Duration::from_secs(61)));
        assert!(!ctx.max_reached(t0 + Duration::from_secs(59)));
        ctx.set_origin(Origin::User, None, t0);
        assert!(!ctx.max_reached(t0 + Duration::from_secs(1_000_000)), "no max_seconds, no deadline");
        ctx.clear_origin();
        assert_eq!(ctx.origin(), None);
    }

    #[test]
    fn rec_button_records_as_user_and_stop_clears_origin() {
        let _g = test_support::pump_lock();
        let (ui, ctx, f) = fake::app();
        toggle(&ui, &ctx);
        fake::pump_until(|| ui.get_recording());
        assert_eq!(ctx.origin(), Some(Origin::User));
        assert_eq!(f.starts(), 1);
        toggle(&ui, &ctx);
        fake::pump_until(|| !ui.get_recording() && !ui.get_busy());
        assert_eq!((ctx.origin(), f.stops()), (None, 1));
    }

    #[test]
    fn max_seconds_stops_through_the_normal_stop_path() {
        let _g = test_support::pump_lock();
        let (ui, ctx, f) = fake::app();
        start_from(&ui, &ctx, Origin::Agent, None, Some(0), None).unwrap();
        fake::pump_until(|| ui.get_recording());
        tick(&ui, &ctx);
        fake::pump_until(|| !ui.get_recording() && !ui.get_busy());
        assert_eq!(f.stops(), 1);
        assert_eq!(ctx.origin(), None);
    }

    #[test]
    fn rec_f12_and_agent_start_refuse_while_an_update_installs() {
        let _g = test_support::pump_lock();
        let (ui, ctx, f) = fake::app();
        super::super::update::set_pending_for_test(true);
        toggle(&ui, &ctx); // REC button and F12
        assert_eq!(ui.get_status().as_str(), super::super::update::UPDATING);
        assert_eq!(start_from(&ui, &ctx, Origin::Agent, None, None, None), Err(super::super::update::UPDATING.into()));
        assert!(!ctx.is_busy() && !ui.get_busy() && f.starts() == 0);
        super::super::update::set_pending_for_test(false);
        toggle(&ui, &ctx);
        fake::pump_until(|| ui.get_recording());
        toggle(&ui, &ctx);
        fake::pump_until(|| !ui.get_recording() && !ui.get_busy());
    }

    #[test]
    fn stop_from_while_idle_touches_nothing() {
        let (ui, ctx, f) = fake::app();
        assert_eq!(stop_from(&ui, &ctx), Err(NOT_RECORDING.into()));
        assert!(!ctx.is_busy() && !ui.get_busy());
        assert_eq!(f.stops(), 0);
    }

    #[test]
    fn stop_status_cases() {
        let p = Path::new("a.mp4");
        assert_eq!(stop_status(&Ok(()), p, Some(2_000_000)), "Saved a.mp4 (2.0 MB)");
        let err: Result<(), String> = Err("ffmpeg exited with 1".into());
        assert_eq!(stop_status(&err, p, Some(10)), "Saved a.mp4 (ended early: ffmpeg exited with 1)");
        assert_eq!(stop_status(&err, p, Some(0)), "ffmpeg exited with 1");
        assert_eq!(stop_status(&err, p, None), "ffmpeg exited with 1");
    }
}
