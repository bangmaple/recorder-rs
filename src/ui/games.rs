//! Games page glue. The library (cached games, discovery, Hide) lives on ONE worker thread that is also the only
//! writer of `library.json`; poster pictures are decoded on two more workers and only the pictures of the rows near
//! the viewport are ever requested. Everything below `GamesDeps` is reachable in tests with fakes: no scan, launch
//! or network touches the real machine there.
use crate::{App, GameRow, GameTile};
use recorder::games::art::{self, ByteLru, ConfinedSys};
use super::record::{Ctx, GameStart};
use recorder::games::net::{CurlFetch, Fetch};
use recorder::games::run::{self, Detector, RunSources};
use recorder::games::sync::{self, FirstRun, Hint, HintInput};
use recorder::settings::GameDbChoice;
use recorder::games::{self, launch, norm, steam, Game, GameKey, Library, Scan, Source};
use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const PAGE: i32 = 8;
const DEBOUNCE: Duration = Duration::from_millis(150);
/// A window drag reports a new column count many times; the rows are cut once, this long after the last report.
const COLS_DEBOUNCE: Duration = Duration::from_millis(100);
/// Clicks on Play this soon after a launch are ignored (a double click must not start the game twice).
const LAUNCH_GAP: Duration = Duration::from_secs(2);
/// Hero art is decoded to this size (the design's 1280 x 412 hero; the band crops it to its own shape).
const HERO_W: u32 = 1280;
const HERO_H: u32 = 412;
const ICON: u32 = 64;
/// Fixed texts: nothing from a file, an error or a path ever reaches the status line.
const SAVE_FAILED: &str = "Could not save the game list.";
const NO_LAUNCH: &str = "This game cannot be launched.";
const NO_WINDOW: &str = "Could not find the game window. Bring the game to the front and try again.";
const LAUNCHER_FAILED: &str = "The launcher could not be started.";
const SETTINGS_FAILED: &str = "Could not save the settings.";
const SYNC_RUNNING: &str = "Updating game art…";
const SYNC_WAIT: &str = "Art update waits until the game or recording ends.";
/// Enter and Space and the buttons with effects stay dead this long after the first-entry dialog opens.
const SYNC_ARM: Duration = Duration::from_millis(500);

/// Everything the page needs from the machine, injectable for tests.
pub struct GamesDeps {
    pub library_path: PathBuf,
    /// Empty when there is no per-user data folder.
    pub art_dir: PathBuf,
    pub steam_root: Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>,
    pub scan: Arc<dyn Fn() -> Scan + Send + Sync>,
    /// Opens a launch URI; only ever called with a URI that passed `launch::scheme_allowed`.
    pub shell: Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>,
    /// Workers drop to background priority (always in the app; tests turn it off: an idle-priority thread can starve
    /// for seconds on a busy machine).
    pub background: bool,
    /// The process snapshot behind the LIVE badge.
    pub run: Arc<dyn RunSources + Send + Sync>,
    /// Exe names of one game's install folder (run on the library worker after a scan).
    pub exe_index: Arc<dyn Fn(&Game) -> Vec<String> + Send + Sync>,
    /// Tests move time with it; the app uses `Instant::now`.
    pub clock: Arc<dyn Fn() -> Instant + Send + Sync>,
    /// The only way the page reaches the network (Steam art), and only after the user chose "Sync now".
    pub fetch: Arc<dyn Fetch + Send + Sync>,
    /// Unix seconds (tests move time with it).
    pub unix_now: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// Where the game database keys are saved.
    pub settings_path: PathBuf,
}

impl GamesDeps {
    pub fn real() -> GamesDeps {
        // without LOCALAPPDATA there is no art folder (an empty path is no root; a relative one would be the cwd's)
        let art_dir = std::env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join("recorder-rs").join("art")).unwrap_or_default();
        GamesDeps {
            library_path: Library::default_path(),
            art_dir,
            steam_root: Arc::new(|| steam::steam_root(&games::sys::RealSys)),
            scan: Arc::new(|| games::scan(&games::sys::RealSys, games::dataset::baseline())),
            shell: Arc::new(real_shell),
            background: true,
            run: Arc::new(run::WinRunSources),
            exe_index: Arc::new(|g| run::exe_index(&games::sys::RealSys, &g.install_dir, games::dataset::baseline())),
            clock: Arc::new(Instant::now),
            fetch: Arc::new(CurlFetch::default()),
            unix_now: Arc::new(unix_now),
            settings_path: recorder::settings::Settings::default_path(),
        }
    }
}

/// `ShellExecuteW` wants COM on the calling thread and the handler may run on it after the call returns (the Videos
/// page lingers the same way); this runs on the launch worker, never the UI thread.
#[cfg(windows)]
fn real_shell(uri: &str) -> Result<(), String> {
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
    let r = launch::shell_open_uri(uri);
    if com {
        if r.is_ok() {
            std::thread::sleep(Duration::from_secs(2));
        }
        unsafe { CoUninitialize() };
    }
    r
}

/// Off Windows there is no COM and nothing lingers: the (disabled) game library only gets the allow-list answer.
#[cfg(not(windows))]
fn real_shell(uri: &str) -> Result<(), String> {
    launch::shell_open_uri(uri)
}

/// Below-normal CPU, I/O and memory priority for the calling worker thread.
fn background_priority(on: bool) {
    if on {
        recorder::platform::thread::background_priority();
    }
}

// ---------------------------------------------------------------- library worker

enum Cmd {
    Load,
    /// `force`: every game's exe list is read again (the Rescan button); otherwise a cached list is reused.
    Rescan { force: bool },
    Hide { key: GameKey, hidden: bool, seq: u64 },
    Played { key: GameKey, at: i64 },
    Quit,
}

/// What the library worker hands to the UI.
struct Snapshot {
    games: Vec<Game>,
    hidden: BTreeSet<GameKey>,
    roots: Vec<PathBuf>,
    status: &'static str,
    scanning: bool,
    /// The result of a Rescan: pictures and failures are tried again.
    rescan: bool,
    /// The last Hide command this snapshot includes.
    hide_seq: u64,
}

fn roots_for(deps: &GamesDeps, steam: &Option<PathBuf>) -> Vec<PathBuf> {
    steam.iter().map(|r| r.join("appcache").join("librarycache")).chain(Some(deps.art_dir.clone()).filter(|d| !d.as_os_str().is_empty())).collect()
}

