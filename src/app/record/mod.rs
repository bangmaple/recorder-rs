//! The recording rules and workflow, shared by the front ends. A front end implements `Host`; the capture runs on
//! worker threads, which hand their results back to the UI thread through `Host::post`.

pub mod game;
#[doc(hidden)]
pub mod testkit;

use crate::app::indicator::{self, StripFor};
use crate::audio::capture::MIC_FALLBACK_NOTE;
use self::game::{drop_empty, next_game_part, GameHooks, GameStart};
use crate::app::settings::effective_dir;
use crate::app::source::{apply_origin_rules, audio_note, end_note, resolve, with_dropped, Need, SourceSys};
pub use crate::control::policy::Origin;
use crate::control::{Reply, Response, BUSY};
use crate::engine::{self, CaptureSource, Recorder};
use crate::games::record::{cap_size, game_file_name, FULLSCREEN_WARNING};
use crate::games::GameKey;
use crate::settings::{ensure_output_dir, file_name_for, AfterRecord, AudioSource, Codec, Engine as EngineKind, GameCapture, Settings};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

pub const NOT_RECORDING: &str = "Not recording"; // tr

/// Work for the UI thread.
pub type Job = Box<dyn FnOnce(&dyn Host) + Send>;
/// Queues a `Job` on the UI thread; false: the UI is gone.
pub type Post = Arc<dyn Fn(Job) -> bool + Send + Sync>;
/// Saves the settings at the start of a recording (`Host::persist`; tests write nothing).
pub type PersistFn = fn(&dyn Host) -> Result<bool, String>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FinishedKind {
    Screen,
    Meeting,
    Game,
}

/// A recording of the user's that has just been saved.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FinishedRec {
    pub path: PathBuf,
    pub kind: FinishedKind,
    /// Why the file is not the whole recording: the capture ended early, or it stayed in parts.
    pub warning: Option<String>,
}

/// What the recording workflow asks of the front end. Every method is called on the UI thread.
pub trait Host {
    fn post(&self) -> Post;
    fn recording(&self) -> bool;
    fn set_recording(&self, v: bool);
    /// A start, stop or part switch is in flight (`set_busy`).
    fn busy(&self) -> bool;
    fn set_busy(&self, v: bool);
    fn set_paused(&self, v: bool);
    fn record_mode(&self) -> i32;
    /// Audio meter levels; None hides the meter.
    fn set_meter(&self, levels: Option<(f32, f32)>);
    fn set_elapsed(&self, s: String);
    fn set_file_size(&self, s: String);
    fn set_recording_name(&self, s: String);
    fn set_encoder_line(&self, s: String);
    fn set_status(&self, s: String);
    fn settings(&self) -> Settings;
    fn persist(&self) -> Result<bool, String>;
    /// Overlay text typed but not committed yet becomes part of the settings.
    fn commit_overlay_text(&self);
    fn source_sys(&self) -> &'static (dyn SourceSys + Sync);
    /// The status note at start; runs on the start worker.
    fn start_note(&self) -> fn(&CaptureSource) -> Option<String>;
    fn target_alive(&self, src: &CaptureSource) -> bool;

    /// Why no recording may start now (an update installs).
    fn start_blocked(&self) -> Option<&'static str> {
        None
    }
    fn open_device(&self) {}
    fn open_games(&self) {}
    fn open_picker(&self) {}
    fn open_area_selector(&self, _ctx: &Ctx) {}
    fn cancel_art_sync(&self) {}
    fn games_changed(&self, _key: Option<GameKey>) {}
    fn indicator_shown(&self) -> bool {
        false
    }
    /// False where the front end has no strip at all: there a meeting recording starts from the user's own Record
    /// (never by itself).
    fn strip_required(&self) -> bool {
        true
    }
    fn hide_indicator(&self) {}
    /// True when nobody can see this PC's screen (locked session): no phone or agent recording starts or goes on.
    fn session_locked(&self) -> bool {
        false
    }
    /// Called before a recording a phone (`Origin::Remote`) or an agent starts: `Err` refuses the start. A front end
    /// that does not override it has no way to show a phone's start, so it refuses those.
    fn show_start_indicator(&self, origin: Origin, _ctx: &Ctx) -> Result<(), String> {
        match origin {
            Origin::Remote => Err(crate::i18n::tr(NO_REMOTE_STRIP).into_owned()),
            _ => Ok(()),
        }
    }
    fn tick_indicator(&self, _secs: u64, _paused: bool) {}
    fn close_capture_warning(&self) {}
    fn hook_started(&self, _s: &Settings, _origin: Origin) {}
    fn hook_paused(&self) {}
    fn hook_resumed(&self) {}
    fn hook_stopped(&self) {}
    fn set_active_video(&self, _p: Option<PathBuf>) {}
    fn refresh_videos(&self, _select: Option<PathBuf>) {}
    fn refresh_display(&self) {}
    fn enqueue_transcript(&self, _p: PathBuf) {}
    fn poll_transcript(&self) {}
    fn after_record(&self, _action: AfterRecord, _path: PathBuf, _saved: String) {}
    /// Once per saved recording (the last file of a game session); never for an agent's.
    fn finished(&self, _f: FinishedRec) {}
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) type Rec = Box<dyn Recorder>;
/// Starts the capture (the real engine, or a fake in tests).
pub type StartFn = Arc<dyn Fn(&Settings, &Path) -> Result<Rec, String> + Send + Sync>;
/// Answers the agent request that started or stopped the recording in flight.
pub type ReplyFn = Box<dyn FnOnce(Reply) + Send>;

/// Runs on the UI thread when a start has landed (origin set), only for a meeting recording; dropped otherwise.
pub type Landed = Box<dyn FnOnce(&dyn Host, &Ctx) + Send>;

const CONTINUING: &str = "Game window changed — continuing in a new file"; // tr
/// Why a game window that no longer exists is not recorded.
pub const WINDOW_GONE: &str = "The game window is gone"; // tr
pub const NO_REMOTE_STRIP: &str = "A phone can only start a recording where the recording strip is available"; // tr
pub const PC_LOCKED: &str = "This PC is locked: a phone or an agent cannot record while its screen is hidden"; // tr

/// `busy` gates the UI (cleared on the UI thread); `working` marks a live worker so shutdown can wait for it.
#[derive(Clone)]
#[allow(clippy::type_complexity, reason = "boxed or Arc callback types, used once each")]
pub struct Ctx {
    rec: Arc<Mutex<Option<Rec>>>,
    busy: Arc<AtomicBool>,
    working: Arc<AtomicBool>,
    /// A pause/resume part switch is in flight (only `pause_toggle` sets it); an indicator Stop is queued meanwhile.
    switching: Arc<AtomicBool>,
    session: Arc<Mutex<Option<(Instant, PathBuf)>>>,
    /// The paired phone's name for the strip of the start in flight.
    strip_name: Arc<Mutex<String>>,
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
    /// The source of the running recording, for `source::end_note`.
    source: Arc<Mutex<Option<CaptureSource>>>,
    /// The running recording started on the default microphone because the saved one was missing.
    mic_lost: Arc<AtomicBool>,
    start: StartFn,
    persist: PersistFn,
}

impl Default for Ctx {
    fn default() -> Self {
        Ctx::with_engine(Arc::new(engine::start), |h| h.persist())
    }
}

