//! The Games page without a toolkit. The library (cached games, discovery, Hide) lives on ONE worker thread that is
//! also the only writer of `library.json`; poster pictures are decoded on two more workers and only the pictures of
//! the rows near the viewport are ever requested. `Controller` holds the page's state: the front end feeds it input and
//! `GamesEvent`s, owns the timers (`Timers`) and draws what `take_changes` names. Everything below `GamesDeps` is
//! reachable in tests with fakes: no scan, launch or network touches the real machine there.

use crate::app::record::{self, game::GameStart, Ctx, Host};
use crate::app::settings::GameDb;
use crate::games::art::{self, ByteLru, ConfinedSys};
use crate::games::net::{CurlFetch, Fetch};
use crate::games::run::{self, Detector, RunSources};
use crate::games::sync::{self, FirstRun, Hint, HintInput};
use crate::games::{self, launch, norm, steam, Game, GameKey, Library, Scan, Source};
use crate::settings::GameDbChoice;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const DEBOUNCE: Duration = Duration::from_millis(150);
/// A window drag reports a new column count many times; the rows are cut once, this long after the last report.
pub const COLS_DEBOUNCE: Duration = Duration::from_millis(100);
/// Clicks on Play this soon after a launch are ignored (a double click must not start the game twice).
pub const LAUNCH_GAP: Duration = Duration::from_secs(2);
/// Hero art is decoded to this size (the design's 1280 x 412 hero; the band crops it to its own shape).
pub const HERO_W: u32 = 1280;
pub const HERO_H: u32 = 412;
pub const ICON: u32 = 64;
/// Fixed texts: nothing from a file, an error or a path ever reaches the status line.
pub const SAVE_FAILED: &str = "Could not save the game list."; // tr
pub const NO_LAUNCH: &str = "This game cannot be launched."; // tr
pub const NO_WINDOW: &str = "Could not find the game window. Bring the game to the front and try again."; // tr
pub const LAUNCHER_FAILED: &str = "The launcher could not be started."; // tr
pub const SETTINGS_FAILED: &str = "Could not save the settings."; // tr
pub const SYNC_RUNNING: &str = "Updating game art…"; // tr
pub const SYNC_WAIT: &str = "Art update waits until the game or recording ends."; // tr
/// Enter and Space and the buttons with effects stay dead this long after the first-entry dialog opens.
pub const SYNC_ARM: Duration = Duration::from_millis(500);

/// Everything the page needs from the machine, injectable for tests.
#[allow(clippy::type_complexity, reason = "boxed or Arc callback types, used once each")]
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
        let art_dir = sync::default_art_dir().unwrap_or_default();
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
            settings_path: crate::settings::Settings::default_path(),
        }
    }
}