/// The only thread that touches `library.json`: commands run one after the other, so a Hide that arrives during a
/// scan is applied to the scanned (newest) state and two saves can never collide on the temp file.
fn library_worker(rx: Receiver<Cmd>, deps: Arc<GamesDeps>, cancel: Arc<AtomicBool>, pending: Arc<AtomicUsize>, land: impl Fn(Snapshot)) {
    background_priority(deps.background);
    let mut lib = Library::default();
    let (mut roots, mut hide_seq) = (Vec::new(), 0u64);
    let mut steam_root: Option<PathBuf>;
    let snap = |lib: &Library, roots: &Vec<PathBuf>, status: &'static str, scanning: bool, rescan: bool, hide_seq: u64| Snapshot { games: lib.games.clone(), hidden: lib.hidden.clone(), roots: roots.clone(), status, scanning, rescan, hide_seq };
    for cmd in rx {
        match cmd {
            Cmd::Quit => {
                pending.fetch_sub(1, Ordering::SeqCst);
                break;
            }
            Cmd::Load => {
                lib = Library::load(&deps.library_path);
                steam_root = (deps.steam_root)();
                roots = roots_for(&deps, &steam_root);
                land(snap(&lib, &roots, "", true, false, hide_seq));
            }
            Cmd::Rescan { .. } if cancel.load(Ordering::SeqCst) => {}
            Cmd::Rescan { force } => {
                // Steam may have been installed, moved or uninstalled since Load
                steam_root = (deps.steam_root)();
                roots = roots_for(&deps, &steam_root);
                let mut scan = (deps.scan)();
                let sys = ConfinedSys { roots: roots.clone() };
                if let Some(root) = &steam_root {
                    for g in scan.games.iter_mut().filter(|g| g.key.source == Source::Steam) {
                        if cancel.load(Ordering::SeqCst) {
                            break;
                        }
                        let (p, h) = art::local_steam_art(&sys, root, &g.key.id);
                        g.art_poster = p.or(g.art_poster.take());
                        g.art_hero = h.or(g.art_hero.take());
                    }
                }
                // a poster fetched by the art sync (an empty art dir is no root: a relative path would be the cwd's)
                if !deps.art_dir.as_os_str().is_empty() {
                    for g in scan.games.iter_mut().filter(|g| g.key.source == Source::Steam && g.art_poster.is_none()) {
                        if let Some(id) = g.key.id.parse::<u32>().ok().filter(|_| !cancel.load(Ordering::SeqCst)) {
                            let p = sync::art_path(&deps.art_dir, id);
                            if p.is_file() {
                                g.art_poster = Some(p);
                            }
                        }
                    }
                }
                for g in scan.games.iter_mut() {
                    if cancel.load(Ordering::SeqCst) {
                        break;
                    }
                    let cached = lib.games.iter().find(|o| o.key == g.key && o.install_dir == g.install_dir && !o.exe_names.is_empty());
                    g.exe_names = match cached {
                        Some(o) if !force => o.exe_names.clone(),
                        _ => {
                            let mut v = (deps.exe_index)(g);
                            v.truncate(64);
                            v
                        }
                    };
                }
                if !cancel.load(Ordering::SeqCst) {
                    lib = games::merge_scan(scan, &lib);
                    let status = if lib.save(&deps.library_path).is_ok() { "" } else { SAVE_FAILED };
                    land(snap(&lib, &roots, status, false, true, hide_seq));
                }
            }
            Cmd::Hide { key, hidden, seq } => {
                lib.set_hidden(&key, hidden);
                hide_seq = seq;
                let status = if lib.save(&deps.library_path).is_ok() { "" } else { SAVE_FAILED };
                land(snap(&lib, &roots, status, false, false, hide_seq));
            }
            Cmd::Played { key, at } => {
                if let Some(g) = lib.games.iter_mut().find(|g| g.key == key) {
                    g.last_played = at;
                    let _ = lib.save(&deps.library_path);
                }
            }
        }
        pending.fetch_sub(1, Ordering::SeqCst);
    }
}

// ---------------------------------------------------------------- picture workers

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Kind {
    Poster,
    Hero,
    Icon,
}

struct Job {
    gen: u64,
    key: GameKey,
    kind: Kind,
    path: PathBuf,
    roots: Vec<PathBuf>,
}

/// Decodes one picture; None for anything that is not a plain image file inside the allowed folders.
fn run_job(j: &Job) -> Option<(u32, u32, Vec<u8>)> {
    if j.kind == Kind::Icon {
        return art::exe_icon_rgba(&j.path, &j.roots, ICON);
    }
    let bytes = art::read_confined(&j.path, &j.roots, art::MAX_IMAGE)?;
    let (w, h) = if j.kind == Kind::Hero { (HERO_W, HERO_H) } else { (art::TILE_W, art::TILE_H) };
    art::decode_scaled(&bytes, w, h).ok()
}

fn spawn_decoders(rx: Receiver<Job>, background: bool, live_gen: Arc<AtomicU64>, pending: Arc<AtomicUsize>, land: impl Fn(u64, GameKey, Kind, Option<(u32, u32, Vec<u8>)>) + Send + Clone + 'static) {
    let rx = Arc::new(Mutex::new(rx));
    for n in 0..2 {
        let (rx, live_gen, pending, land) = (rx.clone(), live_gen.clone(), pending.clone(), land.clone());
        let _ = std::thread::Builder::new().name(format!("game-art-{n}")).spawn(move || {
            background_priority(background);
            loop {
                let job = match rx.lock().map(|r| r.recv()) {
                    Ok(Ok(j)) => j,
                    _ => break,
                };
                // a job of an older page generation is dropped without decoding
                let out = if job.gen == live_gen.load(Ordering::SeqCst) { run_job(&job) } else { None };
                land(job.gen, job.key, job.kind, out);
                pending.fetch_sub(1, Ordering::SeqCst);
            }
        });
    }
}

// ---------------------------------------------------------------- pure helpers

/// Games whose normalised title contains the normalised query; hidden games only with `show_hidden`.
pub fn filter(games: &[Game], hidden: &BTreeSet<GameKey>, query: &str, show_hidden: bool) -> Vec<usize> {
    let ds = games::dataset::baseline();
    let q = norm(query, ds);
    games.iter().enumerate().filter(|(_, g)| (show_hidden || !hidden.contains(&g.key)) && (q.is_empty() || norm(&g.title, ds).contains(&q))).map(|(i, _)| i).collect()
}

/// Flat indices `0..n` cut into rows of `cols`.
pub fn rows_for(games: &[&Game], cols: usize) -> Vec<Vec<usize>> {
    (0..games.len()).collect::<Vec<_>>().chunks(cols.max(1)).map(<[usize]>::to_vec).collect()
}

/// Rows to request pictures for, and rows whose tiles keep their picture: `[first-1, last+1]` and `[first-3, last+3]`.
fn wanted_rows(first: usize, last: usize, n_rows: usize) -> (std::ops::RangeInclusive<usize>, std::ops::RangeInclusive<usize>) {
    let clamp = |lo: usize, hi: usize| lo.min(n_rows.saturating_sub(1))..=hi.min(n_rows.saturating_sub(1));
    (clamp(first.saturating_sub(1), last + 1), clamp(first.saturating_sub(3), last + 3))
}

fn tint(key: &GameKey) -> i32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in key.to_string().bytes() {
        h = (h ^ u32::from(b)).wrapping_mul(0x0100_0193);
    }
    (h % 6) as i32
}

fn tile(idx: usize, g: &Game, hidden: bool) -> GameTile {
    GameTile {
        idx: idx as i32,
        key: g.key.to_string().into(),
        title: g.title.as_str().into(),
        source: if g.key.source == Source::Steam { "Steam" } else { "Epic Games" }.into(),
        poster: Image::default(),
        has_poster: false,
        icon: Image::default(),
        live: false,
        recording: false,
        hidden,
        tint: tint(&g.key),
        letter: g.title.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect::<String>()).unwrap_or_else(|| "?".into()).into(),
    }
}