impl Ctx {
    pub fn with_engine(start: StartFn, persist: PersistFn) -> Self {
        Ctx {
            rec: Default::default(),
            busy: Default::default(),
            working: Default::default(),
            switching: Default::default(),
            session: Default::default(),
            strip_name: Default::default(),
            origin: Default::default(),
            reply: Default::default(),
            stop_requested: Default::default(),
            epoch: Default::default(),
            on_landed: Default::default(),
            game: Default::default(),
            hooks: Default::default(),
            gate: Arc::new(Mutex::new(|| None)),
            pause: Default::default(),
            source: Default::default(),
            mic_lost: Default::default(),
            start,
            persist,
        }
    }

    #[doc(hidden)]
    pub fn stop_requested(&self, on: Option<bool>) -> bool {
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

    #[doc(hidden)]
    pub fn set_game_hooks(&self, h: GameHooks) {
        *lock(&self.hooks) = h;
    }

    #[doc(hidden)]
    pub fn set_gate(&self, g: fn() -> Option<&'static str>) {
        *lock(&self.gate) = g;
    }

    /// Names the phone whose start comes next.
    pub fn set_strip_name(&self, name: String) {
        *lock(&self.strip_name) = name;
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
    #[doc(hidden)]
    pub fn land(&self, h: &dyn Host) {
        let f = lock(&self.on_landed).take();
        if let Some(f) = f {
            f(h, self);
        }
    }

    #[doc(hidden)]
    pub fn has_landed(&self) -> bool {
        lock(&self.on_landed).is_some()
    }

    pub fn next_epoch(&self) -> u64 {
        self.epoch.fetch_add(1, SeqCst) + 1
    }

    pub fn epoch(&self) -> u64 {
        self.epoch.load(SeqCst)
    }

    /// A pause/resume part switch is in flight.
    #[doc(hidden)]
    pub fn switching(&self) -> bool {
        self.switching.load(SeqCst)
    }

    /// Lands a stop of a recording of `src` at `path`, as the stop worker would (front-end tests).
    #[doc(hidden)]
    pub fn finish_stop_for_test(&self, h: &dyn Host, path: PathBuf, src: Option<CaptureSource>, dropped: bool, warning: Option<String>) {
        *lock(&self.session) = Some((Instant::now(), path));
        *lock(&self.source) = src;
        finish_stop(h.post(), self.clone(), Ok(()), None, dropped, false, warning);
    }

    /// Recorded seconds of the running recording without its pauses, 0 when idle.
    pub fn recorded_secs(&self) -> u64 {
        let pause = *lock(&self.pause);
        lock(&self.session).as_ref().map_or(0, |(start, _)| elapsed_excluding(start.elapsed(), pause, Instant::now()).as_secs())
    }

    pub fn max_reached(&self, now: Instant) -> bool {
        lock(&self.origin).is_some_and(|(_, d)| d.is_some_and(|d| now >= d))
    }

    /// Saves the live settings through the same path REC uses (a no-op writer in tests).
    pub fn persist(&self, h: &dyn Host) -> Result<bool, String> {
        (self.persist)(h)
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
    pub fn shutdown(&self, h: &dyn Host) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.working.load(SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        h.hide_indicator();
        let rec = lock(&self.rec).take();
        if let Some(rec) = rec {
            let _ = rec.stop();
        }
    }
}

/// Pause button and Shift+F12: ends the running part (or starts the next) on a worker; refused while busy and for
/// agent or game recordings. A stop asked for meanwhile is applied when the switch lands.
pub fn pause_toggle(h: &dyn Host, c: &Ctx) -> Result<(), String> {
    if !h.recording() {
        return Err(NOT_RECORDING.into());
    }
    // fail closed: a recording whose starter is unknown might be an agent's
    if let Err(why) = c.origin().map_or(Err(crate::control::policy::UNKNOWN_NO_PAUSE), crate::control::policy::can_pause) {
        let e = crate::i18n::tr_known(why).into_owned();
        h.set_status(e.clone());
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
    h.set_busy(true);
    c.working.store(true, SeqCst);
    let (post, c) = (h.post(), c.clone());
    c.switching.store(true, SeqCst);
    std::thread::spawn(move || {
        let _clear = ClearOnDrop(c.switching.clone()); // also on a panic
        let r = if resume { rec.resume() } else { rec.pause() };
        *lock(&c.rec) = Some(rec);
        c.working.store(false, SeqCst);
        let _ = post(Box::new(move |h| {
            c.busy.store(false, SeqCst);
            h.set_busy(false);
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
                    h.set_paused(!resume);
                    if resume { h.hook_resumed() } else { h.hook_paused() }
                    h.set_status(if resume { crate::i18n::tr("Recording resumed") } else { crate::i18n::tr("Paused") }.into_owned());
                }
                Err(e) => h.set_status(e),
            }
            if c.stop_requested.swap(false, SeqCst) {
                let _ = stop_from(h, &c);
            }
        }));
    });
    Ok(())
}

/// Status after the Select screen button: the portal's own words when it failed or was cancelled.
#[cfg(target_os = "linux")]
fn select_status(res: &Result<(), String>) -> String {
    match res {
        Ok(()) => crate::i18n::tr(SCREEN_SELECTED).into_owned(),
        Err(e) => e.clone(),
    }
}

#[cfg(target_os = "linux")]
pub const SCREEN_SELECTED: &str = "Screen chosen. Recordings reuse it and will not ask again"; // tr

/// The Select screen button (Wayland): shows the portal's picker once so that later recordings reuse the answer. `authorize`
/// blocks until the user answers, so it runs on a worker; the busy flag keeps REC from starting meanwhile.
#[cfg(target_os = "linux")]
pub fn select_screen(h: &dyn Host, c: &Ctx, authorize: fn() -> Result<(), String>) {
    if h.recording() || c.busy.swap(true, SeqCst) {
        return;
    }
    h.set_busy(true);
    h.set_status("Choose the screen in the dialog of your desktop…".into()); // tr
    let (post, c) = (h.post(), c.clone());
    std::thread::spawn(move || {
        let res = authorize();
        let _ = post(Box::new(move |h| {
            c.busy.store(false, SeqCst);
            h.set_busy(false);
            h.set_status(select_status(&res));
        }));
    });
}

/// Clears the flag when dropped (every exit path of a worker, panics included).
struct ClearOnDrop(Arc<AtomicBool>);
impl Drop for ClearOnDrop {
    fn drop(&mut self) {
        self.0.store(false, SeqCst);
    }
}

/// Startup: parts left by a crash or a kill while paused become visible files (worker thread; one folder, bounded).
/// Only the first instance sweeps: a second one would rename the parts of the first one's paused recording.
pub fn sweep_on_start(h: &dyn Host) {
    if !crate::platform::single_instance::lock(crate::platform::single_instance::PARTS_SWEEP) {
        return;
    }
    let dirs = sweep_dirs(h.settings().output_dir);
    let post = h.post();
    std::thread::spawn(move || {
        let n: usize = dirs.iter().map(|d| engine::segments::sweep_orphans(d).len()).sum();
        if n > 0 {
            let _ = post(Box::new(move |h| {
                h.set_status(crate::i18n::trf("Recovered {0} parts of an interrupted recording", &[&n]));
                h.refresh_videos(None);
            }));
        }
    });
}

/// `path` for one recording, or `<stem> (n).<ext>`: the engines overwrite what is there (ffmpeg -y), and file names
/// only go to the second. The name is also locked for the life of the process, because another instance (or the other
/// app) can pick it before either has made its file.
fn claim_output(path: PathBuf) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let ext = path.extension().unwrap_or_default().to_string_lossy().into_owned();
    // `(2)` upwards, as screenshots are numbered
    let numbered = |n: u32| if n == 1 { path.clone() } else { path.with_file_name(format!("{stem} ({n}).{ext}")) };
    let free = || (1..1000).map(numbered).filter(|p| !p.exists());
    let locked = |p: &PathBuf| {
        let real = p.parent().and_then(|d| std::fs::canonicalize(d).ok()).zip(p.file_name()).map_or_else(|| p.clone(), |(d, n)| d.join(n));
        let key = real.to_string_lossy();
        // Windows names ignore case
        let key = if cfg!(windows) { key.to_lowercase() } else { key.into_owned() };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hash::hash(&key, &mut h);
        crate::platform::single_instance::lock(&format!("Local\\recorder-rs-out-{:016x}", std::hash::Hasher::finish(&h)))
    };
    // no lock can be taken at all (no private runtime folder): the existing files still decide
    free().take(20).find(locked).or_else(|| free().next()).unwrap_or(path.clone())
}

#[doc(hidden)]
pub fn file_name_of(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// REC button and F12: always a user recording.
pub fn toggle(h: &dyn Host, c: &Ctx) {
    if lock(&c.rec).is_some() {
        let _ = stop_from(h, c);
    } else {
        let _ = start_from(h, c, Origin::User, None, None, None);
    }
}

/// Spawns the start worker; `finish_start` records `origin` in the UI step that sets recording=true.
/// `audio` overrides the saved audio source and `loopback_pid` limits system sound to one process tree, for this
/// recording only (never saved).
pub fn start_from(
    h: &dyn Host,
    c: &Ctx,
    origin: Origin,
    audio: Option<AudioSource>,
    max_seconds: Option<u32>,
    loopback_pid: Option<u32>,
) -> Result<(), String> {
    h.commit_overlay_text(); // text typed but not yet committed (no Enter, no focus loss) is part of this recording, whoever starts it
    if let Some(m) = h.start_blocked() {
        h.set_status(m.into());
        return Err(m.into());
    }
    if origin == Origin::Meeting && h.strip_required() && !h.indicator_shown() {
        return Err("A meeting recording needs its indicator".into()); // tr
    }
    let start_note = h.start_note();
    start_with(
        h,
        c,
        origin,
        max_seconds,
        None,
        Box::new(move |s| {
            if let Some(a) = audio {
                s.audio = a;
            }
            s.loopback_pid = loopback_pid;
            Ok((s.output_dir.join(file_name_for(s.record_mode, SystemTime::now())), start_note(&s.source)))
        }),
    )
}

/// Record the game window (UI thread). The settings, the capture probe and the file name are made on the start worker.
pub fn start_game(host: &dyn Host, c: &Ctx, g: GameStart) -> Result<(), String> {
    let h = c.hooks();
    let g2 = g.clone();
    start_with(
        host,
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

fn start_with(h: &dyn Host, c: &Ctx, origin: Origin, max_seconds: Option<u32>, game: Option<GameStart>, prepare: Prepare) -> Result<(), String> {
    let gate = *lock(&c.gate);
    if let Some(why) = gate().or_else(|| h.start_blocked()) {
        return Err(why.into());
    }
    // the lock screen hides the strip
    if matches!(origin, Origin::Remote | Origin::Agent) && h.session_locked() {
        let e = crate::i18n::tr(PC_LOCKED).into_owned();
        h.set_status(e.clone());
        return Err(e);
    }
    if c.busy.swap(true, SeqCst) {
        return Err(BUSY.into());
    }
    if lock(&c.rec).is_some() {
        c.busy.store(false, SeqCst);
        return Err(BUSY.into());
    }
    // nothing a phone or an agent starts is invisible on this PC: the strip is up first, or there is no recording.
    // After the busy checks, so a refused request never replaces or removes another recording's strip.
    if let Err(e) = h.show_start_indicator(origin, c) {
        c.busy.store(false, SeqCst);
        h.set_status(e.clone());
        return Err(e);
    }
    // origin rules first (agents and meetings: Fullscreen, no camera), then the user's mode
    let mut s = h.settings();
    apply_origin_rules(&mut s, origin);
    if origin == Origin::User {
        let need = resolve(s.record_mode, &s, h.source_sys());
        match need.clone() {
            Need::Ready(src) => {
                if let Some(n) = audio_note(&s, h.source_sys()) {
                    h.set_status(n.to_string());
                }
                // only the ffmpeg engine takes AudioOnly (the native one records Fullscreen only)
                if src == CaptureSource::AudioOnly {
                    s.engine = EngineKind::Ffmpeg;
                }
                s.source = src
            }
            Need::Refuse(t) => {
                c.busy.store(false, SeqCst);
                h.set_status(t.clone());
                return Err(t);
            }
            // the selector, picker, device dialog and Games page arrive with their tasks. This User branch is reached by
            // `toggle` (REC button, hotkey, tray), which never registers a reply slot (only mcp.rs does, for Agent, which
            // records Fullscreen), so `answer` is a no-op today and keeps a future caller from hanging.
            Need::OpenDevice => {
                c.busy.store(false, SeqCst);
                h.set_status(crate::i18n::tr("Choose a capture device first").into_owned());
                h.open_device();
                c.answer(Err("Choose what to record first".into())); // tr
                return Ok(());
            }
            Need::OpenGames => {
                c.busy.store(false, SeqCst);
                c.answer(Err("Choose what to record first".into())); // tr
                h.open_games();
                return Ok(());
            }
            need @ (Need::OpenSelector | Need::OpenPicker) => {
                c.busy.store(false, SeqCst);
                h.set_status(crate::i18n::tr("Choose what to record first").into_owned());
                if need == Need::OpenPicker {
                    h.open_picker();
                }
                c.answer(Err("Choose what to record first".into())); // tr
                h.set_status(crate::i18n::tr("Choose what to record first").into_owned());
                if need == Need::OpenSelector {
                    h.open_area_selector(c);
                }
                return Ok(());
            }
        }
    }
    c.stop_requested.store(false, SeqCst);
    crate::audio::meter::METER.take(); // a stale peak from the last recording must not show
    // a running art sync must not compete with the recording
    h.cancel_art_sync();
    *lock(&c.game) = game;
    h.set_busy(true);
    let post = h.post();
    let c = c.clone();
    c.working.store(true, SeqCst);
    h.set_status(crate::i18n::tr("Starting…").into_owned());
    if let Err(e) = c.persist(h) {
        eprintln!("{e}"); // not fatal for recording; the same save is retried on the next change and at exit
    }
    s.output_dir = effective_dir(s.output_dir);
    let src = s.source.clone();
    std::thread::spawn(move || {
        let res = ensure_output_dir(&s.output_dir)
            .and_then(|_| {
                let (path, note) = prepare(&mut s)?;
                let path = claim_output(path);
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
        finish_start(post, c, res, origin, max_seconds, src);
    });
    Ok(())
}

/// The `show_start_indicator` of a front end with a strip window: puts the strip up (`on_stop` is its Stop button) and
/// notifies. `has_strip` false: a phone is refused, an agent (whose start was allowed by a click) gets the notification,
/// except on Linux, where it is refused too.
pub fn unattended_indicator(origin: Origin, c: &Ctx, has_strip: bool, on_stop: indicator::Stop, notify: fn(&str, &str)) -> Result<(), String> {
    let what = match origin {
        Origin::Remote => StripFor::Remote(lock(&c.strip_name).clone()),
        Origin::Agent => StripFor::Agent,
        _ => return Ok(()),
    };
    if has_strip {
        indicator::show(what.clone(), on_stop)?;
    } else if origin == Origin::Remote || cfg!(target_os = "linux") {
        // on Linux an agent's recording must not be invisible either
        return Err(crate::i18n::tr(NO_REMOTE_STRIP).into_owned());
    }
    notify(&indicator::indicator_text(0, &what, false).0, "");
    Ok(())
}

/// Stop from the indicator: a stop that arrives while the start is still in flight is kept and applied when it lands.
pub fn stop_when_ready(h: &dyn Host, c: &Ctx) {
    if stop_from(h, c).is_err_and(|e| e == BUSY) && (!h.recording() || c.switching.load(SeqCst)) {
        c.stop_requested.store(true, SeqCst);
        h.set_status(crate::i18n::tr("Starting… Stop will apply when ready").into_owned());
    }
}

/// Spawns the stop worker; `Err(NOT_RECORDING)` (nothing touched) when no capture runs.
pub fn stop_from(h: &dyn Host, c: &Ctx) -> Result<(), String> {
    stop_inner(h, c, false)
}

/// `capture_ended`: the capture died by itself (not a user stop), so a game recording may continue in a new file.
fn stop_inner(h: &dyn Host, c: &Ctx, capture_ended: bool) -> Result<(), String> {
    if c.busy.swap(true, SeqCst) {
        return Err(BUSY.into());
    }
    let Some(rec) = lock(&c.rec).take() else {
        c.busy.store(false, SeqCst);
        return Err(NOT_RECORDING.into());
    };
    h.set_busy(true);
    let post = h.post();
    let c = c.clone();
    c.working.store(true, SeqCst);
    h.set_status(crate::i18n::tr("Saving…").into_owned());
    let game = (c.origin() == Some(Origin::Game)).then(|| c.game()).flatten();
    let (ran, path) = lock(&c.session).as_ref().map(|(t, p)| (t.elapsed(), p.clone())).unzip();
    let (dropped, lagged) = (rec.dropped_flag(), rec.lag_flag());
    let warning = rec.warning_slot();
    std::thread::spawn(move || {
        let res = rec.stop();
        let dropped = dropped.is_some_and(|d| d.load(SeqCst));
        let lagged = lagged.is_some_and(|d| d.load(SeqCst));
        // the process snapshot and window enumeration of the next part stay off the UI thread
        let next = game.as_ref().filter(|_| capture_ended).and_then(|g| next_game_part(&c.hooks(), g.clone(), ran.unwrap_or_default()));
        if game.is_some() {
            drop_empty(path.as_deref());
        }
        c.working.store(false, SeqCst);
        let warning = warning.and_then(|w| w.lock().unwrap_or_else(|e| e.into_inner()).take());
        finish_stop(post, c, res, next, dropped, lagged, warning);
    });
    Ok(())
}

fn finish_start(post: Post, c: Ctx, res: Result<(PathBuf, String), String>, origin: Origin, max_seconds: Option<u32>, src: CaptureSource) {
    let _ = post(Box::new(move |h| {
        c.busy.store(false, SeqCst);
        h.set_busy(false);
        match res {
            Ok((path, info)) => {
                let name = file_name_of(&path);
                *lock(&c.session) = Some((Instant::now(), path.clone()));
                *lock(&c.pause) = Default::default();
                c.mic_lost.store(info.contains(&*crate::i18n::tr(MIC_FALLBACK_NOTE)), SeqCst);
                h.set_paused(false);
                h.set_active_video(Some(path.clone()));
                h.set_recording_name(name.clone());
                h.set_elapsed("00:00:00".into());
                h.set_file_size("0.0".into());
                c.set_origin(origin, max_seconds, Instant::now());
                let landed = lock(&c.on_landed).take();
                if let (Origin::Meeting, Some(f)) = (origin, landed) {
                    f(h, &c);
                }
                h.set_recording(true);
                h.refresh_display();
                // the name only: the folder pushed the encoder and capture notes off the status line
                h.set_status(crate::i18n::trf("Recording {0} · {1}", &[&name, &info]));
                h.set_encoder_line(info);
                h.hook_started(&Settings { source: src.clone(), ..h.settings() }, origin);
                *lock(&c.source) = Some(src);
                c.answer(Ok(Response::Started { name }));
                sync_games(h, &c);
                if c.stop_requested.swap(false, SeqCst) {
                    let _ = stop_from(h, &c);
                }
            }
            Err(e) => {
                c.stop_requested.store(false, SeqCst);
                lock(&c.game).take();
                sync_games(h, &c);
                lock(&c.on_landed).take();
                if matches!(origin, Origin::Meeting | Origin::Remote | Origin::Agent) {
                    h.hide_indicator();
                }
                h.set_status(e.clone());
                c.answer(Err(e));
            }
        }
    }));
}

/// The Games page shows REC on the game being recorded and polls no processes meanwhile.
fn sync_games(h: &dyn Host, c: &Ctx) {
    h.games_changed(c.game().and_then(|g| GameKey::parse(&g.key)));
}

fn finish_stop(post: Post, c: Ctx, res: Result<(), String>, next: Option<GameStart>, dropped: bool, lagged: bool, warning: Option<String>) {
    let _ = post(Box::new(move |h| {
        h.hook_stopped();
        h.hide_indicator();
        h.close_capture_warning();
        c.stop_requested.store(false, SeqCst);
        c.busy.store(false, SeqCst);
        h.set_busy(false);
        h.set_recording(false);
        h.set_paused(false);
        *lock(&c.pause) = Default::default();
        h.set_recording_name(String::new());
        h.set_active_video(None);
        let origin = c.origin();
        c.clear_origin();
        if next.is_none() {
            lock(&c.game).take();
        }
        let session = lock(&c.session).take();
        let Some((_, path)) = session else {
            sync_games(h, &c);
            match res {
                Err(e) => {
                    h.set_status(e.clone());
                    c.answer(Err(e));
                }
                Ok(()) => c.answer(Err(NOT_RECORDING.into())),
            }
            return;
        };
        let len = std::fs::metadata(&path).ok().map(|m| m.len());
        let status = stop_status(&res, &path, len);
        let src = lock(&c.source).take();
        let note = src.as_ref().and_then(|src| end_note(src, h.target_alive(src)));
        let shown = note.map_or_else(|| status.clone(), String::from);
        let shown = with_dropped(shown, src.as_ref(), dropped);
        let shown = if lagged { format!("{shown} · {}", crate::i18n::tr(crate::engine::ffmpeg::FELL_BEHIND)) } else { shown };
        // the engine adds the note to its warning when the mic was lost during a pause; that alone is not "in parts"
        let mic_note = crate::i18n::tr(MIC_FALLBACK_NOTE);
        let (warning, lost_later) = match warning {
            Some(w) => match w.strip_suffix(&*mic_note) {
                Some(rest) => (Some(rest.trim_end_matches(" · ").to_string()).filter(|r| !r.is_empty()), true),
                None => (Some(w), false),
            },
            None => (None, false),
        };
        let mic_lost = c.mic_lost.swap(false, SeqCst) || lost_later;
        // a failed join: every part is saved; the editor/player get part 1, a transcript of part 1 alone would mislead
        // a share the system stopped is one whole file: its note is the stop reason, not a part split
        // only a screen share (Linux portal, macOS) can end by itself
        #[cfg(unix)]
        let ended_early = warning.as_deref() == Some(&*crate::i18n::tr(crate::engine::frame_capture::STREAM_ENDED));
        #[cfg(not(unix))]
        let ended_early = false;
        let shown = match &warning {
            Some(w) if h.settings().auto_transcript && ended_early => format!("{shown} · {w} · {}", crate::i18n::tr("Transcript skipped: the capture ended early")),
            Some(w) if h.settings().auto_transcript => format!("{shown} · {w} · {}", crate::i18n::tr("Transcript skipped: the recording is in parts")),
            Some(w) => format!("{shown} · {w}"),
            None => shown,
        };
        let shown = if lost_later { format!("{shown} · {mic_note}") } else { shown };
        h.set_status(shown);
        let usable = res.is_ok() || len.is_some_and(|n| n > 0);
        c.answer(if usable { Ok(Response::Stopped { name: file_name_of(&path) }) } else { Err(status) });
        if len.is_some_and(|n| n > 0) {
            h.refresh_videos(Some(path.clone()));
        }
        if res.is_ok() && warning.is_none() && len.is_some_and(|n| n > 0) && h.settings().auto_transcript {
            h.enqueue_transcript(path.clone());
        }
        // also after a capture that ended badly: a file the user can use is never silent
        if next.is_none() && !matches!(origin, Some(Origin::Agent | Origin::Remote)) && len.is_some_and(|n| n > 0) {
            let kind = match origin {
                Some(Origin::Meeting) => FinishedKind::Meeting,
                Some(Origin::Game) => FinishedKind::Game,
                _ => FinishedKind::Screen,
            };
            let problem = warning.clone().or_else(|| res.clone().err());
            let warning = match (problem, mic_lost) {
                (Some(p), true) => Some(format!("{p} · {mic_note}")),
                (None, true) => Some(mic_note.to_string()),
                (problem, false) => problem,
            };
            h.finished(FinishedRec { path: path.clone(), kind, warning });
        }
        // only the last file of a game session opens the editor or plays
        if opens_after_record(res.is_ok(), next.is_some()) {
            let saved = stop_status(&res, &path, len);
            h.after_record(after_action(origin, &h.settings()), path, saved);
        }
        if let Some(g) = next {
            if let Err(e) = start_game(h, &c, g) {
                lock(&c.game).take();
                h.set_status(e);
            }
        }
        sync_games(h, &c);
    }));
}

/// The 500 ms tick: dead captures, `max_seconds`, the meter, the elapsed time and the file size.
pub fn tick(h: &dyn Host, c: &Ctx) {
    h.poll_transcript();
    // Capture died by itself (ffmpeg exited, native worker ended): take the normal stop path so the reason is shown.
    if lock(&c.rec).as_ref().is_some_and(|r| !r.alive()) {
        // a game window that closed or changed may continue in a new file; any other capture just stops
        let _ = stop_inner(h, c, c.origin() == Some(Origin::Game));
        return;
    }
    // the PC was locked under a phone's or an agent's recording: the strip cannot be seen, so it ends (and is saved)
    if h.recording() && matches!(c.origin(), Some(Origin::Agent | Origin::Remote)) && h.session_locked() {
        stop_when_ready(h, c);
        return;
    }
    // `max_seconds` reached: the normal stop path, as if the user pressed REC.
    if h.recording() && c.max_reached(Instant::now()) {
        let _ = stop_from(h, c);
        return;
    }
    let levels = crate::audio::meter::METER.take();
    h.set_meter((h.recording() && h.record_mode() == 5).then_some(levels));
    let pause = *lock(&c.pause);
    if let Some((start, path)) = lock(&c.session).as_ref() {
        let s = elapsed_excluding(start.elapsed(), pause, Instant::now()).as_secs();
        h.set_elapsed(format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60));
        h.tick_indicator(s, pause.0.is_some());
        let mb = std::fs::metadata(path).map(|m| m.len() as f64 / 1e6).unwrap_or(0.0);
        h.set_file_size(format!("{mb:.1}"));
    }
}

/// Recorded time: wall time minus finished pauses minus the pause still running.
pub fn elapsed_excluding(wall: Duration, (since, total): (Option<Instant>, Duration), now: Instant) -> Duration {
    wall.saturating_sub(total).saturating_sub(since.map_or(Duration::ZERO, |t| now.saturating_duration_since(t)))
}

/// The configured folder and the default Videos folder. shortcut: a recording paused into a folder that is no longer
/// configured is not swept (its parts stay hidden `.part` files); upgrade to a remembered folder list if that bites.
pub fn sweep_dirs(configured: PathBuf) -> Vec<PathBuf> {
    let mut d = vec![effective_dir(configured)];
    let def = Settings::default().output_dir;
    if !d.contains(&def) {
        d.push(def);
    }
    d
}

/// An engine error in words for the status line. ffmpeg's error carries the tail of its log: that goes to stderr.
fn plain_reason(e: &str, path: &std::path::Path) -> String {
    use crate::i18n::tr;
    if !e.starts_with("ffmpeg exited with") {
        return e.to_string();
    }
    eprintln!("{e}");
    let has = |words: &[&str]| words.iter().any(|w| e.contains(w));
    if has(&["No space left"]) {
        tr("the disk is full").into_owned() // tr
    } else if e.lines().any(|l| denied_output(l, path)) {
        tr("the file could not be written. Check the save folder").into_owned() // tr
    } else {
        tr("the video encoder stopped unexpectedly").into_owned() // tr
    }
}

/// A refusal to write the output. ffmpeg also reports denied devices and inputs, which the save folder cannot mend.
fn denied_output(line: &str, path: &std::path::Path) -> bool {
    let has = |words: &[&str]| words.iter().any(|w| line.contains(w));
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
    has(&["Permission denied", "Read-only file system", "Access is denied"])
        && (has(&["Error opening output", "Error writing", "[out#"])
            || folder.is_some_and(|d| line.contains(&format!("{}{}", d.display(), std::path::MAIN_SEPARATOR))))
}

/// `file_len` is None when the file is missing. A failed stop with a non-empty file is still a usable recording.
pub fn stop_status(res: &Result<(), String>, path: &std::path::Path, file_len: Option<u64>) -> String {
    let mb = file_len.unwrap_or(0) as f64 / 1e6;
    match (res, file_len) {
        (Ok(()), _) => crate::i18n::trf("Saved {0} ({1} MB)", &[&path.display(), &format!("{mb:.1}")]),
        (Err(e), Some(n)) if n > 0 => crate::i18n::trf("Saved {0} (ended early: {1})", &[&path.display(), &plain_reason(e, path)]),
        (Err(e), _) if e.starts_with("ffmpeg exited with") => crate::i18n::trf("Recording failed: {0}", &[&plain_reason(e, path)]),
        (Err(e), _) => e.clone(),
    }
}

/// Which setting rules a finished recording: an agent's own, or the user's `after_record` for REC, F12, meetings.
pub fn after_action(origin: Option<Origin>, s: &Settings) -> AfterRecord {
    match origin {
        // nobody sits at the PC for these two: the finished card and the user's action would open things there
        Some(Origin::Agent | Origin::Remote) => s.after_record_agent,
        _ => s.after_record,
    }
}

/// The editor opens video only: audio goes to the player.
pub fn effective_after(action: AfterRecord, path: &Path) -> AfterRecord {
    if action == AfterRecord::Editor && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("m4a")) { AfterRecord::Play } else { action }
}

/// A game session that goes on in a new file saves the finished one without opening or playing it.
pub fn opens_after_record(saved_ok: bool, continuing: bool) -> bool {
    saved_ok && !continuing
}

#[cfg(test)]
mod claim_tests {
    use super::claim_output;

    #[test]
    fn two_recordings_of_the_same_second_get_different_files() {
        let d = std::env::temp_dir().join(format!("rs-claim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let name = d.join("audio_2026-12-23_02-48-50.m4a");
        // the first has not made its file yet
        assert_eq!(claim_output(name.clone()), name);
        assert_eq!(claim_output(name.clone()), d.join("audio_2026-12-23_02-48-50 (2).m4a"));
        // a file that is there is never written over
        let other = d.join("rec_a.mp4");
        std::fs::write(&other, b"keep").unwrap();
        std::fs::write(d.join("rec_a (2).mp4"), b"keep").unwrap();
        assert_eq!(claim_output(other), d.join("rec_a (3).mp4"));
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_excludes_pauses() {
        let now = Instant::now();
        let s = Duration::from_secs;
        assert_eq!(elapsed_excluding(s(100), (None, s(30)), now), s(70));
        assert_eq!(elapsed_excluding(s(100), (Some(now - s(20)), s(30)), now), s(50));
        assert_eq!(elapsed_excluding(s(10), (None, s(30)), now), Duration::ZERO);
    }

    #[test]
    fn sweep_dirs_are_the_configured_and_the_default_folder_once() {
        let def = Settings::default().output_dir;
        assert_eq!(sweep_dirs(PathBuf::from(r"D:\Clips")), [PathBuf::from(r"D:\Clips"), def.clone()]);
        assert_eq!(sweep_dirs(def.clone()), [def.clone()]);
        assert_eq!(sweep_dirs(PathBuf::new()), [def]);
    }

    #[test]
    fn after_action_picks_the_setting_by_origin() {
        let all = [AfterRecord::Editor, AfterRecord::Play, AfterRecord::Nothing];
        for user in all {
            for agent in all {
                let s = Settings { after_record: user, after_record_agent: agent, ..Settings::default() };
                for (origin, want) in [(Some(Origin::User), user), (Some(Origin::Meeting), user), (Some(Origin::Game), user), (None, user), (Some(Origin::Agent), agent), (Some(Origin::Remote), agent)] {
                    assert_eq!(after_action(origin, &s), want, "{origin:?} user={user:?} agent={agent:?}");
                }
            }
        }
    }

    #[test]
    fn stop_status_cases() {
        let p = Path::new("a.mp4");
        assert_eq!(stop_status(&Ok(()), p, Some(2_000_000)), "Saved a.mp4 (2.0 MB)");
        // ffmpeg's own log is for the log, not for the status line
        let failed = |tail: &str| -> Result<(), String> { Err(format!("ffmpeg exited with exit status: 243: {tail}")) };
        let why = |tail: &str| stop_status(&failed(tail), p, None);
        assert_eq!(why("  Duration: N/A\nError opening output files: Permission denied"), "Recording failed: the file could not be written. Check the save folder");
        assert_eq!(why("Error opening output x.mp4: Read-only file system"), "Recording failed: the file could not be written. Check the save folder");
        // only an error about the output file names the save folder
        for device in ["[AVHWDeviceContext @ 0x1] Cannot open /dev/dri/renderD128: Permission denied", "Error opening input files: Permission denied"] {
            assert_eq!(why(device), "Recording failed: the video encoder stopped unexpectedly", "{device}");
        }
        assert_eq!(why("av_interleaved_write_frame(): No space left on device"), "Recording failed: the disk is full");
        assert_eq!(why("[libx264 @ 0x55] i8c dc,h,v,p: 1%"), "Recording failed: the video encoder stopped unexpectedly");
        assert_eq!(stop_status(&failed("[libx264 @ 0x55] i8c"), p, Some(10)), "Saved a.mp4 (ended early: the video encoder stopped unexpectedly)");
        // a message that is already plain stays
        let err: Result<(), String> = Err("the window was closed".into());
        assert_eq!(stop_status(&err, p, Some(10)), "Saved a.mp4 (ended early: the window was closed)");
        assert_eq!(stop_status(&err, p, Some(0)), "the window was closed");
    }

    #[test]
    fn the_editor_opens_only_after_the_last_file() {
        assert!(opens_after_record(true, false));
        assert!(!opens_after_record(true, true), "a part that continues");
        assert!(!opens_after_record(false, false), "a failed save");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn select_screen_status_says_what_happened() {
        assert_eq!(select_status(&Ok(())), crate::i18n::tr(SCREEN_SELECTED));
        let cancelled = crate::i18n::tr(crate::engine::portal_capture::PORTAL_CANCELLED).into_owned();
        assert_eq!(select_status(&Err(cancelled.clone())), cancelled);
    }

    #[test]
    fn audio_has_no_editor() {
        assert_eq!(effective_after(AfterRecord::Editor, Path::new("a.M4A")), AfterRecord::Play);
        assert_eq!(effective_after(AfterRecord::Editor, Path::new("a.mp4")), AfterRecord::Editor);
        assert_eq!(effective_after(AfterRecord::Nothing, Path::new("a.m4a")), AfterRecord::Nothing);
    }
}

#[cfg(test)]
pub(crate) mod host_tests {
    //! The workflow against an in-memory `Host`: no toolkit, posted jobs run when the test pumps.
    use super::testkit::{self, TempDir};
    use super::*;
    use std::cell::RefCell;
    use std::sync::mpsc::{channel, Receiver, Sender};

    #[derive(Default)]
    pub(crate) struct State {
        pub(crate) recording: bool,
        pub(crate) busy: bool,
        paused: bool,
        elapsed: String,
        file_size: String,
        name: String,
        pub(crate) status: String,
        /// A meeting strip is up.
        pub(crate) strip: bool,
        /// The front end has no strip at all (Linux).
        pub(crate) no_strip_here: bool,
        pub(crate) locked: bool,
        finished: Vec<FinishedRec>,
    }

    thread_local! {
        static NOTES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    pub(crate) struct Mem {
        pub(crate) st: RefCell<State>,
        settings: Settings,
        block: Option<&'static str>,
        tx: Sender<Job>,
        rx: Receiver<Job>,
        _dir: TempDir,
    }

    impl Mem {
        pub(crate) fn new() -> Self {
            let dir = TempDir::new("mem");
            let settings = Settings { output_dir: dir.0.clone(), after_record: AfterRecord::Nothing, auto_transcript: false, ..Settings::default() };
            let (tx, rx) = channel();
            indicator::fake::install();
            NOTES.with(|n| n.borrow_mut().clear());
            Mem { st: Default::default(), settings, block: None, tx, rx, _dir: dir }
        }
        pub(crate) fn pump(&self, done: impl Fn(&State) -> bool) {
            let end = Instant::now() + Duration::from_secs(5);
            while !done(&self.st.borrow()) {
                assert!(Instant::now() < end, "timed out pumping");
                if let Ok(job) = self.rx.recv_timeout(Duration::from_millis(5)) {
                    job(self);
                }
            }
        }
    }

    struct Sys;
    impl SourceSys for Sys {
        fn area(&self, _: &crate::settings::AreaSel) -> Option<(u64, [u32; 4])> {
            None
        }
        fn window(&self, _: Option<&str>) -> Option<u64> {
            None
        }
        fn device_ok(&self, _: &str) -> bool {
            false
        }
    }

    impl Host for Mem {
        fn strip_required(&self) -> bool {
            !self.st.borrow().no_strip_here
        }
        fn show_start_indicator(&self, origin: Origin, c: &Ctx) -> Result<(), String> {
            let (post, ctx) = (self.post(), c.clone());
            let stop = Box::new(move || {
                let ctx = ctx.clone();
                post(Box::new(move |h| stop_when_ready(h, &ctx)));
            });
            unattended_indicator(origin, c, self.strip_required(), stop, |title, _| NOTES.with(|n| n.borrow_mut().push(title.into())))
        }
        fn session_locked(&self) -> bool {
            self.st.borrow().locked
        }
        fn indicator_shown(&self) -> bool {
            self.st.borrow().strip
        }
        fn hide_indicator(&self) {
            indicator::hide();
        }
        fn post(&self) -> Post {
            let tx = Mutex::new(self.tx.clone());
            Arc::new(move |job| tx.lock().unwrap().send(job).is_ok())
        }
        fn recording(&self) -> bool {
            self.st.borrow().recording
        }
        fn set_recording(&self, v: bool) {
            self.st.borrow_mut().recording = v;
        }
        fn busy(&self) -> bool {
            self.st.borrow().busy
        }
        fn set_busy(&self, v: bool) {
            self.st.borrow_mut().busy = v;
        }
        fn set_paused(&self, v: bool) {
            self.st.borrow_mut().paused = v;
        }
        fn record_mode(&self) -> i32 {
            0
        }
        fn set_meter(&self, _: Option<(f32, f32)>) {}
        fn set_elapsed(&self, s: String) {
            self.st.borrow_mut().elapsed = s;
        }
        fn set_file_size(&self, s: String) {
            self.st.borrow_mut().file_size = s;
        }
        fn set_recording_name(&self, s: String) {
            self.st.borrow_mut().name = s;
        }
        fn set_encoder_line(&self, _: String) {}
        fn set_status(&self, s: String) {
            self.st.borrow_mut().status = s;
        }
        fn settings(&self) -> Settings {
            self.settings.clone()
        }
        fn persist(&self) -> Result<bool, String> {
            Ok(false)
        }
        fn commit_overlay_text(&self) {}
        fn source_sys(&self) -> &'static (dyn SourceSys + Sync) {
            &Sys
        }
        fn start_note(&self) -> fn(&CaptureSource) -> Option<String> {
            |_| None
        }
        fn target_alive(&self, _: &CaptureSource) -> bool {
            true
        }
        fn start_blocked(&self) -> Option<&'static str> {
            self.block
        }
        fn finished(&self, f: FinishedRec) {
            self.st.borrow_mut().finished.push(f);
        }
    }

    #[test]
    fn a_mic_fallback_is_on_the_finished_card() {
        const NOTE: &str = MIC_FALLBACK_NOTE;
        let h = Mem::new();
        let dir = TempDir::new("mic-card");
        let path = dir.0.join("a.mp4");
        std::fs::write(&path, b"x").unwrap();
        let c = Ctx::with_engine(testkit::engine().0, testkit::no_persist);
        let card = |info: String, warning: Option<String>| {
            finish_start(h.post(), c.clone(), Ok((path.clone(), info)), Origin::User, None, Settings::default().source);
            h.rx.recv().unwrap()(&h);
            finish_stop(h.post(), c.clone(), Ok(()), None, false, false, warning);
            h.rx.recv().unwrap()(&h);
            h.st.borrow_mut().finished.pop().expect("a card").warning
        };
        let noted = format!("fake · {NOTE}");
        assert_eq!(card(noted.clone(), None).as_deref(), Some(NOTE));
        assert_eq!(card(noted, Some("parts".into())), Some(format!("parts · {NOTE}")));
        assert_eq!(card("fake".into(), None), None, "the next recording starts clean");
        // lost during a pause: the engine's warning slot says it, and it is not a recording in parts
        assert_eq!(card("fake".into(), Some(NOTE.into())).as_deref(), Some(NOTE));
        assert!(h.st.borrow().status.ends_with(NOTE), "{}", h.st.borrow().status);
    }

    #[test]
    fn a_saved_recording_is_reported_once() {
        let mut h = Mem::new();
        let dir = TempDir::new("finished");
        let file = |name: &str, body: &[u8]| {
            let p = dir.0.join(name);
            std::fs::write(&p, body).unwrap();
            p
        };
        let report = |h: &Mem, origin, path: &Path, res: Result<(), String>, next, warning: Option<&str>| {
            let c = Ctx::with_engine(testkit::engine().0, testkit::no_persist);
            *lock(&c.origin) = Some((origin, None));
            *lock(&c.session) = Some((Instant::now(), path.to_path_buf()));
            finish_stop(h.post(), c, res, next, false, false, warning.map(String::from));
            h.rx.recv().unwrap()(h);
            std::mem::take(&mut h.st.borrow_mut().finished)
        };
        let one = |path: &Path, kind, warning: Option<&str>| vec![FinishedRec { path: path.into(), kind, warning: warning.map(String::from) }];
        let a = file("a.mp4", b"x");
        for after in [AfterRecord::Guide, AfterRecord::Play, AfterRecord::Nothing, AfterRecord::Editor] {
            h.settings.after_record = after;
            assert_eq!(report(&h, Origin::User, &a, Ok(()), None, None), one(&a, FinishedKind::Screen, None), "{after:?}");
        }
        assert_eq!(report(&h, Origin::Meeting, &a, Ok(()), None, None), one(&a, FinishedKind::Meeting, None));
        assert_eq!(report(&h, Origin::Game, &a, Ok(()), None, None), one(&a, FinishedKind::Game, None));
        // never silent: a file that is usable although the capture ended badly, or stayed in parts
        assert_eq!(report(&h, Origin::User, &a, Err("boom".into()), None, None), one(&a, FinishedKind::Screen, Some("boom")));
        assert_eq!(report(&h, Origin::User, &a, Ok(()), None, Some("parts")), one(&a, FinishedKind::Screen, Some("parts")));
        assert_eq!(report(&h, Origin::Agent, &a, Ok(()), None, None), []);
        assert_eq!(report(&h, Origin::Remote, &a, Ok(()), None, None), [], "a phone recording opens nothing on the PC");
        let next = GameStart { key: "k".into(), title: "t".into(), pid: 0, pids: Vec::new(), hwnd: 0, part: 2 };
        assert_eq!(report(&h, Origin::Game, &a, Ok(()), Some(next), None), []);
        assert_eq!(report(&h, Origin::User, &file("empty.mp4", b""), Ok(()), None, None), []);
        assert_eq!(report(&h, Origin::User, &dir.0.join("gone.mp4"), Ok(()), None, None), []);
    }

    /// A share stopped from the desktop saves one file: the stop note must not say the recording is in parts.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_stopped_share_with_auto_transcript_is_one_file() {
        let mut h = Mem::new();
        h.settings.auto_transcript = true;
        let dir = TempDir::new("stopshare");
        let path = dir.0.join("a.mp4");
        std::fs::write(&path, b"x").unwrap();
        let c = Ctx::with_engine(testkit::engine().0, testkit::no_persist);
        *lock(&c.origin) = Some((Origin::User, None));
        *lock(&c.session) = Some((Instant::now(), path));
        let stopped = crate::i18n::tr(crate::engine::portal_capture::PORTAL_STREAM_ENDED).into_owned();
        finish_stop(h.post(), c, Ok(()), None, false, false, Some(stopped.clone()));
        h.rx.recv().unwrap()(&h);
        let st = h.st.borrow().status.clone();
        assert!(st.contains(&stopped), "{st}");
        assert!(!st.contains("in parts"), "one file is not in parts: {st}");
        assert!(st.contains("Transcript skipped: the capture ended early"), "{st}");
    }

    #[test]
    fn start_pause_stop_through_the_host() {
        let h = Mem::new();
        let (start, counts) = testkit::engine();
        let c = Ctx::with_engine(start, testkit::no_persist);
        start_from(&h, &c, Origin::User, None, None, None).unwrap();
        h.pump(|s| s.recording && !s.busy);
        {
            let s = h.st.borrow();
            assert_eq!((s.elapsed.as_str(), s.file_size.as_str()), ("00:00:00", "0.0"));
            // the file name only: a full path pushed the encoder and capture notes off the status line
            assert!(s.status.starts_with("Recording ") && !s.status.contains(std::path::MAIN_SEPARATOR), "{}", s.status);
        }
        pause_toggle(&h, &c).unwrap();
        h.pump(|s| s.paused && !s.busy);
        assert_eq!(h.st.borrow().status, "Paused");
        assert!(c.paused());
        pause_toggle(&h, &c).unwrap();
        h.pump(|s| !s.paused && !s.busy);
        assert_eq!(h.st.borrow().status, "Recording resumed");
        stop_from(&h, &c).unwrap();
        h.pump(|s| !s.recording && !s.busy);
        let s = h.st.borrow();
        assert_eq!(s.name, "");
        assert!(s.status.starts_with("Saved "), "{}", s.status);
        assert_eq!((counts.starts(), counts.stops()), (1, 1));
    }

    #[test]
    fn the_host_can_block_a_start() {
        let h = Mem { block: Some("x"), ..Mem::new() };
        let (start, counts) = testkit::engine();
        let c = Ctx::with_engine(start, testkit::no_persist);
        assert_eq!(start_from(&h, &c, Origin::User, None, None, None), Err("x".into()));
        assert_eq!((counts.starts(), c.is_busy(), h.st.borrow().busy), (0, false, false));
    }

    #[test]
    fn a_meeting_without_an_indicator_is_refused() {
        let h = Mem::new();
        let (start, counts) = testkit::engine();
        let c = Ctx::with_engine(start, testkit::no_persist);
        assert_eq!(start_from(&h, &c, Origin::Meeting, None, None, None), Err("A meeting recording needs its indicator".into()));
        assert_eq!(counts.starts(), 0);
    }

    #[test]
    fn a_phone_start_shows_the_strip_with_its_name_and_the_strip_stops_it() {
        let h = Mem::new();
        let (engine, counts) = testkit::engine();
        let c = Ctx::with_engine(engine, testkit::no_persist);
        c.set_strip_name("Pixel 8".into());
        start_from(&h, &c, Origin::Remote, None, None, None).unwrap();
        // up before the capture has landed
        assert_eq!(indicator::fake::log(), ["open remote Pixel 8"]);
        assert_eq!(indicator::fake::last_set().unwrap().0, "Recording, started from Pixel 8");
        assert_eq!(NOTES.with(|n| n.borrow().clone()), ["Recording, started from Pixel 8"]);
        h.pump(|s| !s.busy);
        assert!(h.st.borrow().recording && indicator::is_shown());
        indicator::fake::press_stop();
        h.pump(|s| !s.recording && !s.busy);
        assert_eq!(counts.stops(), 1);
        assert!(!indicator::is_shown());
    }

    #[test]
    fn a_stop_on_the_strip_while_the_start_is_in_flight_is_applied() {
        let h = Mem::new();
        let (engine, counts) = testkit::engine();
        let c = Ctx::with_engine(engine, testkit::no_persist);
        start_from(&h, &c, Origin::Agent, None, None, None).unwrap();
        assert_eq!(indicator::fake::log(), ["open agent"]);
        assert_eq!(indicator::fake::last_set().unwrap().0, "Recording, started by an agent");
        indicator::fake::press_stop();
        h.pump(|s| !s.recording && !s.busy && counts.stops() == 1);
        assert!(!indicator::is_shown());
    }

    #[test]
    fn no_strip_no_unattended_recording() {
        for origin in [Origin::Remote, Origin::Agent] {
            let h = Mem::new();
            let (engine, counts) = testkit::engine();
            let c = Ctx::with_engine(engine, testkit::no_persist);
            indicator::fake::fail_to_open(true);
            assert!(start_from(&h, &c, origin, None, None, None).is_err(), "{origin:?}");
            assert!(!c.is_busy() && !h.st.borrow().busy && counts.starts() == 0, "{origin:?}");
            assert!(NOTES.with(|n| n.borrow().is_empty()), "{origin:?}");
        }
    }

    #[test]
    fn a_locked_pc_refuses_a_phone_or_agent_start_but_not_the_users() {
        let h = Mem::new();
        let c = Ctx::with_engine(testkit::engine().0, testkit::no_persist);
        h.st.borrow_mut().locked = true;
        for origin in [Origin::Remote, Origin::Agent] {
            assert_eq!(start_from(&h, &c, origin, None, None, None), Err(PC_LOCKED.into()));
        }
        assert!(indicator::fake::log().is_empty());
        assert!(NOTES.with(|n| n.borrow().is_empty()));
        start_from(&h, &c, Origin::User, None, None, None).expect("the user's own start");
        h.pump(|s| s.recording);
        tick(&h, &c);
        assert!(h.st.borrow().recording, "the user's own recording goes on");
    }

    #[test]
    fn locking_the_pc_stops_a_phone_or_agent_recording() {
        for origin in [Origin::Remote, Origin::Agent] {
            let h = Mem::new();
            let c = Ctx::with_engine(testkit::engine().0, testkit::no_persist);
            start_from(&h, &c, origin, None, None, None).expect("start");
            h.pump(|s| s.recording);
            tick(&h, &c);
            assert!(h.st.borrow().recording);
            h.st.borrow_mut().locked = true;
            tick(&h, &c);
            h.pump(|s| !s.recording);
            assert!(!indicator::is_shown());
        }
    }

    #[test]
    fn without_a_strip_on_this_system_a_phone_is_refused_and_an_agent_only_off_linux() {
        let h = Mem::new();
        h.st.borrow_mut().no_strip_here = true;
        let (engine, counts) = testkit::engine();
        let c = Ctx::with_engine(engine, testkit::no_persist);
        assert_eq!(start_from(&h, &c, Origin::Remote, None, None, None), Err(NO_REMOTE_STRIP.into()));
        assert_eq!((counts.starts(), c.is_busy()), (0, false));
        if cfg!(target_os = "linux") {
            assert_eq!(start_from(&h, &c, Origin::Agent, None, None, None), Err(NO_REMOTE_STRIP.into()));
            assert_eq!((counts.starts(), c.is_busy()), (0, false));
            assert!(NOTES.with(|n| n.borrow().is_empty()));
            return;
        }
        start_from(&h, &c, Origin::Agent, None, None, None).unwrap();
        h.pump(|s| !s.busy);
        assert!(h.st.borrow().recording && indicator::fake::log().is_empty());
        assert_eq!(NOTES.with(|n| n.borrow().clone()), ["Recording, started by an agent"]);
    }

    #[test]
    fn a_failed_unattended_start_takes_the_strip_down_and_a_refused_one_leaves_it_alone() {
        let h = Mem::new();
        let c = Ctx::with_engine(Arc::new(|_: &Settings, _: &Path| Err("no capture".into())), testkit::no_persist);
        start_from(&h, &c, Origin::Remote, None, None, None).unwrap();
        h.pump(|s| !s.busy);
        assert!(!indicator::is_shown());
        // a second start while one runs is refused before the strip is touched
        let (engine, _) = testkit::engine();
        let c = Ctx::with_engine(engine, testkit::no_persist);
        c.set_strip_name("Pixel".into());
        start_from(&h, &c, Origin::Remote, None, None, None).unwrap();
        h.pump(|s| !s.busy);
        indicator::fake::install();
        indicator::show(StripFor::Remote("Pixel".into()), Box::new(|| {})).unwrap();
        assert_eq!(start_from(&h, &c, Origin::Agent, None, None, None), Err(BUSY.into()));
        assert_eq!(indicator::fake::log(), ["open remote Pixel"]);
        stop_from(&h, &c).unwrap();
        h.pump(|s| !s.recording && !s.busy);
        assert!(!indicator::is_shown());
    }
}