/// `ShellExecuteW` wants COM on the calling thread and the handler may run on it after the call returns (the Videos
/// page lingers the same way); this runs on the launch worker, never the UI thread.
#[cfg(windows)]
pub fn real_shell(uri: &str) -> Result<(), String> {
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
pub fn real_shell(uri: &str) -> Result<(), String> {
    launch::shell_open_uri(uri)
}

/// Below-normal CPU, I/O and memory priority for the calling worker thread.
pub fn background_priority(on: bool) {
    if on {
        crate::platform::thread::background_priority();
    }
}

// ---------------------------------------------------------------- library worker

pub enum Cmd {
    Load,
    /// `force`: every game's exe list is read again (the Rescan button); otherwise a cached list is reused.
    Rescan { force: bool },
    Hide { key: GameKey, hidden: bool, seq: u64 },
    Played { key: GameKey, at: i64 },
    Quit,
}

/// What the library worker hands to the UI.
pub struct Snapshot {
    pub games: Vec<Game>,
    pub hidden: BTreeSet<GameKey>,
    pub roots: Vec<PathBuf>,
    pub status: &'static str,
    pub scanning: bool,
    /// The result of a Rescan: pictures and failures are tried again.
    pub rescan: bool,
    /// The last Hide command this snapshot includes.
    pub hide_seq: u64,
}

pub fn roots_for(deps: &GamesDeps, steam: &Option<PathBuf>) -> Vec<PathBuf> {
    steam.iter().map(|r| r.join("appcache").join("librarycache")).chain(Some(deps.art_dir.clone()).filter(|d| !d.as_os_str().is_empty())).collect()
}

/// The only thread that touches `library.json`: commands run one after the other, so a Hide that arrives during a
/// scan is applied to the scanned (newest) state and two saves can never collide on the temp file.
pub fn library_worker(rx: Receiver<Cmd>, deps: Arc<GamesDeps>, cancel: Arc<AtomicBool>, pending: Arc<AtomicUsize>, land: impl Fn(Snapshot)) {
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
pub enum Kind {
    Poster,
    Hero,
    Icon,
}

pub struct Job {
    pub gen: u64,
    pub key: GameKey,
    pub kind: Kind,
    pub path: PathBuf,
    pub roots: Vec<PathBuf>,
}

/// Decodes one picture; None for anything that is not a plain image file inside the allowed folders.
pub fn run_job(j: &Job) -> Option<(u32, u32, Vec<u8>)> {
    if j.kind == Kind::Icon {
        return art::exe_icon_rgba(&j.path, &j.roots, ICON);
    }
    let bytes = art::read_confined(&j.path, &j.roots, art::MAX_IMAGE)?;
    let (w, h) = if j.kind == Kind::Hero { (HERO_W, HERO_H) } else { (art::TILE_W, art::TILE_H) };
    art::decode_scaled(&bytes, w, h).ok()
}

pub fn spawn_decoders(rx: Receiver<Job>, background: bool, live_gen: Arc<AtomicU64>, pending: Arc<AtomicUsize>, land: impl Fn(u64, GameKey, Kind, Option<(u32, u32, Vec<u8>)>) + Send + Clone + 'static) {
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
pub fn wanted_rows(first: usize, last: usize, n_rows: usize) -> (std::ops::RangeInclusive<usize>, std::ops::RangeInclusive<usize>) {
    let clamp = |lo: usize, hi: usize| lo.min(n_rows.saturating_sub(1))..=hi.min(n_rows.saturating_sub(1));
    (clamp(first.saturating_sub(1), last + 1), clamp(first.saturating_sub(3), last + 3))
}

pub fn tint(key: &GameKey) -> i32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in key.to_string().bytes() {
        h = (h ^ u32::from(b)).wrapping_mul(0x0100_0193);
    }
    (h % 6) as i32
}

/// Steam games that still need a poster: none found locally and none stored by an earlier sync.
pub fn missing_appids(games: &[Game], art_dir: &Path) -> Vec<u32> {
    let stored = |id: u32| !art_dir.as_os_str().is_empty() && sync::has_art(art_dir, id);
    games.iter().filter(|g| g.key.source == Source::Steam && g.art_poster.is_none()).filter_map(|g| g.key.id.parse::<u32>().ok()).filter(|&id| !stored(id)).collect()
}

pub fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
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

pub const REC_NOT_READY: &str = "The game list is busy. Try again in a moment."; // tr
pub const GAME_GONE: &str = "That game is no longer running."; // tr
pub const REC_BUSY: &str = "A game recording is already starting."; // tr
pub const REC_FAILED: &str = "Could not check for running games."; // tr
pub const GAME_HINT: &str = "Start a game from Games, or press F12 while the game is in front"; // tr


/// One tile of a row (or the hero). The pictures stay on the tile until its row scrolls far away.
#[derive(Clone)]
pub struct Tile<I> {
    pub idx: i32,
    pub key: String,
    pub title: String,
    pub source: &'static str,
    pub poster: Option<I>,
    pub icon: Option<I>,
    pub live: bool,
    pub recording: bool,
    pub hidden: bool,
    pub tint: i32,
    pub letter: String,
}

fn tile<I>(idx: usize, g: &Game, hidden: bool) -> Tile<I> {
    Tile {
        idx: idx as i32,
        key: g.key.to_string(),
        title: g.title.clone(),
        source: if g.key.source == Source::Steam { "Steam" } else { "Epic Games" },
        poster: None,
        icon: None,
        live: false,
        recording: false,
        hidden,
        tint: tint(&g.key),
        letter: g.title.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect::<String>()).unwrap_or_else(|| "?".into()),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TimerId {
    Debounce,
    Cols,
    Poll,
    Arm,
}

/// The front end's timers; a timer that fires is fed back as `GamesEvent::Timer`. Only `Poll` repeats.
pub trait Timers {
    fn start(&self, id: TimerId, after: Duration, repeat: bool);
    fn stop(&self, id: TimerId);
}

/// What the window says right now, and the saved game database keys.
pub struct Env<'a> {
    pub page_shown: bool,
    pub minimized: bool,
    pub busy: bool,
    pub recording: bool,
    pub cols: usize,
    pub db: &'a mut GameDb,
    pub save_db: &'a dyn Fn(GameDb) -> Result<(), String>,
}

/// A window search for a Record click came back (`win` None: not found).
pub struct Found {
    pub key: String,
    pub title: String,
    pub stamps: Vec<(u32, u64)>,
    pub win: Option<run::GameWin>,
    pub ctx: Ctx,
    /// Cleared by `start_found`: until then another Record click answers "already starting".
    busy: Arc<AtomicBool>,
}

/// What the workers and timers send back to the UI thread.
pub enum GamesEvent {
    Snapshot(Snapshot),
    Decoded(u64, GameKey, Kind, Option<(u32, u32, Vec<u8>)>),
    Running(BTreeMap<GameKey, Vec<u32>>),
    SyncDone(sync::SyncReport),
    Timer(TimerId),
    Status(&'static str),
    /// Not for `on_event`: the front end hands it to `start_found` while the controller is not borrowed.
    Record(Found),
    /// REC in Game mode: what one process snapshot found, and the process in front.
    Picked { found: BTreeMap<GameKey, Vec<u32>>, fg: Option<u32>, det: Box<Detector> },
}

/// What `on_event` leaves to the front end.
#[derive(Debug, PartialEq)]
pub enum Action {
    /// REC in Game mode found no game: say `GAME_HINT` and show the page.
    Hint,
    /// REC in Game mode picked a game: show the page.
    ShowPage,
}

/// What was written since the last `take_changes`.
#[derive(Default)]
pub struct Changes {
    /// The rows were cut again (also the counts and the focus).
    pub rows: bool,
    /// Single tiles as (row, column).
    pub tiles: Vec<(usize, usize)>,
    pub hero: bool,
    pub status: bool,
    pub loading: bool,
    pub hint: bool,
    pub dialog: bool,
    pub armed: bool,
    pub sync_running: bool,
    pub db_mode: bool,
}

pub type Post = Arc<dyn Fn(GamesEvent) -> bool + Send + Sync>;

pub struct Controller<I> {
    pub deps: Arc<GamesDeps>,
    post: Post,
    timers: Box<dyn Timers>,
    make: fn(u32, u32, Vec<u8>) -> I,
    pub lib_tx: Sender<Cmd>,
    pub job_tx: Sender<Job>,
    pub lib_pending: Arc<AtomicUsize>,
    pub job_pending: Arc<AtomicUsize>,
    pub live_gen: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    pub gen: u64,
    pub games: Vec<Game>,
    pub hidden: BTreeSet<GameKey>,
    pub roots: Vec<PathBuf>,
    pub query: String,
    pending_query: String,
    pub show_hidden: bool,
    /// indices into `games`, in display order
    pub shown: Vec<usize>,
    pub chunk: usize,
    pub rows: Vec<Vec<Tile<I>>>,
    pub pos: HashMap<GameKey, (usize, usize)>,
    pub loaded_rows: BTreeSet<usize>,
    /// game key -> index into `games`, built by `rebuild`
    pub by_key: HashMap<GameKey, usize>,
    pub range: (usize, usize),
    pub textures: ByteLru<(GameKey, Kind), I>,
    evicted: Vec<I>,
    pub inflight: HashSet<(GameKey, Kind)>,
    pub failed: HashSet<(GameKey, Kind)>,
    pub focus: i32,
    pub hero_key: Option<GameKey>,
    pub hero: Option<Tile<I>>,
    pub hero_art: Option<I>,
    pub status: String,
    pub loading: bool,
    pub total: i32,
    pub hint: Option<String>,
    pub sync_dialog: Option<(String, String)>,
    pub sync_armed: bool,
    pub sync_running: bool,
    pub db_mode: i32,
    pub started: bool,
    pub hide_sent: u64,
    pub last_launch: Option<Instant>,
    /// Games that run right now (`pids`), from the last poll; empty while nothing polls.
    pub running: BTreeMap<GameKey, Vec<u32>>,
    /// The game being recorded (set by the recording, never by a poll).
    pub recording: Option<GameKey>,
    pub ctx: Ctx,
    /// The run poll timer is on: started and stopped by `apply_poll` only.
    pub polling: bool,
    pub poll_busy: Arc<AtomicBool>,
    /// A Record click is looking for the window on a worker.
    pub record_busy: Arc<AtomicBool>,
    pub detector: Arc<Mutex<Detector>>,
    /// The games that have exe names, the only ones a poll can match.
    pub poll_games: Arc<Vec<Game>>,
    /// Picture jobs queued so far (tests pin that each picture is decoded once).
    pub jobs_sent: u64,
    /// "Sync now" waits for the rescan that precedes the art lookup.
    pub sync_waiting: bool,
    pub sync_busy: Arc<AtomicBool>,
    /// What the last art sync said; shown while the library has no status of its own.
    pub sync_note: String,
    /// The hint was shown (or answered) during this visit of the page.
    pub hint_done: bool,
    changes: Changes,
}

/// The running art sync's cancel flag (a global, so `cancel_sync` needs no page state: it is called from the
/// recording start, possibly while the page state is borrowed).
pub static SYNC_CANCEL: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

/// A recording starts: a running art sync stops at its next request.
pub fn cancel_sync() {
    if let Some(c) = SYNC_CANCEL.lock().ok().and_then(|g| g.clone()) {
        c.store(true, Ordering::SeqCst);
    }
}

/// Cancels a running scan and stops the workers.
impl<I> Drop for Controller<I> {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        self.lib_pending.fetch_add(1, Ordering::SeqCst);
        let _ = self.lib_tx.send(Cmd::Quit);
    }
}

pub fn send_lib<I>(st: &Controller<I>, c: Cmd) {
    st.lib_pending.fetch_add(1, Ordering::SeqCst);
    if st.lib_tx.send(c).is_err() {
        st.lib_pending.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Starts recording the found window. Returns what the page's status line should say, if anything. The controller must
/// not be borrowed: a start reports back through `recording_changed`.
pub fn start_found(h: &dyn Host, f: Found) -> Option<String> {
    f.busy.store(false, Ordering::SeqCst);
    match f.win {
        None => Some(NO_WINDOW.into()),
        Some(w) => {
            // the audio comes from the process that owns the chosen window
            let start = GameStart { key: f.key, title: f.title, pid: w.pid, pids: f.stamps, hwnd: w.hwnd, part: 1 };
            record::start_game(h, &f.ctx, start).err()
        }
    }
}

/// The `game` of an agent `status`: the game being recorded (a clean library title), None otherwise. A game that
/// merely runs is not reported: what the user plays is not the agent's business until it is recorded.
pub fn status_game(ctx: &Ctx) -> Option<String> {
    ctx.game().map(|g| crate::games::record::clean_title(&g.title))
}

/// A game that is recorded counts as live (so the hero keeps its button, now "Stop") and shows REC.
fn mark<I>(recording: &Option<GameKey>, running: &BTreeMap<GameKey, Vec<u32>>, key: &GameKey, t: &mut Tile<I>) {
    t.recording = recording.as_ref() == Some(key);
    t.live = t.recording || running.contains_key(key);
}

fn tr(s: &'static str) -> String {
    crate::i18n::tr(s).into_owned()
}

impl<I: Clone> Controller<I> {
    // every write is marked: the front end redraws exactly what was written, when it was written
    pub fn say(&mut self, s: impl Into<String>) {
        self.status = s.into();
        self.changes.status = true;
    }
    fn set_hint(&mut self, h: Option<String>) {
        self.hint = h;
        self.changes.hint = true;
    }
    fn set_dialog(&mut self, d: Option<(String, String)>) {
        self.sync_dialog = d;
        self.changes.dialog = true;
    }
    fn set_armed(&mut self, on: bool) {
        self.sync_armed = on;
        self.changes.armed = true;
    }
    fn set_sync_running(&mut self, on: bool) {
        self.sync_running = on;
        self.changes.sync_running = true;
    }
    fn set_loading(&mut self, on: bool) {
        self.loading = on;
        self.changes.loading = true;
    }
    fn set_db_mode(&mut self, mode: i32) {
        self.db_mode = mode;
        self.changes.db_mode = true;
    }

    /// Starts the library and picture workers; nothing is loaded before `shown`.
    pub fn new(deps: GamesDeps, ctx: Ctx, post: Post, timers: Box<dyn Timers>, make: fn(u32, u32, Vec<u8>) -> I) -> Self {
        let deps = Arc::new(deps);
        let (lib_tx, lib_rx) = channel();
        let (job_tx, job_rx) = channel();
        let (cancel, lib_pending, job_pending, live_gen) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicU64::new(0)));
        let (d, c, p, land) = (deps.clone(), cancel.clone(), lib_pending.clone(), post.clone());
        let _ = std::thread::Builder::new().name("game-library".into()).spawn(move || {
            library_worker(lib_rx, d, c, p, move |snap| {
                land(GamesEvent::Snapshot(snap));
            })
        });
        let land = post.clone();
        spawn_decoders(job_rx, deps.background, live_gen.clone(), job_pending.clone(), move |gen, key, kind, px| {
            land(GamesEvent::Decoded(gen, key, kind, px));
        });
        Controller {
            deps,
            post,
            timers,
            make,
            lib_tx,
            job_tx,
            lib_pending,
            job_pending,
            live_gen,
            cancel,
            gen: 0,
            games: Vec::new(),
            hidden: BTreeSet::new(),
            roots: Vec::new(),
            query: String::new(),
            pending_query: String::new(),
            show_hidden: false,
            shown: Vec::new(),
            chunk: 1,
            rows: Vec::new(),
            pos: HashMap::new(),
            loaded_rows: BTreeSet::new(),
            by_key: HashMap::new(),
            range: (0, 3),
            textures: ByteLru::new(art::TEXTURE_BUDGET),
            evicted: Vec::new(),
            inflight: HashSet::new(),
            failed: HashSet::new(),
            focus: -1,
            hero_key: None,
            hero: None,
            hero_art: None,
            status: String::new(),
            loading: false,
            total: 0,
            hint: None,
            sync_dialog: None,
            sync_armed: false,
            sync_running: false,
            db_mode: 0,
            started: false,
            hide_sent: 0,
            last_launch: None,
            running: BTreeMap::new(),
            recording: None,
            ctx,
            polling: false,
            poll_busy: Arc::new(AtomicBool::new(false)),
            record_busy: Arc::new(AtomicBool::new(false)),
            detector: Arc::new(Mutex::new(Detector::new())),
            poll_games: Arc::new(Vec::new()),
            jobs_sent: 0,
            sync_waiting: false,
            sync_busy: Arc::new(AtomicBool::new(false)),
            sync_note: String::new(),
            hint_done: false,
            changes: Changes::default(),
        }
    }

    pub fn take_changes(&mut self) -> Changes {
        std::mem::take(&mut self.changes)
    }

    /// Pictures no longer cached since the last call (a GPU front end frees their textures).
    pub fn take_evicted(&mut self) -> Vec<I> {
        std::mem::take(&mut self.evicted)
    }

    pub fn poster(&mut self, key: &str) -> Option<&I> {
        self.textures.get(&(GameKey::parse(key)?, Kind::Poster))
    }

    pub fn hero_art(&self) -> Option<&I> {
        self.hero_art.as_ref()
    }

    /// The page was entered.
    pub fn shown(&mut self, env: &mut Env) {
        if self.started {
            self.refresh_requests(env);
        } else {
            self.started = true;
            self.set_loading(true);
            send_lib(self, Cmd::Load);
            send_lib(self, Cmd::Rescan { force: false });
        }
        self.on_entered(env);
    }

    pub fn rescan(&mut self) {
        if self.loading {
            return;
        }
        self.set_loading(true);
        self.say("");
        self.sync_note.clear();
        self.started = true;
        send_lib(self, Cmd::Rescan { force: true });
    }

    /// The filter runs 150 ms after the last keystroke; the timer is idle the rest of the time.
    pub fn search(&mut self, q: String) {
        self.pending_query = q;
        self.timers.start(TimerId::Debounce, DEBOUNCE, false);
    }

    pub fn set_show_hidden(&mut self, env: &mut Env, on: bool) {
        self.show_hidden = on;
        self.rebuild(env);
    }

    pub fn set_focus(&mut self, env: &mut Env, i: i32) {
        self.focus = i;
        self.update_hero(env);
    }

    pub fn sync_now(&mut self, env: &mut Env) {
        self.close_dialog();
        self.save_db(env, |g| g.choice = GameDbChoice::Yes);
        self.apply_db(env);
        self.start_sync(env);
    }

    pub fn sync_later(&mut self, env: &mut Env) {
        self.close_dialog();
        self.snooze(env);
    }

    pub fn sync_never(&mut self, env: &mut Env) {
        self.close_dialog();
        self.set_hint(None);
        self.save_db(env, |g| g.choice = GameDbChoice::Never);
        self.apply_db(env);
    }

    pub fn hint_update(&mut self, env: &mut Env) {
        self.set_hint(None);
        self.start_sync(env);
    }

    pub fn hint_dismiss(&mut self, env: &mut Env) {
        self.set_hint(None);
        self.snooze(env);
    }

    pub fn db_update(&mut self, env: &mut Env) {
        self.start_sync(env);
    }

    pub fn db_change(&mut self, env: &mut Env) {
        self.save_db(env, |g| {
            g.choice = GameDbChoice::Ask;
            g.dismissed_until = None;
        });
        self.apply_db(env);
        self.open_dialog();
    }

    pub fn recording_changed(&mut self, env: &mut Env, key: Option<GameKey>) {
        self.recording = key;
        self.apply_poll(env);
        self.apply_live(env);
        self.refresh_hint(env);
    }

    /// The page, the window or the launch window changed: start or stop the poll.
    pub fn reevaluate(&mut self, env: &mut Env) {
        self.apply_poll(env);
    }

    pub fn on_event(&mut self, env: &mut Env, ev: GamesEvent) -> Option<Action> {
        match ev {
            GamesEvent::Snapshot(s) => self.on_snapshot(env, s),
            GamesEvent::Decoded(gen, key, kind, px) => self.on_decoded(env, gen, key, kind, px),
            GamesEvent::Running(found) => self.on_running(env, found),
            GamesEvent::SyncDone(r) => self.on_sync_done(env, r),
            GamesEvent::Timer(id) => self.on_timer(env, id),
            GamesEvent::Status(s) => self.say(s),
            GamesEvent::Record(_) => debug_assert!(false, "Record goes to start_found"),
            GamesEvent::Picked { found, fg, det } => {
                let list: Vec<(String, Vec<u32>)> = found.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
                let picked = pick_game(&list, fg).and_then(|k| GameKey::parse(&k)).and_then(|k| found.get(&k).cloned().map(|p| (k, p)));
                let Some((k, pids)) = picked else { return Some(Action::Hint) };
                self.start_record(k, pids, Arc::new(Mutex::new(*det)));
                return Some(Action::ShowPage);
            }
        }
        None
    }

    fn on_timer(&mut self, env: &mut Env, id: TimerId) {
        match id {
            TimerId::Debounce => {
                self.query = self.pending_query.clone();
                self.rebuild(env);
            }
            TimerId::Cols => {
                if env.cols.max(1) != self.chunk {
                    self.rebuild(env);
                }
            }
            TimerId::Arm => {
                if self.sync_dialog.is_some() {
                    self.set_armed(true);
                }
            }
            // one tick: stops the timer when nothing is wanted any more, else takes a snapshot off the UI thread
            TimerId::Poll => {
                if self.poll_wanted(env) {
                    self.spawn_poll();
                } else {
                    self.apply_poll(env);
                }
            }
        }
    }

    // ---------------------------------------------------------------- game database freshness

    fn apply_db(&mut self, env: &Env) {
        self.set_db_mode(match env.db.choice {
            GameDbChoice::Ask => 0,
            GameDbChoice::Yes => 1,
            GameDbChoice::Never => 2,
        });
    }

    fn save_db(&mut self, env: &mut Env, f: impl FnOnce(&mut GameDb)) {
        f(env.db);
        if (env.save_db)(*env.db).is_err() {
            self.say(SETTINGS_FAILED);
        }
    }

    fn snooze(&mut self, env: &mut Env) {
        let until = (self.deps.unix_now)() + sync::SNOOZE_SECS;
        self.save_db(env, |g| g.dismissed_until = Some(until));
    }

    fn dialog_copy(&self) -> (String, String) {
        let text = sync::dialog_text(missing_appids(&self.games, &self.deps.art_dir).len());
        let (title, detail) = text.split_once('\n').unwrap_or((text.as_str(), ""));
        (title.to_string(), detail.to_string())
    }

    fn open_dialog(&mut self) {
        // reset on every open: a dialog reopened in the same turn can never start armed
        self.set_armed(false);
        self.set_dialog(Some(self.dialog_copy()));
        self.timers.start(TimerId::Arm, SYNC_ARM, false);
    }

    fn close_dialog(&mut self) {
        self.timers.stop(TimerId::Arm);
        self.set_dialog(None);
        self.set_armed(false);
    }

    /// The page was entered: the first-entry question when it is due, else maybe the hint (once per visit).
    fn on_entered(&mut self, env: &mut Env) {
        self.hint_done = false;
        self.set_hint(None);
        self.apply_db(env);
        if sync::first_run_action(env.db.choice, env.db.dismissed_until, (self.deps.unix_now)()) == FirstRun::ShowDialog {
            self.open_dialog();
        } else {
            self.refresh_hint(env);
        }
    }

    /// Shows the hint when its rules say so (and it was not shown yet this visit); hides it when a game or a recording starts.
    fn refresh_hint(&mut self, env: &mut Env) {
        let busy = env.recording || env.busy || self.recording.is_some() || self.sync_busy.load(Ordering::SeqCst) || self.sync_waiting;
        if !self.running.is_empty() || busy {
            self.set_hint(None);
            return;
        }
        if self.hint_done || !env.page_shown || self.loading || self.sync_dialog.is_some() {
            return;
        }
        let h = sync::hint_state(&HintInput {
            choice: env.db.choice,
            last_synced: env.db.last_synced,
            dismissed_until: env.db.dismissed_until,
            missing_art: missing_appids(&self.games, &self.deps.art_dir).len(),
            game_running: !self.running.is_empty(),
            recording: busy,
            window_visible: !env.minimized,
            now: (self.deps.unix_now)(),
        });
        if h != Hint::Hidden {
            self.hint_done = true;
            self.set_hint(Some(sync::hint_text(&h)));
        }
    }

    /// "Sync now", the hint's button or the header's: a local rescan first, then the art lookup. Never while a game or a
    /// recording runs, never unless the user chose it.
    fn start_sync(&mut self, env: &mut Env) {
        let empty = self.deps.art_dir.as_os_str().is_empty();
        if env.db.choice != GameDbChoice::Yes || empty || self.sync_waiting || self.sync_busy.load(Ordering::SeqCst) {
            return;
        }
        if !self.running.is_empty() || env.recording || env.busy || self.recording.is_some() {
            self.say(SYNC_WAIT);
            return;
        }
        self.sync_waiting = true;
        self.sync_note = SYNC_RUNNING.into();
        self.set_sync_running(true);
        self.say(SYNC_RUNNING);
        send_lib(self, Cmd::Rescan { force: false });
    }

    /// The rescan landed: look the missing posters up on a worker.
    fn launch_sync(&mut self, env: &mut Env) {
        let ids = missing_appids(&self.games, &self.deps.art_dir);
        let cancel = Arc::new(AtomicBool::new(env.recording || env.busy || self.recording.is_some() || !self.running.is_empty()));
        if let Ok(mut g) = SYNC_CANCEL.lock() {
            *g = Some(cancel.clone());
        }
        self.sync_busy.store(true, Ordering::SeqCst);
        self.job_pending.fetch_add(1, Ordering::SeqCst);
        let (fetch, dir, bg, post, pending) = (self.deps.fetch.clone(), self.deps.art_dir.clone(), self.deps.background, self.post.clone(), self.job_pending.clone());
        let started = std::thread::Builder::new().name("game-sync".into()).spawn(move || {
            background_priority(bg);
            let report = sync::sync_art(&ids, &*fetch, &dir, &cancel);
            post(GamesEvent::SyncDone(report));
            pending.fetch_sub(1, Ordering::SeqCst);
        });
        if started.is_err() {
            self.job_pending.fetch_sub(1, Ordering::SeqCst);
            self.on_sync_done(env, sync::spawn_failed());
        }
    }

    fn on_sync_done(&mut self, env: &mut Env, r: sync::SyncReport) {
        self.sync_busy.store(false, Ordering::SeqCst);
        if let Ok(mut g) = SYNC_CANCEL.lock() {
            *g = None;
        }
        self.set_sync_running(false);
        self.sync_note = sync::status_text(&r);
        self.say(self.sync_note.clone());
        // an offline, throttled or paused run keeps the old date: the next visit may try again
        let (synced, snoozed) = sync::db_after_sync(&r, (self.deps.unix_now)());
        if synced.is_some() || snoozed.is_some() {
            self.save_db(env, |g| {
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
            send_lib(self, Cmd::Rescan { force: false });
        }
    }

    // ---------------------------------------------------------------- library, rows and pictures

    fn on_snapshot(&mut self, env: &mut Env, snap: Snapshot) {
        let old = std::mem::replace(&mut self.games, snap.games);
        // a Hide the worker has not seen yet stays as the user left it
        if snap.hide_seq >= self.hide_sent {
            self.hidden = snap.hidden;
        }
        self.roots = snap.roots;
        self.poll_games = Arc::new(self.games.iter().filter(|g| !g.exe_names.is_empty()).cloned().collect());
        if snap.rescan {
            // files may have been replaced under the same path: everything is looked at again
            let gone = self.textures.retain(|_| false);
            self.evicted.extend(gone);
            self.failed.clear();
        } else {
            // only a game whose art or exe changed loses its pictures (a Hide must not decode everything again)
            let before: HashMap<&GameKey, &Game> = old.iter().map(|g| (&g.key, g)).collect();
            let changed: HashSet<GameKey> = self.games.iter().filter(|g| before.get(&g.key).is_some_and(|o| (&o.art_poster, &o.art_hero, &o.install_dir, &o.exe_names) != (&g.art_poster, &g.art_hero, &g.install_dir, &g.exe_names))).map(|g| g.key.clone()).collect();
            if !changed.is_empty() {
                let gone = self.textures.retain(|k| !changed.contains(&k.0));
                self.evicted.extend(gone);
                self.failed.retain(|k| !changed.contains(&k.0));
            }
        }
        self.set_loading(snap.scanning);
        self.say(if snap.status.is_empty() { self.sync_note.clone() } else { snap.status.into() });
        self.rebuild(env);
        if snap.rescan && self.sync_waiting {
            self.sync_waiting = false;
            self.launch_sync(env);
        }
        if self.sync_dialog.is_some() {
            self.set_dialog(Some(self.dialog_copy()));
        }
        if !snap.scanning {
            self.refresh_hint(env);
        }
        // the list just arrived or changed: look at the processes now, not at the next tick
        if self.polling {
            self.spawn_poll();
        }
    }

    /// Applies search, show-hidden and column count: new rows, new page generation, pictures for what is on screen.
    fn rebuild(&mut self, env: &mut Env) {
        self.gen += 1;
        self.live_gen.store(self.gen, Ordering::SeqCst);
        self.inflight.clear();
        self.loaded_rows.clear();
        self.by_key = self.games.iter().enumerate().map(|(i, g)| (g.key.clone(), i)).collect();
        self.shown = filter(&self.games, &self.hidden, &self.query, self.show_hidden);
        self.chunk = env.cols.max(1);
        let refs: Vec<&Game> = self.shown.iter().map(|&i| &self.games[i]).collect();
        self.pos.clear();
        let mut rows = Vec::new();
        for (r, chunk) in rows_for(&refs, self.chunk).into_iter().enumerate() {
            let mut tiles = Vec::new();
            for (c, flat) in chunk.into_iter().enumerate() {
                let g = refs[flat];
                let mut t = tile(flat, g, self.hidden.contains(&g.key));
                mark(&self.recording, &self.running, &g.key, &mut t);
                t.poster = self.textures.get(&(g.key.clone(), Kind::Poster)).cloned();
                self.pos.insert(g.key.clone(), (r, c));
                tiles.push(t);
            }
            rows.push(tiles);
        }
        self.rows = rows;
        self.changes.rows = true;
        self.changes.tiles.clear();
        self.total = self.games.len() as i32;
        self.focus = if self.shown.is_empty() { -1 } else { self.focus.clamp(0, self.shown.len() as i32 - 1) };
        self.update_hero(env);
        self.refresh_requests(env);
    }

    pub fn viewport(&mut self, env: &mut Env, first: usize, last: usize) {
        if !env.page_shown {
            return;
        }
        // the column count changed (a resize): rows are cut again
        // (cut once after the drag settles: each rebuild drops the in-flight pictures)
        if env.cols.max(1) != self.chunk {
            self.timers.start(TimerId::Cols, COLS_DEBOUNCE, false);
        }
        self.range = (first, last.max(first));
        let (_, keep) = wanted_rows(first, last.max(first), self.rows.len());
        let far: Vec<usize> = self.loaded_rows.iter().copied().filter(|r| !keep.contains(r)).collect();
        for r in far {
            self.loaded_rows.remove(&r);
            for (c, t) in self.rows[r].iter_mut().enumerate() {
                if t.poster.is_some() || t.icon.is_some() {
                    t.poster = None;
                    t.icon = None;
                    self.changes.tiles.push((r, c));
                }
            }
        }
        self.refresh_requests(env);
    }

    /// Pictures for the rows near the viewport (cached ones are shown at once, the rest are queued).
    fn refresh_requests(&mut self, env: &Env) {
        if !env.page_shown || self.rows.is_empty() {
            return;
        }
        let (want, _) = wanted_rows(self.range.0, self.range.1, self.rows.len());
        for r in want {
            self.loaded_rows.insert(r);
            for c in 0..self.rows[r].len() {
                let mut t = self.rows[r][c].clone();
                let Some(key) = GameKey::parse(&t.key) else { continue };
                let Some(g) = self.by_key.get(&key).map(|&i| self.games[i].clone()) else { continue };
                let mut changed = false;
                if t.poster.is_none() {
                    if let Some(img) = self.textures.get(&(key.clone(), Kind::Poster)) {
                        t.poster = Some(img.clone());
                        changed = true;
                    } else if g.art_poster.is_some() {
                        self.request(&g, Kind::Poster);
                    }
                }
                if t.poster.is_none() && t.icon.is_none() {
                    if let Some(img) = self.textures.get(&(key.clone(), Kind::Icon)) {
                        t.icon = Some(img.clone());
                        changed = true;
                    } else if g.art_poster.is_none() || self.failed.contains(&(key.clone(), Kind::Poster)) {
                        self.request(&g, Kind::Icon);
                    }
                }
                if changed {
                    self.rows[r][c] = t;
                    self.changes.tiles.push((r, c));
                }
            }
        }
    }

    fn request(&mut self, g: &Game, kind: Kind) {
        let k = (g.key.clone(), kind);
        if self.inflight.contains(&k) || self.failed.contains(&k) {
            return;
        }
        let path = match kind {
            Kind::Poster => g.art_poster.clone(),
            Kind::Hero => g.art_hero.clone(),
            Kind::Icon => g.exe_names.first().and_then(|n| art::exe_path(&g.install_dir, n)),
        };
        let Some(path) = path else { return };
        // an exe icon is confined to the game's own folder; pictures to the art folders
        let roots = if kind == Kind::Icon { vec![g.install_dir.clone()] } else { self.roots.clone() };
        self.inflight.insert(k);
        self.jobs_sent += 1;
        self.job_pending.fetch_add(1, Ordering::SeqCst);
        if self.job_tx.send(Job { gen: self.gen, key: g.key.clone(), kind, path, roots }).is_err() {
            self.job_pending.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn on_decoded(&mut self, env: &mut Env, gen: u64, key: GameKey, kind: Kind, px: Option<(u32, u32, Vec<u8>)>) {
        // a result of an older page generation is dropped
        if gen != self.gen {
            return;
        }
        self.inflight.remove(&(key.clone(), kind));
        let Some((w, h, data)) = px else {
            self.failed.insert((key.clone(), kind));
            // a poster that cannot be shown falls back to the exe icon
            if kind == Kind::Poster {
                self.refresh_requests(env);
            }
            return;
        };
        let bytes = data.len();
        let img = (self.make)(w, h, data);
        let gone = self.textures.insert((key.clone(), kind), img.clone(), bytes);
        self.evicted.extend(gone);
        if kind != Kind::Hero {
            // a row that scrolled away meanwhile keeps its default picture (the texture stays cached)
            if let Some(&(r, c)) = self.pos.get(&key).filter(|(r, _)| self.loaded_rows.contains(r)) {
                if let Some(t) = self.rows.get_mut(r).and_then(|row| row.get_mut(c)) {
                    if kind == Kind::Poster {
                        t.poster = Some(img);
                    } else {
                        t.icon = Some(img);
                    }
                    self.changes.tiles.push((r, c));
                }
            }
        }
        if self.hero_key.as_ref() == Some(&key) {
            self.update_hero(env);
        }
    }

    /// The hero shows the focused game: its tile, hero art when there is some, and its pictures are requested.
    fn update_hero(&mut self, env: &Env) {
        self.changes.hero = true;
        let g = usize::try_from(self.focus).ok().and_then(|i| self.shown.get(i).map(|&gi| (i, self.games[gi].clone())));
        let Some((i, g)) = g else {
            self.hero_key = None;
            self.hero = None;
            self.hero_art = None;
            return;
        };
        self.hero_key = Some(g.key.clone());
        let mut t = tile(i, &g, self.hidden.contains(&g.key));
        mark(&self.recording, &self.running, &g.key, &mut t);
        t.poster = self.textures.get(&(g.key.clone(), Kind::Poster)).cloned();
        t.icon = self.textures.get(&(g.key.clone(), Kind::Icon)).cloned();
        let has_poster = t.poster.is_some();
        self.hero = Some(t);
        self.hero_art = self.textures.get(&(g.key.clone(), Kind::Hero)).cloned();
        if env.page_shown {
            if !has_poster && g.art_poster.is_some() {
                self.request(&g, Kind::Poster);
            }
            if self.hero_art.is_none() && g.art_hero.is_some() {
                self.request(&g, Kind::Hero);
            }
        }
    }

    // ---------------------------------------------------------------- play, record, hide

    pub fn play(&mut self, env: &mut Env, key: &str) {
        let now = (self.deps.clock)();
        if env.busy || self.last_launch.is_some_and(|t| now.saturating_duration_since(t) < LAUNCH_GAP) {
            return;
        }
        let game = GameKey::parse(key).filter(|k| !self.running.contains_key(k)).and_then(|k| self.games.iter().find(|g| g.key == k).cloned());
        let Some(g) = game.filter(|g| g.launch_uri().is_some()) else {
            self.say(NO_LAUNCH);
            return;
        };
        self.last_launch = Some(now);
        // the launch window keeps the poll alive even if the user leaves the page
        self.apply_poll(env);
        send_lib(self, Cmd::Played { key: g.key.clone(), at: unix_now() });
        let (shell, post) = (self.deps.shell.clone(), self.post.clone());
        self.job_pending.fetch_add(1, Ordering::SeqCst);
        let pending = self.job_pending.clone();
        let started = std::thread::Builder::new().name("game-launch".into()).spawn(move || {
            let r = launch::launch(&g, &*shell);
            if r.is_err() {
                post(GamesEvent::Status(LAUNCHER_FAILED));
            }
            pending.fetch_sub(1, Ordering::SeqCst);
        });
        if started.is_err() {
            self.job_pending.fetch_sub(1, Ordering::SeqCst);
            self.say(LAUNCHER_FAILED);
        }
    }

    /// The Record button: stops the recording of this game, else records its window (only while it is live).
    pub fn record(&mut self, h: &dyn Host, key: &str) {
        let Some(k) = GameKey::parse(key) else {
            self.say(tr(GAME_GONE));
            return;
        };
        if self.recording.as_ref() == Some(&k) {
            let _ = record::stop_from(h, &self.ctx);
            return;
        }
        let Some(pids) = self.running.get(&k).cloned() else {
            self.say(tr(GAME_GONE));
            return;
        };
        let det = self.detector.clone();
        self.start_record(k, pids, det);
    }

    /// Records the window of a live game; `det` holds the creation times of `pids`. Every early return says why.
    fn start_record(&mut self, k: GameKey, pids: Vec<u32>, det: Arc<Mutex<Detector>>) {
        let Some(g) = self.games.iter().find(|g| g.key == k) else {
            self.say(tr(GAME_GONE));
            return;
        };
        if self.record_busy.swap(true, Ordering::SeqCst) {
            self.say(tr(REC_BUSY));
            return;
        }
        // the process list and the window enumeration run on a worker; the result is posted back
        let (ctx, title, post, busy, pending) = (self.ctx.clone(), g.title.clone(), self.post.clone(), self.record_busy.clone(), self.job_pending.clone());
        pending.fetch_add(1, Ordering::SeqCst);
        let (busy2, pending2) = (busy.clone(), pending.clone());
        let started = std::thread::Builder::new().name("game-record".into()).spawn(move || {
            let stamps = det.lock().map(|d| d.stamps(&pids)).unwrap_or_default();
            let win = (ctx.hooks().window_finder)(&stamps);
            post(GamesEvent::Record(Found { key: k.to_string(), title, stamps, win, ctx, busy }));
            pending.fetch_sub(1, Ordering::SeqCst);
        });
        if started.is_err() {
            busy2.store(false, Ordering::SeqCst);
            pending2.fetch_sub(1, Ordering::SeqCst);
            self.say(tr(REC_FAILED));
        }
    }

    /// REC in Game mode: one process snapshot on a worker (no polling), answered by `GamesEvent::Picked`.
    /// False: the worker could not start.
    pub fn record_running(&self) -> bool {
        let (det, src, games, ctx, post) = (self.detector.clone(), self.deps.run.clone(), self.poll_games.clone(), self.ctx.clone(), self.post.clone());
        std::thread::Builder::new()
            .name("game-rec".into())
            .spawn(move || {
                // a copy: the page's own detector keeps what it saw, so its next poll still reports a game that just started
                let mut snap = det.lock().map(|d| d.clone()).unwrap_or_default();
                let found = snap.poll(&games, &*src);
                let fg = (ctx.hooks().foreground_pid)();
                post(GamesEvent::Picked { found, fg, det: Box::new(snap) });
            })
            .is_ok()
    }

    pub fn hide(&mut self, env: &mut Env, key: &str, hide: bool) {
        let Some(k) = GameKey::parse(key).filter(|k| self.games.iter().any(|g| &g.key == k)) else { return };
        if hide {
            self.hidden.insert(k.clone());
        } else {
            self.hidden.remove(&k);
        }
        self.hide_sent += 1;
        let seq = self.hide_sent;
        send_lib(self, Cmd::Hide { key: k, hidden: hide, seq });
        self.rebuild(env);
    }

    // ---------------------------------------------------------------- run detection

    fn poll_wanted(&self, env: &Env) -> bool {
        run::should_poll(env.page_shown, env.minimized, self.last_launch, (self.deps.clock)(), self.recording.is_some())
    }

    fn apply_poll(&mut self, env: &Env) {
        if !self.poll_wanted(env) {
            self.polling = false;
            self.timers.stop(TimerId::Poll);
            // nobody is watching: a stale LIVE badge must not greet the user when the page opens again
            if !self.running.is_empty() {
                self.running.clear();
                self.apply_live(env);
            }
        } else if !self.polling {
            self.polling = true;
            self.timers.start(TimerId::Poll, run::POLL, true);
            self.spawn_poll();
        }
    }

    /// The process snapshot and the matching run on a worker; a poll still running skips this tick.
    fn spawn_poll(&mut self) {
        if self.poll_games.is_empty() || self.poll_busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let (det, src, games, busy, pending, post, bg) = (self.detector.clone(), self.deps.run.clone(), self.poll_games.clone(), self.poll_busy.clone(), self.job_pending.clone(), self.post.clone(), self.deps.background);
        pending.fetch_add(1, Ordering::SeqCst);
        let (busy2, pending2) = (busy.clone(), pending.clone());
        let started = std::thread::Builder::new().name("game-run".into()).spawn(move || {
            background_priority(bg);
            let found = det.lock().map(|mut d| d.poll(&games, &*src));
            busy.store(false, Ordering::SeqCst);
            if let Ok(found) = found {
                post(GamesEvent::Running(found));
            }
            pending.fetch_sub(1, Ordering::SeqCst);
        });
        if started.is_err() {
            busy2.store(false, Ordering::SeqCst);
            pending2.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn on_running(&mut self, env: &mut Env, found: BTreeMap<GameKey, Vec<u32>>) {
        // a result that lands after the poll stopped is stale
        if self.polling && self.running != found {
            self.running = found;
            self.apply_live(env);
            // a game started: the hint steps aside
            self.refresh_hint(env);
        }
    }

    /// Sets `live` on the tiles whose state differs from `self.running` (no rebuild: scroll and pictures stay).
    fn apply_live(&mut self, env: &Env) {
        for (key, &(r, c)) in &self.pos {
            let Some(t) = self.rows.get_mut(r).and_then(|row| row.get_mut(c)) else { continue };
            let before = (t.live, t.recording);
            mark(&self.recording, &self.running, key, t);
            if (t.live, t.recording) != before {
                self.changes.tiles.push((r, c));
            }
        }
        self.update_hero(env);
    }

    /// Games that run now: key, title and process ids (what the agent status and a recording need).
    pub fn running_games(&self) -> Vec<(GameKey, String, Vec<u32>)> {
        self.running.iter().filter_map(|(k, p)| self.games.iter().find(|g| &g.key == k).map(|g| (k.clone(), g.title.clone(), p.clone()))).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(id: u32, title: &str) -> Game {
        Game { key: GameKey { source: Source::Steam, id: id.to_string() }, title: title.into(), install_dir: PathBuf::from(format!(r"C:\Games\G{id}")), exe_names: vec![], last_played: 0, epic: None, art_poster: None, art_hero: None }
    }
    fn running(v: &[(&str, &[u32])]) -> Vec<(String, Vec<u32>)> {
        v.iter().map(|(k, p)| (k.to_string(), p.to_vec())).collect()
    }
    #[test]
    fn filter_matches_norm_contains_and_hides_hidden() {
        let games = vec![game(620, "Portal 2™"), game(70, "Half-Life"), game(400, "Portal")];
        let hidden: BTreeSet<GameKey> = [games[2].key.clone()].into();
        assert_eq!(filter(&games, &hidden, "portal", false), [0]);
        assert_eq!(filter(&games, &hidden, "portal", true), [0, 2]);
        assert_eq!(filter(&games, &hidden, "", false), [0, 1]);
        assert_eq!(filter(&games, &hidden, "half life", false), [1], "punctuation is not part of the match");
        assert_eq!(filter(&games, &hidden, "  PORTAL  ", false), [0]);
        assert!(filter(&games, &hidden, "zzz", true).is_empty());
    }

    #[test]
    fn rows_for_chunks_by_cols() {
        let g: Vec<Game> = (1..=7).map(|i| game(i, "x")).collect();
        let r: Vec<&Game> = g.iter().collect();
        assert_eq!(rows_for(&r, 3), [vec![0, 1, 2], vec![3, 4, 5], vec![6]]);
        assert_eq!(rows_for(&r, 7), [(0..7).collect::<Vec<_>>()]);
        assert_eq!(rows_for(&r, 0).len(), 7, "zero columns never divides by zero");
        assert!(rows_for(&[], 4).is_empty());
    }

    #[test]
    fn wanted_rows_are_near_the_viewport_only() {
        let (req, keep) = wanted_rows(10, 14, 600);
        assert_eq!((*req.start(), *req.end()), (9, 15));
        assert_eq!((*keep.start(), *keep.end()), (7, 17));
        let (req, keep) = wanted_rows(0, 3, 600);
        assert_eq!((*req.start(), *req.end()), (0, 4));
        assert_eq!((*keep.start(), *keep.end()), (0, 6));
        let (req, _) = wanted_rows(598, 620, 600);
        assert_eq!(*req.end(), 599, "clamped to the last row");
    }

    #[test]
    fn pick_game_zero_one_two_and_foreground() {
        assert_eq!(pick_game(&[], Some(1)), None);
        assert_eq!(pick_game(&running(&[("steam:1", &[7])]), None).as_deref(), Some("steam:1"));
        let two = running(&[("steam:1", &[7]), ("steam:2", &[9])]);
        assert_eq!(pick_game(&two, None), None, "two games, none in front");
        assert_eq!(pick_game(&two, Some(5)), None, "foreground is not a game");
        assert_eq!(pick_game(&two, Some(9)).as_deref(), Some("steam:2"));
    }

    #[test]
    fn eviction_hands_back_the_image() {
        struct NoTimers;
        impl Timers for NoTimers {
            fn start(&self, _: TimerId, _: Duration, _: bool) {}
            fn stop(&self, _: TimerId) {}
        }
        let dir = std::env::temp_dir().join(format!("recorder-test-{}-agames-evict", std::process::id()));
        let deps = GamesDeps {
            library_path: dir.join("library.json"),
            art_dir: PathBuf::new(),
            steam_root: Arc::new(|| None),
            scan: Arc::new(|| Scan { games: Vec::new(), steam_unread: false, steam_libs_unread: vec![], epic_unread: false }),
            shell: Arc::new(|_| Ok(())),
            background: false,
            run: Arc::new(run::WinRunSources),
            exe_index: Arc::new(|_| Vec::new()),
            clock: Arc::new(Instant::now),
            fetch: Arc::new(CurlFetch::default()),
            unix_now: Arc::new(unix_now),
            settings_path: dir.join("settings.json"),
        };
        let mut c: Controller<u32> = Controller::new(deps, Ctx::default(), Arc::new(|_| true), Box::new(NoTimers), |w, _, _| w);
        c.textures = ByteLru::new(4);
        let mut db = GameDb { choice: GameDbChoice::Never, last_synced: None, dismissed_until: None };
        let save = |_| Ok(());
        let mut env = Env { page_shown: false, minimized: false, busy: false, recording: false, cols: 1, db: &mut db, save_db: &save };
        let gen = c.gen;
        for (id, w) in [("1", 1u32), ("2", 2)] {
            c.on_event(&mut env, GamesEvent::Decoded(gen, GameKey { source: Source::Steam, id: id.into() }, Kind::Poster, Some((w, 1, vec![0; 4]))));
        }
        assert_eq!(c.take_evicted(), [1]);
        assert_eq!(c.poster("steam:2"), Some(&2));
    }
}