/// Steam games that still need a poster: none found locally and none stored by an earlier sync.
fn missing_appids(games: &[Game], art_dir: &Path) -> Vec<u32> {
    let stored = |id: u32| !art_dir.as_os_str().is_empty() && sync::has_art(art_dir, id);
    games.iter().filter(|g| g.key.source == Source::Steam && g.art_poster.is_none()).filter_map(|g| g.key.id.parse::<u32>().ok()).filter(|&id| !stored(id)).collect()
}

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

// ---------------------------------------------------------------- UI state

struct State {
    deps: Arc<GamesDeps>,
    lib_tx: Sender<Cmd>,
    job_tx: Sender<Job>,
    lib_pending: Arc<AtomicUsize>,
    job_pending: Arc<AtomicUsize>,
    live_gen: Arc<AtomicU64>,
    gen: u64,
    games: Vec<Game>,
    hidden: BTreeSet<GameKey>,
    roots: Vec<PathBuf>,
    query: String,
    show_hidden: bool,
    /// indices into `games`, in display order
    shown: Vec<usize>,
    chunk: usize,
    rows_model: Rc<VecModel<GameRow>>,
    row_models: Vec<Rc<VecModel<GameTile>>>,
    pos: HashMap<GameKey, (usize, usize)>,
    loaded_rows: BTreeSet<usize>,
    /// game key -> index into `games`, built by `rebuild`
    by_key: HashMap<GameKey, usize>,
    range: (usize, usize),
    textures: ByteLru<(GameKey, Kind), Image>,
    inflight: HashSet<(GameKey, Kind)>,
    failed: HashSet<(GameKey, Kind)>,
    focus: i32,
    hero_key: Option<GameKey>,
    started: bool,
    hide_sent: u64,
    pub last_launch: Option<Instant>,
    /// Games that run right now (`pids`), from the last poll; empty while nothing polls.
    running: BTreeMap<GameKey, Vec<u32>>,
    /// The game being recorded (set by the recording, never by a poll).
    recording: Option<GameKey>,
    ctx: Ctx,
    /// The run poll: started and stopped by `apply_poll` only.
    poll: Timer,
    poll_busy: Arc<AtomicBool>,
    /// A Record click is looking for the window on a worker.
    record_busy: Arc<AtomicBool>,
    detector: Arc<Mutex<Detector>>,
    /// The games that have exe names, the only ones a poll can match.
    poll_games: Arc<Vec<Game>>,
    /// Picture jobs queued so far (tests pin that each picture is decoded once).
    jobs_sent: u64,
    debounce: Timer,
    cols_timer: Timer,
    /// "Sync now" waits for the rescan that precedes the art lookup.
    sync_waiting: bool,
    sync_busy: Arc<AtomicBool>,
    /// What the last art sync said; shown while the library has no status of its own.
    sync_note: String,
    /// The hint was shown (or answered) during this visit of the page.
    hint_done: bool,
    arm_timer: Timer,
}

/// The running art sync's cancel flag (a global, so `cancel_sync` needs no page state: it is called from the
/// recording start, possibly while the page state is borrowed).
static SYNC_CANCEL: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

/// A recording starts: a running art sync stops at its next request.
pub fn cancel_sync() {
    if let Some(c) = SYNC_CANCEL.lock().ok().and_then(|g| g.clone()) {
        c.store(true, Ordering::SeqCst);
    }
}

thread_local! {
    static STATE: RefCell<Option<Rc<RefCell<State>>>> = const { RefCell::new(None) };
}

fn state() -> Option<Rc<RefCell<State>>> {
    STATE.with(|s| s.borrow().clone())
}

/// Owns the page's workers; dropping it cancels a running scan and stops the workers.
pub struct GamesHandle {
    st: Rc<RefCell<State>>,
    cancel: Arc<AtomicBool>,
}

impl Drop for GamesHandle {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        {
            let st = self.st.borrow();
            st.lib_pending.fetch_add(1, Ordering::SeqCst);
            let _ = st.lib_tx.send(Cmd::Quit);
        }
        // the thread-local would keep the state, and with it the job sender, alive: the picture workers never end
        let _ = STATE.try_with(|s| {
            let mut s = s.borrow_mut();
            if s.as_ref().is_some_and(|x| Rc::ptr_eq(x, &self.st)) {
                *s = None;
            }
        });
    }
}

impl GamesHandle {
    /// True when no library command and no picture job is in flight (tests pump until this holds).
    #[cfg(test)]
    fn idle(&self) -> bool {
        let st = self.st.borrow();
        st.lib_pending.load(Ordering::SeqCst) == 0 && st.job_pending.load(Ordering::SeqCst) == 0
    }
    /// When the user last pressed Play (the run-detection poll window starts here).
    #[allow(dead_code)]
    pub fn last_launch(&self) -> Option<Instant> {
        self.st.borrow().last_launch
    }
    #[allow(dead_code)]
    pub fn running(&self) -> BTreeMap<GameKey, Vec<u32>> {
        self.st.borrow().running.clone()
    }
}

pub fn wire(ui: &App, ctx: &Ctx) -> GamesHandle {
    wire_with(ui, GamesDeps::real(), ctx.clone())
}

pub fn wire_with(ui: &App, deps: GamesDeps, ctx: Ctx) -> GamesHandle {
    let deps = Arc::new(deps);
    let (lib_tx, lib_rx) = channel();
    let (job_tx, job_rx) = channel();
    let (cancel, lib_pending, job_pending, live_gen) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicU64::new(0)));
    let rows_model = Rc::new(VecModel::<GameRow>::default());
    ui.set_games_rows(ModelRc::from(rows_model.clone()));
    let st = Rc::new(RefCell::new(State {
        deps: deps.clone(),
        lib_tx,
        job_tx,
        lib_pending: lib_pending.clone(),
        job_pending: job_pending.clone(),
        live_gen: live_gen.clone(),
        gen: 0,
        games: Vec::new(),
        hidden: BTreeSet::new(),
        roots: Vec::new(),
        query: String::new(),
        show_hidden: false,
        shown: Vec::new(),
        chunk: 1,
        rows_model,
        row_models: Vec::new(),
        pos: HashMap::new(),
        loaded_rows: BTreeSet::new(),
        by_key: HashMap::new(),
        range: (0, 3),
        textures: ByteLru::new(art::TEXTURE_BUDGET),
        inflight: HashSet::new(),
        failed: HashSet::new(),
        focus: -1,
        hero_key: None,
        started: false,
        hide_sent: 0,
        last_launch: None,
        running: BTreeMap::new(),
        recording: None,
        ctx,
        poll: Timer::default(),
        poll_busy: Arc::new(AtomicBool::new(false)),
        record_busy: Arc::new(AtomicBool::new(false)),
        detector: Arc::new(Mutex::new(Detector::new())),
        poll_games: Arc::new(Vec::new()),
        jobs_sent: 0,
        debounce: Timer::default(),
        cols_timer: Timer::default(),
        sync_waiting: false,
        sync_busy: Arc::new(AtomicBool::new(false)),
        sync_note: String::new(),
        hint_done: false,
        arm_timer: Timer::default(),
    }));
    STATE.with(|s| *s.borrow_mut() = Some(st.clone()));

    let weak = ui.as_weak();
    let d = deps.clone();
    let (c, p) = (cancel.clone(), lib_pending.clone());
    let _ = std::thread::Builder::new().name("game-library".into()).spawn(move || {
        library_worker(lib_rx, d, c, p, move |snap| {
            let _ = weak.upgrade_in_event_loop(move |ui| on_snapshot(&ui, snap));
        })
    });
    let weak = ui.as_weak();
    spawn_decoders(job_rx, deps.background, live_gen, job_pending, move |gen, key, kind, px| {
        let _ = weak.upgrade_in_event_loop(move |ui| on_decoded(&ui, gen, key, kind, px));
    });

    register(ui);
    GamesHandle { st, cancel }
}

/// Runs `f` with the UI and the page state; callbacks and landed results go through here.
fn with(ui: &App, f: impl FnOnce(&App, &mut State)) {
    if let Some(st) = state() {
        if let Ok(mut s) = st.try_borrow_mut() {
            f(ui, &mut s);
        }
    }
}

fn register(ui: &App) {
    let w = ui.as_weak();
    ui.on_games_page_shown(move || {
        if let Some(ui) = w.upgrade() {
            with(&ui, |ui, st| {
                if st.started {
                    refresh_requests(ui, st);
                } else {
                    st.started = true;
                    ui.set_games_loading(true);
                    send_lib(st, Cmd::Load);
                    send_lib(st, Cmd::Rescan { force: false });
                }
                on_entered(ui, st);
            });
        }
    });
    let w = ui.as_weak();
    ui.on_games_rescan(move || {
        if let Some(ui) = w.upgrade() {
            with(&ui, |ui, st| {
                if ui.get_games_loading() {
                    return;
                }
                ui.set_games_loading(true);
                ui.set_games_status("".into());
                st.sync_note.clear();
                st.started = true;
                send_lib(st, Cmd::Rescan { force: true });
            });
        }
    });
    let w = ui.as_weak();
    ui.on_games_search_changed(move |q| {
        let Some(ui) = w.upgrade() else { return };
        let (q, w2) = (q.to_string(), w.clone());
        // the filter runs 150 ms after the last keystroke; the timer is idle the rest of the time
        with(&ui, move |_, st| {
            st.debounce.start(TimerMode::SingleShot, DEBOUNCE, move || {
                if let Some(ui) = w2.upgrade() {
                    with(&ui, |ui, st| {
                        st.query = q.clone();
                        rebuild(ui, st);
                    });
                }
            });
        });
    });
    let w = ui.as_weak();
    ui.on_games_show_hidden_changed(move |on| {
        if let Some(ui) = w.upgrade() {
            with(&ui, |ui, st| {
                st.show_hidden = on;
                rebuild(ui, st);
            });
        }
    });
    let w = ui.as_weak();
    ui.on_games_viewport(move |first, last| {
        if let Some(ui) = w.upgrade() {
            with(&ui, |ui, st| on_viewport(ui, st, first.max(0) as usize, last.max(0) as usize));
        }
    });
    let w = ui.as_weak();
    ui.on_games_focus_changed(move |i| {
        if let Some(ui) = w.upgrade() {
            with(&ui, |ui, st| {
                st.focus = i;
                update_hero(ui, st);
            });
        }
    });
    let w = ui.as_weak();
    ui.on_games_play(move |k| {
        if let Some(ui) = w.upgrade() {
            with(&ui, |ui, st| play(ui, st, k.as_str()));
        }
    });
    let w = ui.as_weak();
    ui.on_games_record(move |k| {
        if let Some(ui) = w.upgrade() {
            with(&ui, |ui, st| record(ui, st, k.as_str()));
        }
    });
    let w = ui.as_weak();
    ui.on_games_hide(move |k, hide| {
        if let Some(ui) = w.upgrade() {
            with(&ui, |ui, st| hide_game(ui, st, k.as_str(), hide));
        }
    });
    let w = ui.as_weak();
    ui.on_game_sync_now(move || {
        if let Some(ui) = w.upgrade() {
            with(&ui, |ui, st| {
                close_dialog(ui, st);
                save_db(ui, st, |g| g.choice = GameDbChoice::Yes);
                apply_db(ui);
                start_sync(ui, st);
            });
        }
    });
    let w = ui.as_weak();
    ui.on_game_sync_later(move || {
        if let Some(ui) = w.upgrade() {
            with(&ui, |ui, st| {
                close_dialog(ui, st);
                snooze(ui, st);
            });
        }
    });
    let w = ui.as_weak();
    ui.on_game_sync_never(move || {
        if let Some(ui) = w.upgrade() {
            with(&ui, |ui, st| {
                close_dialog(ui, st);
                ui.set_game_hint_visible(false);
                save_db(ui, st, |g| g.choice = GameDbChoice::Never);
                apply_db(ui);
            });
        }
    });
    let w = ui.as_weak();
    ui.on_game_hint_update(move || {
        if let Some(ui) = w.upgrade() {
            with(&ui, |ui, st| {
                ui.set_game_hint_visible(false);
                start_sync(ui, st);
            });
        }
    });
    let w = ui.as_weak();
    ui.on_game_hint_dismiss(move || {
        if let Some(ui) = w.upgrade() {
            with(&ui, |ui, st| {
                ui.set_game_hint_visible(false);
                snooze(ui, st);
            });
        }
    });
    let w = ui.as_weak();
    ui.on_game_db_update(move || {
        if let Some(ui) = w.upgrade() {
            with(&ui, |ui, st| start_sync(ui, st));
        }
    });
    let w = ui.as_weak();
    ui.on_game_db_change(move || {
        if let Some(ui) = w.upgrade() {
            with(&ui, |ui, st| {
                save_db(ui, st, |g| {
                    g.choice = GameDbChoice::Ask;
                    g.dismissed_until = None;
                });
                apply_db(ui);
                open_dialog(ui, st);
            });
        }
    });
}

// ---------------------------------------------------------------- game database freshness

fn apply_db(ui: &App) {
    ui.set_game_db_mode(match super::settings::game_db().choice {
        GameDbChoice::Ask => 0,
        GameDbChoice::Yes => 1,
        GameDbChoice::Never => 2,
    });
}

fn save_db(ui: &App, st: &State, f: impl FnOnce(&mut super::settings::GameDb)) {
    if super::settings::update_game_db(ui, &st.deps.settings_path, f).is_err() {
        ui.set_games_status(SETTINGS_FAILED.into());
    }
}

fn snooze(ui: &App, st: &State) {
    let until = (st.deps.unix_now)() + sync::SNOOZE_SECS;
    save_db(ui, st, |g| g.dismissed_until = Some(until));
}

fn dialog_copy(st: &State) -> (String, String) {
    let text = sync::dialog_text(missing_appids(&st.games, &st.deps.art_dir).len());
    let (title, detail) = text.split_once('\n').unwrap_or((text.as_str(), ""));
    (title.to_string(), detail.to_string())
}

fn open_dialog(ui: &App, st: &mut State) {
    let (title, detail) = dialog_copy(st);
    ui.set_game_sync_title(title.into());
    ui.set_game_sync_detail(detail.into());
    // reset on every open: a dialog reopened in the same turn can never start armed
    ui.set_game_sync_armed(false);
    ui.set_game_sync_open(true);
    let w = ui.as_weak();
    st.arm_timer.start(TimerMode::SingleShot, SYNC_ARM, move || {
        if let Some(ui) = w.upgrade() {
            if ui.get_game_sync_open() {
                ui.set_game_sync_armed(true);
            }
        }
    });
}

fn close_dialog(ui: &App, st: &mut State) {
    st.arm_timer.stop();
    ui.set_game_sync_open(false);
    ui.set_game_sync_armed(false);
}

/// The page was entered: the first-entry question when it is due, else maybe the hint (once per visit).
fn on_entered(ui: &App, st: &mut State) {
    st.hint_done = false;
    ui.set_game_hint_visible(false);
    apply_db(ui);
    let g = super::settings::game_db();
    if sync::first_run_action(g.choice, g.dismissed_until, (st.deps.unix_now)()) == FirstRun::ShowDialog {
        open_dialog(ui, st);
    } else {
        refresh_hint(ui, st);
    }
}

/// Shows the hint when its rules say so (and it was not shown yet this visit); hides it when a game or a recording starts.
fn refresh_hint(ui: &App, st: &mut State) {
    let busy = ui.get_recording() || ui.get_busy() || st.recording.is_some() || st.sync_busy.load(Ordering::SeqCst) || st.sync_waiting;
    if !st.running.is_empty() || busy {
        ui.set_game_hint_visible(false);
        return;
    }
    if st.hint_done || ui.get_page() != PAGE || ui.get_games_loading() || ui.get_game_sync_open() {
        return;
    }
    let g = super::settings::game_db();
    let h = sync::hint_state(&HintInput {
        choice: g.choice,
        last_synced: g.last_synced,
        dismissed_until: g.dismissed_until,
        missing_art: missing_appids(&st.games, &st.deps.art_dir).len(),
        game_running: !st.running.is_empty(),
        recording: busy,
        window_visible: !super::visible::is_minimized(),
        now: (st.deps.unix_now)(),
    });
    if h != Hint::Hidden {
        st.hint_done = true;
        ui.set_game_hint_text(sync::hint_text(&h).into());
        ui.set_game_hint_visible(true);
    }
}

/// "Sync now", the hint's button or the header's: a local rescan first, then the art lookup. Never while a game or a
/// recording runs, never unless the user chose it.
fn start_sync(ui: &App, st: &mut State) {
    let empty = st.deps.art_dir.as_os_str().is_empty();
    if super::settings::game_db().choice != GameDbChoice::Yes || empty || st.sync_waiting || st.sync_busy.load(Ordering::SeqCst) {
        return;
    }
    if !st.running.is_empty() || ui.get_recording() || ui.get_busy() || st.recording.is_some() {
        ui.set_games_status(SYNC_WAIT.into());
        return;
    }
    st.sync_waiting = true;
    st.sync_note = SYNC_RUNNING.into();
    ui.set_game_sync_running(true);
    ui.set_games_status(SYNC_RUNNING.into());
    send_lib(st, Cmd::Rescan { force: false });
}

/// The rescan landed: look the missing posters up on a worker.
fn launch_sync(ui: &App, st: &mut State) {
    let ids = missing_appids(&st.games, &st.deps.art_dir);
    let cancel = Arc::new(AtomicBool::new(ui.get_recording() || ui.get_busy() || st.recording.is_some() || !st.running.is_empty()));
    if let Ok(mut g) = SYNC_CANCEL.lock() {
        *g = Some(cancel.clone());
    }
    st.sync_busy.store(true, Ordering::SeqCst);
    st.job_pending.fetch_add(1, Ordering::SeqCst);
    let (fetch, dir, bg, weak, pending) = (st.deps.fetch.clone(), st.deps.art_dir.clone(), st.deps.background, ui.as_weak(), st.job_pending.clone());
    let started = std::thread::Builder::new().name("game-sync".into()).spawn(move || {
        background_priority(bg);
        let report = sync::sync_art(&ids, &*fetch, &dir, &cancel);
        let _ = weak.upgrade_in_event_loop(move |ui| on_sync_done(&ui, report));
        pending.fetch_sub(1, Ordering::SeqCst);
    });
    if started.is_err() {
        st.job_pending.fetch_sub(1, Ordering::SeqCst);
        on_sync_done(ui, sync::spawn_failed());
    }
}

fn on_sync_done(ui: &App, r: sync::SyncReport) {
    with(ui, |ui, st| {
        st.sync_busy.store(false, Ordering::SeqCst);
        if let Ok(mut g) = SYNC_CANCEL.lock() {
            *g = None;
        }
        ui.set_game_sync_running(false);
        st.sync_note = sync::status_text(&r);
        ui.set_games_status(st.sync_note.as_str().into());
        // an offline, throttled or paused run keeps the old date: the next visit may try again
        let (synced, snoozed) = sync::db_after_sync(&r, (st.deps.unix_now)());
        if synced.is_some() || snoozed.is_some() {
            save_db(ui, st, |g| {
                if synced.is_some() {
                    g.last_synced = synced;
                }
                if snoozed.is_some() {
                    g.dismissed_until = snoozed;
                }
            });
        }
        if r.fetched > 0 {
            // the new posters are picked up from the art folder
            send_lib(st, Cmd::Rescan { force: false });
        }
    });
}

fn send_lib(st: &State, c: Cmd) {
    st.lib_pending.fetch_add(1, Ordering::SeqCst);
    if st.lib_tx.send(c).is_err() {
        st.lib_pending.fetch_sub(1, Ordering::SeqCst);
    }
}

fn on_snapshot(ui: &App, snap: Snapshot) {
    with(ui, |ui, st| {
        let old = std::mem::replace(&mut st.games, snap.games);
        // a Hide the worker has not seen yet stays as the user left it
        if snap.hide_seq >= st.hide_sent {
            st.hidden = snap.hidden;
        }
        st.roots = snap.roots;
        st.poll_games = Arc::new(st.games.iter().filter(|g| !g.exe_names.is_empty()).cloned().collect());
        if snap.rescan {
            // files may have been replaced under the same path: everything is looked at again
            st.textures = ByteLru::new(art::TEXTURE_BUDGET);
            st.failed.clear();
        } else {
            // only a game whose art or exe changed loses its pictures (a Hide must not decode everything again)
            let before: HashMap<&GameKey, &Game> = old.iter().map(|g| (&g.key, g)).collect();
            let changed: HashSet<GameKey> = st.games.iter().filter(|g| before.get(&g.key).is_some_and(|o| (&o.art_poster, &o.art_hero, &o.install_dir, &o.exe_names) != (&g.art_poster, &g.art_hero, &g.install_dir, &g.exe_names))).map(|g| g.key.clone()).collect();
            if !changed.is_empty() {
                st.textures.retain(|k| !changed.contains(&k.0));
                st.failed.retain(|k| !changed.contains(&k.0));
            }
        }
        ui.set_games_loading(snap.scanning);
        ui.set_games_status(if snap.status.is_empty() { st.sync_note.as_str().into() } else { snap.status.into() });
        ui.set_games_total(st.games.len() as i32);
        rebuild(ui, st);
        if snap.rescan && st.sync_waiting {
            st.sync_waiting = false;
            launch_sync(ui, st);
        }
        if ui.get_game_sync_open() {
            let (title, detail) = dialog_copy(st);
            ui.set_game_sync_title(title.into());
            ui.set_game_sync_detail(detail.into());
        }
        if !snap.scanning {
            refresh_hint(ui, st);
        }
        // the list just arrived or changed: look at the processes now, not at the next tick
        if st.poll.running() {
            spawn_poll(ui, st);
        }
    });
}

/// Applies search, show-hidden and column count: new rows, new page generation, pictures for what is on screen.
fn rebuild(ui: &App, st: &mut State) {
    st.gen += 1;
    st.live_gen.store(st.gen, Ordering::SeqCst);
    st.inflight.clear();
    st.loaded_rows.clear();
    st.by_key = st.games.iter().enumerate().map(|(i, g)| (g.key.clone(), i)).collect();
    st.shown = filter(&st.games, &st.hidden, &st.query, st.show_hidden);
    st.chunk = ui.get_games_cols().max(1) as usize;
    let refs: Vec<&Game> = st.shown.iter().map(|&i| &st.games[i]).collect();
    st.pos.clear();
    st.row_models.clear();
    let mut rows = Vec::new();
    for (r, chunk) in rows_for(&refs, st.chunk).into_iter().enumerate() {
        let mut tiles = Vec::new();
        for (c, flat) in chunk.into_iter().enumerate() {
            let g = refs[flat];
            let mut t = tile(flat, g, st.hidden.contains(&g.key));
            mark(&st.recording, &st.running, &g.key, &mut t);
            if let Some(img) = st.textures.get(&(g.key.clone(), Kind::Poster)) {
                t.poster = img.clone();
                t.has_poster = true;
            }
            st.pos.insert(g.key.clone(), (r, c));
            tiles.push(t);
        }
        let m = Rc::new(VecModel::from(tiles));
        rows.push(GameRow { tiles: ModelRc::from(m.clone()) });
        st.row_models.push(m);
    }
    st.rows_model.set_vec(rows);
    ui.set_games_count(st.shown.len() as i32);
    ui.set_games_total(st.games.len() as i32);
    st.focus = if st.shown.is_empty() { -1 } else { st.focus.clamp(0, st.shown.len() as i32 - 1) };
    ui.set_games_focus(st.focus);
    update_hero(ui, st);
    refresh_requests(ui, st);
}

fn on_viewport(ui: &App, st: &mut State, first: usize, last: usize) {
    if ui.get_page() != PAGE {
        return;
    }
    // the column count changed (a resize): rows are cut again
    // (cut once after the drag settles: each rebuild drops the in-flight pictures)
    if ui.get_games_cols().max(1) as usize != st.chunk {
        let w = ui.as_weak();
        st.cols_timer.start(TimerMode::SingleShot, COLS_DEBOUNCE, move || {
            if let Some(ui) = w.upgrade() {
                with(&ui, |ui, st| {
                    if ui.get_games_cols().max(1) as usize != st.chunk {
                        rebuild(ui, st);
                    }
                });
            }
        });
    }
    st.range = (first, last.max(first));
    let (_, keep) = wanted_rows(first, last.max(first), st.row_models.len());
    let far: Vec<usize> = st.loaded_rows.iter().copied().filter(|r| !keep.contains(r)).collect();
    for r in far {
        st.loaded_rows.remove(&r);
        let m = &st.row_models[r];
        for c in 0..m.row_count() {
            if let Some(mut t) = m.row_data(c) {
                if t.has_poster || t.icon.size().width > 0 {
                    t.poster = Image::default();
                    t.has_poster = false;
                    t.icon = Image::default();
                    m.set_row_data(c, t);
                }
            }
        }
    }
    refresh_requests(ui, st);
}

/// Pictures for the rows near the viewport (cached ones are shown at once, the rest are queued).
fn refresh_requests(ui: &App, st: &mut State) {
    if ui.get_page() != PAGE || st.row_models.is_empty() {
        return;
    }
    let (want, _) = wanted_rows(st.range.0, st.range.1, st.row_models.len());
    for r in want {
        st.loaded_rows.insert(r);
        for c in 0..st.row_models[r].row_count() {
            let Some(mut t) = st.row_models[r].row_data(c) else { continue };
            let Some(key) = GameKey::parse(t.key.as_str()) else { continue };
            let Some(g) = st.by_key.get(&key).map(|&i| st.games[i].clone()) else { continue };
            let mut changed = false;
            if !t.has_poster {
                if let Some(img) = st.textures.get(&(key.clone(), Kind::Poster)) {
                    t.poster = img.clone();
                    t.has_poster = true;
                    changed = true;
                } else if g.art_poster.is_some() {
                    request(st, &g, Kind::Poster);
                }
            }
            if !t.has_poster && t.icon.size().width == 0 {
                if let Some(img) = st.textures.get(&(key.clone(), Kind::Icon)) {
                    t.icon = img.clone();
                    changed = true;
                } else if g.art_poster.is_none() || st.failed.contains(&(key.clone(), Kind::Poster)) {
                    request(st, &g, Kind::Icon);
                }
            }
            if changed {
                st.row_models[r].set_row_data(c, t);
            }
        }
    }
}

fn request(st: &mut State, g: &Game, kind: Kind) {
    let k = (g.key.clone(), kind);
    if st.inflight.contains(&k) || st.failed.contains(&k) {
        return;
    }
    let path = match kind {
        Kind::Poster => g.art_poster.clone(),
        Kind::Hero => g.art_hero.clone(),
        Kind::Icon => g.exe_names.first().and_then(|n| art::exe_path(&g.install_dir, n)),
    };
    let Some(path) = path else { return };
    // an exe icon is confined to the game's own folder; pictures to the art folders
    let roots = if kind == Kind::Icon { vec![g.install_dir.clone()] } else { st.roots.clone() };
    st.inflight.insert(k);
    st.jobs_sent += 1;
    st.job_pending.fetch_add(1, Ordering::SeqCst);
    if st.job_tx.send(Job { gen: st.gen, key: g.key.clone(), kind, path, roots }).is_err() {
        st.job_pending.fetch_sub(1, Ordering::SeqCst);
    }
}

fn on_decoded(ui: &App, gen: u64, key: GameKey, kind: Kind, px: Option<(u32, u32, Vec<u8>)>) {
    with(ui, |ui, st| {
        // a result of an older page generation is dropped
        if gen != st.gen {
            return;
        }
        st.inflight.remove(&(key.clone(), kind));
        let Some((w, h, data)) = px else {
            st.failed.insert((key.clone(), kind));
            // a poster that cannot be shown falls back to the exe icon
            if kind == Kind::Poster {
                refresh_requests(ui, st);
            }
            return;
        };
        let img = Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&data, w, h));
        st.textures.insert((key.clone(), kind), img.clone(), data.len());
        if kind != Kind::Hero {
            // a row that scrolled away meanwhile keeps its default picture (the texture stays cached)
            if let Some(&(r, c)) = st.pos.get(&key).filter(|(r, _)| st.loaded_rows.contains(r)) {
                if let Some(mut t) = st.row_models[r].row_data(c) {
                    if kind == Kind::Poster {
                        t.poster = img.clone();
                        t.has_poster = true;
                    } else {
                        t.icon = img.clone();
                    }
                    st.row_models[r].set_row_data(c, t);
                }
            }
        }
        if st.hero_key.as_ref() == Some(&key) {
            update_hero(ui, st);
        }
    });
}

/// The hero shows the focused game: its tile, hero art when there is some, and its pictures are requested.
fn update_hero(ui: &App, st: &mut State) {
    let g = usize::try_from(st.focus).ok().and_then(|i| st.shown.get(i).map(|&gi| (i, st.games[gi].clone())));
    let Some((i, g)) = g else {
        st.hero_key = None;
        ui.set_games_hero(GameTile::default());
        ui.set_games_hero_art(Image::default());
        return;
    };
    st.hero_key = Some(g.key.clone());
    let mut t = tile(i, &g, st.hidden.contains(&g.key));
    mark(&st.recording, &st.running, &g.key, &mut t);
    if let Some(img) = st.textures.get(&(g.key.clone(), Kind::Poster)) {
        t.poster = img.clone();
        t.has_poster = true;
    }
    if let Some(img) = st.textures.get(&(g.key.clone(), Kind::Icon)) {
        t.icon = img.clone();
    }
    let has_poster = t.has_poster;
    ui.set_games_hero(t);
    let art = st.textures.get(&(g.key.clone(), Kind::Hero)).cloned();
    ui.set_games_hero_art(art.clone().unwrap_or_default());
    if ui.get_page() == PAGE {
        if !has_poster && g.art_poster.is_some() {
            request(st, &g, Kind::Poster);
        }
        if art.is_none() && g.art_hero.is_some() {
            request(st, &g, Kind::Hero);
        }
    }
}

fn play(ui: &App, st: &mut State, key: &str) {
    let now = (st.deps.clock)();
    if ui.get_busy() || st.last_launch.is_some_and(|t| now.saturating_duration_since(t) < LAUNCH_GAP) {
        return;
    }
    let game = GameKey::parse(key).filter(|k| !st.running.contains_key(k)).and_then(|k| st.games.iter().find(|g| g.key == k).cloned());
    let Some(g) = game.filter(|g| g.launch_uri().is_some()) else {
        ui.set_games_status(NO_LAUNCH.into());
        return;
    };
    st.last_launch = Some(now);
    // the launch window keeps the poll alive even if the user leaves the page
    apply_poll(ui, st);
    send_lib(st, Cmd::Played { key: g.key.clone(), at: unix_now() });
    let (shell, weak) = (st.deps.shell.clone(), ui.as_weak());
    st.job_pending.fetch_add(1, Ordering::SeqCst);
    let pending = st.job_pending.clone();
    let started = std::thread::Builder::new().name("game-launch".into()).spawn(move || {
        let r = launch::launch(&g, &*shell);
        if r.is_err() {
            let _ = weak.upgrade_in_event_loop(|ui| ui.set_games_status(LAUNCHER_FAILED.into()));
        }
        pending.fetch_sub(1, Ordering::SeqCst);
    });
    if started.is_err() {
        st.job_pending.fetch_sub(1, Ordering::SeqCst);
        ui.set_games_status(LAUNCHER_FAILED.into());
    }
}

/// A game that is recorded counts as live (so the hero keeps its button, now "Stop") and shows REC.
fn mark(recording: &Option<GameKey>, running: &BTreeMap<GameKey, Vec<u32>>, key: &GameKey, t: &mut GameTile) {
    t.recording = recording.as_ref() == Some(key);
    t.live = t.recording || running.contains_key(key);
}

/// The Record button: stops the recording of this game, else records its window (only while it is live).
fn record(ui: &App, st: &mut State, key: &str) {
    let Some(k) = GameKey::parse(key) else { return ui.set_games_status(recorder::i18n::tr(GAME_GONE).into_owned().into()) };
    if st.recording.as_ref() == Some(&k) {
        let _ = super::record::stop_from(ui, &st.ctx);
        return;
    }
    let Some(pids) = st.running.get(&k).cloned() else { return ui.set_games_status(recorder::i18n::tr(GAME_GONE).into_owned().into()) };
    let det = st.detector.clone();
    start_record(ui, st, k, pids, det);
}

/// Records the window of a live game; `det` holds the creation times of `pids`. Every early return says why.
fn start_record(ui: &App, st: &mut State, k: GameKey, pids: Vec<u32>, det: Arc<Mutex<Detector>>) {
    let Some(g) = st.games.iter().find(|g| g.key == k) else { return ui.set_games_status(recorder::i18n::tr(GAME_GONE).into_owned().into()) };
    if st.record_busy.swap(true, Ordering::SeqCst) {
        return ui.set_games_status(recorder::i18n::tr(REC_BUSY).into_owned().into());
    }
    // the process list and the window enumeration run on a worker; the result is posted back
    let (ctx, title, weak, busy, pending) = (st.ctx.clone(), g.title.clone(), ui.as_weak(), st.record_busy.clone(), st.job_pending.clone());
    pending.fetch_add(1, Ordering::SeqCst);
    let (busy2, pending2) = (busy.clone(), pending.clone());
    let started = std::thread::Builder::new().name("game-record".into()).spawn(move || {
        let stamps = det.lock().map(|d| d.stamps(&pids)).unwrap_or_default();
        let win = (ctx.hooks().window_finder)(&stamps);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            busy.store(false, Ordering::SeqCst);
            match win {
                None => ui.set_games_status(NO_WINDOW.into()),
                Some(w) => {
                    // the audio comes from the process that owns the chosen window
                    let start = GameStart { key: k.to_string(), title, pid: w.pid, pids: stamps, hwnd: w.hwnd, part: 1 };
                    if let Err(e) = super::record::start_game(&ui, &ctx, start) {
                        ui.set_games_status(e.into());
                    }
                }
            }
        });
        pending.fetch_sub(1, Ordering::SeqCst);
    });
    if started.is_err() {
        busy2.store(false, Ordering::SeqCst);
        pending2.fetch_sub(1, Ordering::SeqCst);
        ui.set_games_status(recorder::i18n::tr(REC_FAILED).into_owned().into());
    }
}

/// REC in Game mode: the game to record among those running (UI thread, pure). The one in front wins, else the only one.
pub fn pick_game(running: &[(String, Vec<u32>)], fg_pid: Option<u32>) -> Option<String> {
    let fg = fg_pid.and_then(|p| running.iter().find(|(_, pids)| pids.contains(&p)));
    match (fg, running) {
        (Some((k, _)), _) => Some(k.clone()),
        (None, [(k, _)]) => Some(k.clone()),
        _ => None,
    }
}

const REC_NOT_READY: &str = "The game list is busy. Try again in a moment."; // tr
const GAME_GONE: &str = "That game is no longer running."; // tr
const REC_BUSY: &str = "A game recording is already starting."; // tr
const REC_FAILED: &str = "Could not check for running games."; // tr
const GAME_HINT: &str = "Start a game from Games, or press F12 while the game is in front"; // tr

/// REC in Game mode: one process snapshot on a worker (no polling), then the Record path of the Games page.
pub fn record_running(ui: &App) {
    let hint = |ui: &App| {
        super::set_status(ui, recorder::i18n::tr(GAME_HINT).into_owned());
        ui.set_page(PAGE);
    };
    let not_ready = |ui: &App| super::set_status(ui, recorder::i18n::tr(REC_NOT_READY).into_owned());
    let Some((det, src, games, ctx, weak)) = with_state(ui, |st| (st.detector.clone(), st.deps.run.clone(), st.poll_games.clone(), st.ctx.clone(), ui.as_weak())) else { return not_ready(ui) };
    let started = std::thread::Builder::new().name("game-rec".into()).spawn(move || {
        // a copy: the page's own detector keeps what it saw, so its next poll still reports a game that just started
        let mut snap = det.lock().map(|d| d.clone()).unwrap_or_default();
        let found = snap.poll(&games, &*src);
        let fg = (ctx.hooks().foreground_pid)();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let list: Vec<(String, Vec<u32>)> = found.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
            let picked = pick_game(&list, fg).and_then(|k| GameKey::parse(&k)).and_then(|k| found.get(&k).cloned().map(|p| (k, p)));
            let Some((k, pids)) = picked else { return hint(&ui) };
            ui.set_page(PAGE);
            let snap = Arc::new(Mutex::new(snap));
            match state().as_ref().and_then(|s| s.try_borrow_mut().ok()) {
                Some(mut st) => start_record(&ui, &mut st, k, pids, snap),
                None => not_ready(&ui),
            }
        });
    });
    if started.is_err() {
        super::set_status(ui, recorder::i18n::tr(REC_FAILED).into_owned());
    }
}

fn with_state<R>(_ui: &App, f: impl FnOnce(&State) -> R) -> Option<R> {
    state()?.try_borrow().ok().map(|s| f(&s))
}

/// A game recording started or ended: the badge and the hero button follow, and the poll stops or resumes.
pub fn recording_changed(ui: &App, key: Option<GameKey>) {
    with(ui, |ui, st| {
        st.recording = key;
        apply_poll(ui, st);
        apply_live(ui, st);
        refresh_hint(ui, st);
    });
}

/// The `game` of an agent `status`: the game being recorded (a clean library title), None otherwise. A game that
/// merely runs is not reported: what the user plays is not the agent's business until it is recorded.
pub fn status_game(ctx: &Ctx) -> Option<String> {
    ctx.game().map(|g| recorder::games::record::clean_title(&g.title))
}

fn hide_game(ui: &App, st: &mut State, key: &str, hide: bool) {
    let Some(k) = GameKey::parse(key).filter(|k| st.games.iter().any(|g| &g.key == k)) else { return };
    if hide {
        st.hidden.insert(k.clone());
    } else {
        st.hidden.remove(&k);
    }
    st.hide_sent += 1;
    let seq = st.hide_sent;
    send_lib(st, Cmd::Hide { key: k, hidden: hide, seq });
    rebuild(ui, st);
}

// ---------------------------------------------------------------- run detection

fn poll_wanted(ui: &App, st: &State) -> bool {
    run::should_poll(ui.get_page() == PAGE, super::visible::is_minimized(), st.last_launch, (st.deps.clock)(), st.recording.is_some())
}

/// The page, the window or the launch window changed: start or stop the poll.
pub fn reevaluate(ui: &App) {
    with(ui, apply_poll);
}

fn apply_poll(ui: &App, st: &mut State) {
    if !poll_wanted(ui, st) {
        st.poll.stop();
        // nobody is watching: a stale LIVE badge must not greet the user when the page opens again
        if !st.running.is_empty() {
            st.running.clear();
            apply_live(ui, st);
        }
    } else if !st.poll.running() {
        let w = ui.as_weak();
        st.poll.start(TimerMode::Repeated, run::POLL, move || {
            if let Some(ui) = w.upgrade() {
                tick(&ui);
            }
        });
        spawn_poll(ui, st);
    }
}

/// One timer tick: stops itself when nothing is wanted any more, else takes a snapshot off the UI thread.
fn tick(ui: &App) {
    with(ui, |ui, st| if poll_wanted(ui, st) { spawn_poll(ui, st) } else { apply_poll(ui, st) });
}

/// The process snapshot and the matching run on a worker; a poll still running skips this tick.
fn spawn_poll(ui: &App, st: &mut State) {
    if st.poll_games.is_empty() || st.poll_busy.swap(true, Ordering::SeqCst) {
        return;
    }
    let (det, src, games, busy, pending, weak, bg) = (st.detector.clone(), st.deps.run.clone(), st.poll_games.clone(), st.poll_busy.clone(), st.job_pending.clone(), ui.as_weak(), st.deps.background);
    pending.fetch_add(1, Ordering::SeqCst);
    let (busy2, pending2) = (busy.clone(), pending.clone());
    let started = std::thread::Builder::new().name("game-run".into()).spawn(move || {
        background_priority(bg);
        let found = det.lock().map(|mut d| d.poll(&games, &*src));
        busy.store(false, Ordering::SeqCst);
        if let Ok(found) = found {
            let _ = weak.upgrade_in_event_loop(move |ui| on_running(&ui, found));
        }
        pending.fetch_sub(1, Ordering::SeqCst);
    });
    if started.is_err() {
        busy2.store(false, Ordering::SeqCst);
        pending2.fetch_sub(1, Ordering::SeqCst);
    }
}

fn on_running(ui: &App, found: BTreeMap<GameKey, Vec<u32>>) {
    with(ui, |ui, st| {
        // a result that lands after the poll stopped is stale
        if st.poll.running() && st.running != found {
            st.running = found;
            apply_live(ui, st);
            // a game started: the hint steps aside
            refresh_hint(ui, st);
        }
    });
}

/// Sets `live` on the tiles whose state differs from `st.running` (no rebuild: scroll and pictures stay).
fn apply_live(ui: &App, st: &mut State) {
    for (key, &(r, c)) in &st.pos {
        let mut want = GameTile::default();
        mark(&st.recording, &st.running, key, &mut want);
        if let Some(mut t) = st.row_models.get(r).and_then(|m| m.row_data(c)).filter(|t| (t.live, t.recording) != (want.live, want.recording)) {
            (t.live, t.recording) = (want.live, want.recording);
            st.row_models[r].set_row_data(c, t);
        }
    }
    update_hero(ui, st);
}

/// Games that run now: key, title and process ids (what the agent status and a recording need).
#[allow(dead_code)]
pub fn running_games() -> Vec<(GameKey, String, Vec<u32>)> {
    let Some(st) = state() else { return Vec::new() };
    let s = st.borrow();
    s.running.iter().filter_map(|(k, p)| s.games.iter().find(|g| &g.key == k).map(|g| (k.clone(), g.title.clone(), p.clone()))).collect()
}

#[cfg(test)]
pub fn poll_timer_running() -> bool {
    state().is_some_and(|s| s.borrow().poll.running())
}

#[cfg(test)]
#[path = "games_tests.rs"]
mod tests;
