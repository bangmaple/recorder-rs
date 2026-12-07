use super::super::test_support::{install_platform, pump, pump_lock};
use super::*;
use std::path::Path;
use recorder::games::EpicIds;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("recorder-test-{}-ugames-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn png(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut e = png::Encoder::new(&mut out, w, h);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    let mut wr = e.write_header().unwrap();
    wr.write_image_data(&vec![120u8; (w * h * 4) as usize]).unwrap();
    drop(wr);
    out
}

fn game(id: u32, title: &str) -> Game {
    Game { key: GameKey { source: Source::Steam, id: id.to_string() }, title: title.into(), install_dir: PathBuf::from(format!(r"C:\Games\G{id}")), exe_names: vec![], last_played: 0, epic: None, art_poster: None, art_hero: None }
}

fn scan_of(games: Vec<Game>) -> Scan {
    Scan { games, steam_unread: false, steam_libs_unread: vec![], epic_unread: false }
}

struct NoProcs;
impl RunSources for NoProcs {
    fn processes(&self) -> Vec<run::ProcInfo> {
        Vec::new()
    }
    fn identity(&self, _: u32) -> Option<run::Identity> {
        None
    }
    fn windows(&self) -> Vec<run::GameWin> {
        Vec::new()
    }
}

struct Rig {
    dir: PathBuf,
    shell_calls: Arc<Mutex<Vec<String>>>,
    scans: Arc<AtomicUsize>,
}

/// Deps with a temp library, a fixed scan result and a recording shell; nothing real is touched.
fn deps(rig_name: &str, games: Vec<Game>) -> (GamesDeps, Rig) {
    let dir = tmp(rig_name);
    let rig = Rig { dir: dir.clone(), shell_calls: Arc::new(Mutex::new(Vec::new())), scans: Arc::new(AtomicUsize::new(0)) };
    let (calls, scans) = (rig.shell_calls.clone(), rig.scans.clone());
    let d = GamesDeps {
        library_path: dir.join("library.json"),
        art_dir: dir.join("art"),
        steam_root: Arc::new(|| None),
        scan: Arc::new(move || {
            scans.fetch_add(1, Ordering::SeqCst);
            scan_of(games.clone())
        }),
        shell: Arc::new(move |u| {
            calls.lock().unwrap().push(u.to_string());
            Ok(())
        }),
        background: false,
        run: Arc::new(NoProcs),
        exe_index: Arc::new(|g| g.exe_names.clone()),
        clock: Arc::new(Instant::now), fetch: no_fetch(), unix_now: Arc::new(unix_now), settings_path: dir.join("settings.json"),
    };
    (d, rig)
}

struct Page {
    ctx: Ctx,
    counts: super::super::record::fake::Counts,
    ui: App,
    h: GamesHandle,
    _g: std::sync::MutexGuard<'static, ()>,
}

fn page(d: GamesDeps) -> Page {
    let g = pump_lock();
    install_platform();
    let ui = App::new().unwrap();
    ui.show().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(1280, 720));
    ui.set_page(PAGE);
    let (ctx, counts) = super::super::record::fake::ctx();
    super::super::settings::set_game_db(super::super::settings::GameDb { choice: GameDbChoice::Never, last_synced: None, dismissed_until: None });
    let h = wire_with(&ui, d, ctx.clone());
    Page { ctx, counts, ui, h, _g: g }
}

impl Page {
    fn settle(&self) {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            pump();
            if self.h.idle() {
                pump();
                if self.h.idle() {
                    return;
                }
            }
            assert!(Instant::now() < end, "workers did not finish: lib {} jobs {}", self.h.st.borrow().lib_pending.load(Ordering::SeqCst), self.h.st.borrow().job_pending.load(Ordering::SeqCst));
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    fn open(&self) {
        self.ui.invoke_games_page_shown();
        self.settle();
    }
    fn rows(&self) -> Vec<Vec<GameTile>> {
        self.ui.get_games_rows().iter().map(|r| r.tiles.iter().collect()).collect()
    }
    fn titles(&self) -> Vec<String> {
        self.rows().concat().iter().map(|t| t.title.to_string()).collect()
    }
}

#[test]
#[cfg(windows)]
fn workers_run_at_background_priority_in_the_app() {
    use windows::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
    assert!(GamesDeps::real().background, "the app's workers drop to background priority");
    let prio = |on: bool| {
        std::thread::spawn(move || {
            background_priority(on);
            unsafe { GetThreadPriority(GetCurrentThread()) }
        })
        .join()
        .unwrap()
    };
    assert!(prio(true) < prio(false), "background mode lowers the thread priority");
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
fn opening_the_page_scans_once_and_lists_games_from_the_worker() {
    let (d, rig) = deps("open", vec![game(620, "Portal 2"), game(70, "Half-Life")]);
    let p = page(d);
    p.open();
    assert_eq!(rig.scans.load(Ordering::SeqCst), 1);
    assert_eq!(p.ui.get_games_total(), 2);
    assert_eq!(p.ui.get_games_count(), 2);
    assert!(!p.ui.get_games_loading());
    assert_eq!(p.titles(), ["Half-Life", "Portal 2"], "sorted by title");
    assert_eq!(p.ui.get_games_hero().title.as_str(), "Half-Life", "the first game is the hero");
    // coming back to the page does not scan again
    p.ui.invoke_games_page_shown();
    p.settle();
    assert_eq!(rig.scans.load(Ordering::SeqCst), 1);
    // the cache is on disk
    assert_eq!(Library::load(&rig.dir.join("library.json")).games.len(), 2);
    drop(p);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn play_launches_through_injected_shell_and_records_launch_time() {
    let (d, rig) = deps("play", vec![game(620, "Portal 2")]);
    let p = page(d);
    p.open();
    assert!(p.h.last_launch().is_none());
    p.ui.invoke_games_play("steam:620".into());
    p.settle();
    assert_eq!(*rig.shell_calls.lock().unwrap(), ["steam://rungameid/620"]);
    assert!(p.h.last_launch().is_some());
    assert!(Library::load(&rig.dir.join("library.json")).games[0].last_played > 0, "launch time is saved");
    // busy (a recording is starting): nothing is launched
    p.ui.set_busy(true);
    p.ui.invoke_games_play("steam:620".into());
    p.settle();
    assert_eq!(rig.shell_calls.lock().unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn play_refuses_tampered_launch_ids_and_unknown_keys() {
    let mut bad_steam = game(1, "Bad Steam");
    bad_steam.key.id = "620 & calc".into();
    let mut bad_epic = game(2, "Bad Epic");
    bad_epic.key = GameKey { source: Source::Epic, id: "x&cmd".into() };
    bad_epic.epic = Some(EpicIds { namespace: "ns".into(), catalog_item_id: "cat".into(), app_name: "x&cmd".into() });
    let mut no_ids = game(3, "No Ids");
    no_ids.key = GameKey { source: Source::Epic, id: "Ginger".into() };
    let (d, rig) = deps("tamper", vec![bad_steam, bad_epic, no_ids, game(620, "Portal 2")]);
    let p = page(d);
    p.open();
    for k in ["steam:620 & calc", "epic:x&cmd", "epic:Ginger", "steam:999", "file:///C:/Windows/System32/calc.exe", r"C:\Windows\System32\calc.exe", "", "steam:", "epic:../x", "steam:0620"] {
        p.ui.invoke_games_play(k.into());
        p.settle();
    }
    assert!(rig.shell_calls.lock().unwrap().is_empty(), "{:?}", rig.shell_calls.lock().unwrap());
    assert!(p.h.last_launch().is_none(), "a refused Play does not start the run-detection window");
    assert_eq!(p.ui.get_games_status().as_str(), NO_LAUNCH);
    p.ui.invoke_games_play("steam:620".into());
    p.settle();
    assert_eq!(*rig.shell_calls.lock().unwrap(), ["steam://rungameid/620"]);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn a_failing_launcher_shows_a_fixed_text() {
    let (mut d, rig) = deps("launchfail", vec![game(620, "Portal 2")]);
    d.shell = Arc::new(|u| Err(format!("boom {u} C:\\Users\\secret\\file")));
    let p = page(d);
    p.open();
    p.ui.invoke_games_play("steam:620".into());
    p.settle();
    assert_eq!(p.ui.get_games_status().as_str(), LAUNCHER_FAILED);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn hide_persists_to_library_file() {
    let (d, rig) = deps("hide", vec![game(620, "Portal 2"), game(70, "Half-Life")]);
    let p = page(d);
    p.open();
    p.ui.invoke_games_hide("steam:620".into(), true);
    p.settle();
    assert_eq!(p.ui.get_games_count(), 1, "hidden games leave the grid");
    assert_eq!(p.ui.get_games_total(), 2);
    let lib = Library::load(&rig.dir.join("library.json"));
    assert!(lib.hidden.contains(&GameKey::parse("steam:620").unwrap()));
    // show hidden brings it back, marked
    p.ui.set_games_show_hidden(true);
    p.ui.invoke_games_show_hidden_changed(true);
    p.settle();
    assert_eq!(p.ui.get_games_count(), 2);
    assert!(p.rows().concat().iter().any(|t| t.key.as_str() == "steam:620" && t.hidden));
    // unhide
    p.ui.invoke_games_hide("steam:620".into(), false);
    p.settle();
    assert!(Library::load(&rig.dir.join("library.json")).hidden.is_empty());
    // a key that is not a listed game is ignored
    p.ui.invoke_games_hide("steam:5".into(), true);
    p.settle();
    assert!(Library::load(&rig.dir.join("library.json")).hidden.is_empty());
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn hide_during_a_scan_applies_to_the_scanned_state_and_unhide_survives_a_rescan() {
    let (mut d, rig) = deps("hidescan", vec![]);
    let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let r2 = release.clone();
    let first = Arc::new(AtomicBool::new(true));
    d.scan = Arc::new(move || {
        // the second scan (the one the Hide arrives in) waits until the test lets it go
        if !first.swap(false, Ordering::SeqCst) {
            let (m, c) = &*r2;
            let mut go = m.lock().unwrap();
            while !*go {
                go = c.wait(go).unwrap();
            }
        }
        scan_of(vec![game(620, "Portal 2"), game(70, "Half-Life")])
    });
    let p = page(d);
    p.open();
    p.ui.invoke_games_rescan();
    std::thread::sleep(Duration::from_millis(50));
    // the scan is in flight: the Hide queues behind it
    p.ui.invoke_games_hide("steam:620".into(), true);
    {
        let (m, c) = &*release;
        *m.lock().unwrap() = true;
        c.notify_all();
    }
    p.settle();
    let lib = Library::load(&rig.dir.join("library.json"));
    assert_eq!(lib.games.len(), 2, "the scan's games were saved");
    assert!(lib.hidden.contains(&GameKey::parse("steam:620").unwrap()), "the Hide was applied to the newest state");
    assert_eq!(p.ui.get_games_count(), 1);
    // unhide, rescan: it stays visible
    p.ui.invoke_games_hide("steam:620".into(), false);
    p.settle();
    p.ui.invoke_games_rescan();
    p.settle();
    assert!(Library::load(&rig.dir.join("library.json")).hidden.is_empty());
    assert_eq!(p.ui.get_games_count(), 2);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn writer_races_keep_the_newest_and_leave_no_temp_files() {
    // many Hide commands from two threads through the one worker: the file always parses and ends as the last one
    let (tx, rx) = channel();
    let dir = tmp("race");
    let d = Arc::new(GamesDeps { library_path: dir.join("library.json"), art_dir: dir.join("art"), steam_root: Arc::new(|| None), scan: Arc::new(|| scan_of(vec![game(1, "A"), game(2, "B")])), shell: Arc::new(|_| Ok(())), background: false, run: Arc::new(NoProcs), exe_index: Arc::new(|g| g.exe_names.clone()), clock: Arc::new(Instant::now), fetch: no_fetch(), unix_now: Arc::new(unix_now), settings_path: dir.join("settings.json") });
    let (cancel, pending) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(100_000)));
    let last = Arc::new(Mutex::new(None));
    let l2 = last.clone();
    let worker = {
        let (d, c, p) = (d.clone(), cancel.clone(), pending.clone());
        std::thread::spawn(move || library_worker(rx, d, c, p, move |s| *l2.lock().unwrap() = Some((s.hidden, s.hide_seq))))
    };
    tx.send(Cmd::Load).unwrap();
    tx.send(Cmd::Rescan { force: false }).unwrap();
    let (k1, k2) = (GameKey::parse("steam:1").unwrap(), GameKey::parse("steam:2").unwrap());
    let senders: Vec<_> = [(k1.clone(), 0u64), (k2.clone(), 1000)]
        .into_iter()
        .map(|(k, base)| {
            let tx = tx.clone();
            std::thread::spawn(move || {
                for i in 0..40u64 {
                    tx.send(Cmd::Hide { key: k.clone(), hidden: i % 2 == 0, seq: base + i }).unwrap();
                }
            })
        })
        .collect();
    for s in senders {
        s.join().unwrap();
    }
    // the very last command, sent after both threads finished, decides
    tx.send(Cmd::Hide { key: k1.clone(), hidden: true, seq: 5000 }).unwrap();
    tx.send(Cmd::Quit).unwrap();
    worker.join().unwrap();
    let (hidden, seq) = last.lock().unwrap().clone().unwrap();
    assert_eq!(seq, 5000);
    let lib = Library::load(&dir.join("library.json"));
    assert_eq!(lib.hidden, hidden, "the file is exactly the last state the worker reported");
    assert!(lib.hidden.contains(&k1));
    assert_eq!(lib.games.len(), 2);
    let left: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(left, ["library.json"], "no temp or .bad files: {left:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg_attr(not(windows), ignore = "game library is Windows-only until L5.3: art reads are confined, icons need an exe")]
fn an_offline_library_drive_keeps_cached_games_and_art() {
    let (d, rig) = deps("offline", vec![]);
    let mut cached = game(620, "Portal 2");
    cached.install_dir = PathBuf::from(r"Z:\Library\steamapps\common\Portal 2");
    cached.art_poster = Some(rig.dir.join("art").join("steam-620-poster.png"));
    let lib = Library { schema: 1, games: vec![cached.clone()], hidden: BTreeSet::new() };
    lib.save(&d.library_path).unwrap();
    let mut d = d;
    // a scan that could not read Steam at all
    d.scan = Arc::new(|| Scan { games: vec![], steam_unread: true, steam_libs_unread: vec![], epic_unread: false });
    let p = page(d);
    p.open();
    assert_eq!(p.titles(), ["Portal 2"]);
    let saved = Library::load(&rig.dir.join("library.json"));
    assert_eq!(saved.games.len(), 1);
    assert_eq!(saved.games[0].art_poster, cached.art_poster);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn a_failing_save_shows_a_fixed_text_without_paths() {
    let (mut d, rig) = deps("savefail", vec![game(620, "Portal 2")]);
    // every save fails: the library path is a directory (Windows) ...
    #[cfg(windows)]
    {
        std::fs::create_dir_all(rig.dir.join("lib-is-a-dir")).unwrap();
        d.library_path = rig.dir.join("lib-is-a-dir");
    }
    // ... or sits below a regular file (unix: `Library::load` moves a directory at that path aside as unreadable,
    // after which the save would succeed)
    #[cfg(not(windows))]
    {
        std::fs::write(rig.dir.join("lib-parent-is-a-file"), b"x").unwrap();
        d.library_path = rig.dir.join("lib-parent-is-a-file").join("library.json");
    }
    let p = page(d);
    p.open();
    assert_eq!(p.ui.get_games_status().as_str(), SAVE_FAILED);
    assert!(!p.ui.get_games_status().contains('\\'));
    assert_eq!(p.titles(), ["Portal 2"], "the list still shows");
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn dropping_the_page_cancels_a_running_scan_without_saving() {
    let (mut d, rig) = deps("cancel", vec![]);
    let started = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let (s2, r2) = (started.clone(), release.clone());
    d.scan = Arc::new(move || {
        s2.store(true, Ordering::SeqCst);
        while !r2.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(2));
        }
        scan_of(vec![game(620, "Portal 2")])
    });
    let p = page(d);
    p.ui.invoke_games_page_shown();
    while !started.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(2));
    }
    let Page { ui, h, _g, .. } = p;
    drop(h);
    release.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(300));
    assert!(!rig.dir.join("library.json").exists(), "a cancelled scan saves nothing");
    pump();
    assert_eq!(ui.get_games_total(), 0, "and lands nothing");
    let _ = std::fs::remove_dir_all(&rig.dir);
}

// ---------------- pictures

fn art_rig(name: &str, n: u32, file_for: impl Fn(u32) -> Option<Vec<u8>>) -> (GamesDeps, Rig) {
    let dir = tmp(name);
    let art_dir = dir.join("art");
    std::fs::create_dir_all(&art_dir).unwrap();
    let mut gs = Vec::new();
    for i in 1..=n {
        let mut g = game(i, &format!("Game {i:03}"));
        if let Some(b) = file_for(i) {
            let p = art_dir.join(format!("steam-{i}-poster.png"));
            std::fs::write(&p, b).unwrap();
            g.art_poster = Some(p);
        }
        gs.push(g);
    }
    let (mut d, rig) = deps(&format!("{name}-rig"), gs);
    d.art_dir = art_dir;
    (d, rig)
}

#[test]
#[cfg_attr(not(windows), ignore = "game library is Windows-only until L5.3: art reads are confined, icons need an exe")]
fn posters_load_only_for_rows_near_the_viewport() {
    let small = png(60, 90);
    let (d, rig) = art_rig("near", 120, |_| Some(small.clone()));
    let p = page(d);
    p.open();
    let cols = p.ui.get_games_cols() as usize;
    assert!(cols >= 4, "{cols}");
    let with_poster = |p: &Page| p.rows().iter().enumerate().flat_map(|(r, row)| row.iter().map(move |t| (r, t.has_poster))).filter(|x| x.1).map(|x| x.0).collect::<BTreeSet<_>>();
    // the initial window is rows 0..=3 (+1)
    let rows_now = with_poster(&p);
    assert!(!rows_now.is_empty() && rows_now.iter().all(|&r| r <= 4), "{rows_now:?}");
    // scroll far down: those rows load, the old ones are reset to the default picture
    p.ui.invoke_games_viewport(10, 12);
    p.settle();
    let rows_now = with_poster(&p);
    assert!(rows_now.iter().all(|&r| (7..=15).contains(&r)), "only rows near 10..12 hold pictures: {rows_now:?}");
    assert!(rows_now.contains(&10) && rows_now.contains(&12));
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn viewport_reports_are_ignored_while_the_page_is_hidden() {
    let small = png(60, 90);
    let (d, rig) = art_rig("hidden", 60, |_| Some(small.clone()));
    let p = page(d);
    p.open();
    p.ui.set_page(0);
    let before = p.h.st.borrow().textures.len();
    p.ui.invoke_games_viewport(5, 6);
    std::thread::sleep(Duration::from_millis(30));
    assert!(p.h.idle(), "no decode request while the page is hidden");
    assert_eq!(p.h.st.borrow().textures.len(), before);
    assert!(p.h.st.borrow().loaded_rows.iter().all(|&r| r <= 4));
    assert_eq!(p.h.st.borrow().range, (0, 3), "a report while hidden changes nothing");
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn late_decode_for_old_generation_is_dropped() {
    let small = png(60, 90);
    let (d, rig) = art_rig("late", 6, |_| Some(small.clone()));
    let p = page(d);
    p.open();
    let key = GameKey::parse("steam:1").unwrap();
    let (gen, before) = {
        let st = p.h.st.borrow();
        (st.gen, st.textures.len())
    };
    // a result of the previous page generation arrives after a rebuild
    on_decoded(&p.ui, gen - 1, key.clone(), Kind::Hero, Some((4, 4, vec![255; 64])));
    assert_eq!(p.h.st.borrow().textures.len(), before, "dropped");
    assert!(p.ui.get_games_hero_art().size().width == 0);
    on_decoded(&p.ui, gen, key.clone(), Kind::Hero, Some((4, 4, vec![255; 64])));
    assert_eq!(p.h.st.borrow().textures.len(), before + 1, "the current generation is kept");
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn texture_cache_stays_within_the_budget_while_scrolling_a_big_library() {
    let small = png(30, 45);
    let (d, rig) = art_rig("budget", 170, |_| Some(small.clone()));
    let p = page(d);
    p.open();
    // the whole library scrolled past, a window at a time: the cache never grows past the budget
    let rows = p.h.st.borrow().row_models.len() as i32;
    for first in (0..rows).step_by(4) {
        p.ui.invoke_games_viewport(first, first + 3);
        p.settle();
    }
    let st = p.h.st.borrow();
    assert!(st.textures.bytes() <= art::TEXTURE_BUDGET);
    assert!(st.textures.len() <= 150);
    drop(st);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
#[cfg(windows)]
fn run_job_refuses_everything_that_is_not_a_plain_image_inside_the_art_folders() {
    let dir = tmp("jobs");
    let art_dir = dir.join("art");
    std::fs::create_dir_all(&art_dir).unwrap();
    let roots = vec![art_dir.clone()];
    let job = |path: PathBuf| Job { gen: 0, key: GameKey::parse("steam:1").unwrap(), kind: Kind::Poster, path, roots: roots.clone() };
    let good = art_dir.join("good.png");
    std::fs::write(&good, png(60, 90)).unwrap();
    assert!(run_job(&job(good.clone())).is_some());
    // outside the roots, `..`, UNC, device and relative paths, another drive
    let outside = dir.join("outside.png");
    std::fs::write(&outside, png(60, 90)).unwrap();
    for p in [outside.clone(), art_dir.join("..").join("outside.png"), PathBuf::from(r"\\127.0.0.1\share\a.png"), PathBuf::from(r"\\?\UNC\127.0.0.1\share\a.png"), PathBuf::from(r"\\.\C:\x.png"), PathBuf::from("good.png"), PathBuf::from(r"Q:\a.png")] {
        assert!(run_job(&job(p.clone())).is_none(), "{p:?}");
    }
    // a symlink and a junction planted in the art folder
    let linked = std::os::windows::fs::symlink_file(&outside, art_dir.join("link.png")).is_ok();
    assert!(linked, "symlink creation needs developer mode or admin");
    assert!(run_job(&job(art_dir.join("link.png"))).is_none());
    std::fs::create_dir_all(dir.join("elsewhere")).unwrap();
    std::fs::write(dir.join("elsewhere").join("x.png"), png(60, 90)).unwrap();
    let j = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(art_dir.join("junc")).arg(dir.join("elsewhere")).output().unwrap();
    assert!(j.status.success());
    assert!(run_job(&job(art_dir.join("junc").join("x.png"))).is_none());
    let _ = std::process::Command::new("cmd").args(["/C", "rmdir"]).arg(art_dir.join("junc")).output();
    // oversize file, decompression bomb, truncated PNG, non-image
    let mut huge = png(8, 8);
    huge.resize(art::MAX_IMAGE as usize + 1, 0);
    std::fs::write(art_dir.join("huge.png"), huge).unwrap();
    assert!(run_job(&job(art_dir.join("huge.png"))).is_none());
    std::fs::write(art_dir.join("bomb.png"), png(5000, 5000)).unwrap();
    assert!(run_job(&job(art_dir.join("bomb.png"))).is_none());
    let full = png(60, 90);
    std::fs::write(art_dir.join("trunc.png"), &full[..full.len() / 2]).unwrap();
    assert!(run_job(&job(art_dir.join("trunc.png"))).is_none());
    std::fs::write(art_dir.join("text.png"), b"MZ this is an exe").unwrap();
    assert!(run_job(&job(art_dir.join("text.png"))).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tampered_library_art_paths_never_become_pictures() {
    let dir = tmp("tamper-art");
    let art_dir = dir.join("art");
    std::fs::create_dir_all(&art_dir).unwrap();
    let outside = dir.join("outside.png");
    std::fs::write(&outside, png(60, 90)).unwrap();
    // library.json as another local process could have written it
    let mut lib = Library::default();
    for (i, p) in [r"\\127.0.0.1\share\a.png".to_string(), art_dir.join("..").join("outside.png").to_string_lossy().into_owned(), outside.to_string_lossy().into_owned(), r"Q:\nope.png".to_string()].iter().enumerate() {
        let mut g = game(i as u32 + 1, &format!("G{i}"));
        g.art_poster = Some(PathBuf::from(p));
        lib.games.push(g);
    }
    lib.save(&dir.join("library.json")).unwrap();
    let (mut d, _rig) = deps("tamper-art-rig", vec![]);
    d.library_path = dir.join("library.json");
    d.art_dir = art_dir;
    d.scan = Arc::new(|| Scan { games: vec![], steam_unread: true, steam_libs_unread: vec![], epic_unread: false });
    let p = page(d);
    p.open();
    assert_eq!(p.titles().len(), 4);
    assert!(p.rows().concat().iter().all(|t| !t.has_poster), "no tampered path produced a picture");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg_attr(not(windows), ignore = "game library is Windows-only until L5.3: art reads are confined, icons need an exe")]
fn a_game_without_art_gets_its_exe_icon() {
    let dir = tmp("icon");
    let install = dir.join("G1");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::copy(r"C:\Windows\System32\notepad.exe", install.join("play.exe")).unwrap();
    let mut g = game(1, "Icon Game");
    g.install_dir = install;
    g.exe_names = vec!["play.exe".into()];
    let (d, rig) = deps("icon-rig", vec![g]);
    let p = page(d);
    p.open();
    let t = &p.rows()[0][0];
    assert!(!t.has_poster && t.icon.size().width > 0, "icon shown, generated poster kept");
    let _ = std::fs::remove_dir_all(&rig.dir);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn search_is_debounced_and_the_timer_is_idle_afterwards() {
    let (d, rig) = deps("search", vec![game(620, "Portal 2"), game(70, "Half-Life")]);
    let p = page(d);
    p.open();
    p.ui.invoke_games_search_changed("port".into());
    assert_eq!(p.ui.get_games_count(), 2, "not applied before the pause");
    assert!(p.h.st.borrow().debounce.running());
    std::thread::sleep(Duration::from_millis(60));
    slint::platform::update_timers_and_animations();
    assert_eq!(p.ui.get_games_count(), 2, "still waiting 60 ms after the last key");
    std::thread::sleep(Duration::from_millis(200));
    slint::platform::update_timers_and_animations();
    assert_eq!(p.ui.get_games_count(), 1);
    assert_eq!(p.titles(), ["Portal 2"]);
    assert!(!p.h.st.borrow().debounce.running(), "single-shot: nothing left running");
    // typing on restarts the wait
    p.ui.invoke_games_search_changed("hal".into());
    p.ui.invoke_games_search_changed("half".into());
    std::thread::sleep(Duration::from_millis(200));
    slint::platform::update_timers_and_animations();
    assert_eq!(p.titles(), ["Half-Life"]);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
#[cfg_attr(not(windows), ignore = "game library is Windows-only until L5.3: art reads are confined, icons need an exe")]
fn each_picture_is_decoded_once() {
    let small = png(60, 90);
    let (d, rig) = art_rig("once", 6, |_| Some(small.clone()));
    let p = page(d);
    p.open();
    // the hero's poster and the first tile's poster are the same picture: one job per game, and nothing loops
    assert_eq!(p.h.st.borrow().jobs_sent, 6);
    std::thread::sleep(Duration::from_millis(100));
    p.settle();
    assert_eq!(p.h.st.borrow().jobs_sent, 6);
    // the same rows again (the viewport reports on every scroll tick) hit the cache
    p.ui.invoke_games_viewport(0, 3);
    p.settle();
    assert_eq!(p.h.st.borrow().jobs_sent, 6);
    assert!(p.rows().concat().iter().all(|t| t.has_poster));
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
#[cfg_attr(not(windows), ignore = "game library is Windows-only until L5.3: art reads are confined, icons need an exe")]
fn a_failed_picture_is_not_requested_again() {
    let (d, rig) = art_rig("failed", 3, |i| (i != 2).then(|| png(60, 90)).or(Some(b"not an image".to_vec())));
    let p = page(d);
    p.open();
    for _ in 0..3 {
        p.ui.invoke_games_viewport(0, 3);
        p.settle();
    }
    assert_eq!(p.h.st.borrow().jobs_sent, 3, "the broken file is tried once");
    let has: Vec<bool> = p.rows().concat().iter().map(|t| t.has_poster).collect();
    assert_eq!(has, [true, false, true], "the broken one keeps its generated poster");
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
#[cfg_attr(not(windows), ignore = "game library is Windows-only until L5.3: art reads are confined, icons need an exe")]
fn hero_follows_focus_and_gets_hero_art() {
    let small = png(200, 80);
    let dir = tmp("hero");
    let art_dir = dir.join("art");
    std::fs::create_dir_all(&art_dir).unwrap();
    std::fs::write(art_dir.join("hero-2.png"), &small).unwrap();
    let mut g2 = game(2, "Beta");
    g2.art_hero = Some(art_dir.join("hero-2.png"));
    let (mut d, rig) = deps("hero-rig", vec![game(1, "Alpha"), g2, game(3, "Gamma")]);
    d.art_dir = art_dir;
    let p = page(d);
    p.open();
    assert_eq!(p.ui.get_games_hero().title.as_str(), "Alpha");
    assert_eq!(p.ui.get_games_hero_art().size().width, 0, "Alpha has no hero art");
    p.ui.invoke_games_focus_changed(1);
    p.settle();
    assert_eq!(p.ui.get_games_hero().title.as_str(), "Beta");
    assert_eq!((p.ui.get_games_hero_art().size().width, p.ui.get_games_hero_art().size().height), (HERO_W, HERO_H), "decoded to the hero size; the band crops it");
    // a game after the filter removes it: the hero follows the new first game
    p.ui.invoke_games_hide("steam:2".into(), true);
    p.settle();
    assert_ne!(p.ui.get_games_hero().title.as_str(), "Beta");
    // nothing shown: no hero
    p.ui.invoke_games_hide("steam:1".into(), true);
    p.ui.invoke_games_hide("steam:3".into(), true);
    p.settle();
    assert_eq!(p.ui.get_games_hero().key.as_str(), "");
    assert_eq!(p.ui.get_games_focus(), -1);
    let _ = std::fs::remove_dir_all(&rig.dir);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rows_are_cut_again_when_the_window_changes_the_column_count() {
    let games: Vec<Game> = (1..=40).map(|i| game(i, &format!("G{i:02}"))).collect();
    let (d, rig) = deps("cols", games);
    let p = page(d);
    p.open();
    let wide_cols = p.ui.get_games_cols() as usize;
    assert_eq!(p.rows()[0].len(), wide_cols);
    p.ui.window().set_size(slint::PhysicalSize::new(640, 480));
    let narrow_cols = p.ui.get_games_cols() as usize;
    assert!(narrow_cols < wide_cols, "{narrow_cols} {wide_cols}");
    // the page reports its viewport after the resize: Rust notices the new column count, and cuts the rows once the
    // reports stop (a drag reports many times)
    let gen = p.h.st.borrow().gen;
    for _ in 0..5 {
        p.ui.invoke_games_viewport(0, 1);
    }
    assert_eq!(p.rows()[0].len(), wide_cols, "not cut at once");
    assert_eq!(p.h.st.borrow().gen, gen, "no page generation per report");
    std::thread::sleep(Duration::from_millis(250));
    slint::platform::update_timers_and_animations();
    p.settle();
    assert_eq!(p.h.st.borrow().gen, gen + 1, "one rebuild");
    assert!(!p.h.st.borrow().cols_timer.running(), "single-shot");
    assert_eq!(p.rows()[0].len(), narrow_cols);
    assert_eq!(p.rows().concat().len(), 40);
    // flat indices stay in order
    assert!(p.rows().concat().iter().enumerate().all(|(i, t)| t.idx == i as i32));
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn a_snapshot_older_than_the_last_hide_does_not_undo_it() {
    let (d, rig) = deps("stale", vec![game(620, "Portal 2"), game(70, "Half-Life")]);
    let p = page(d);
    p.open();
    p.ui.invoke_games_hide("steam:620".into(), true);
    // the worker has not seen the Hide yet: a scan result that was already on its way carries the old hidden set
    let (games, roots) = {
        let st = p.h.st.borrow();
        (st.games.clone(), st.roots.clone())
    };
    on_snapshot(&p.ui, Snapshot { games, hidden: BTreeSet::new(), roots, status: "", scanning: false, rescan: false, hide_seq: 0 });
    assert_eq!(p.ui.get_games_count(), 1, "the user's Hide stays");
    p.settle();
    assert_eq!(p.ui.get_games_count(), 1);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn a_cancelled_worker_does_not_even_scan() {
    let (tx, rx) = channel();
    let dir = tmp("cancel-first");
    let scans = Arc::new(AtomicUsize::new(0));
    let s2 = scans.clone();
    let d = Arc::new(GamesDeps { library_path: dir.join("library.json"), art_dir: dir.join("art"), steam_root: Arc::new(|| None), scan: Arc::new(move || { s2.fetch_add(1, Ordering::SeqCst); scan_of(vec![game(1, "A")]) }), shell: Arc::new(|_| Ok(())), background: false, run: Arc::new(NoProcs), exe_index: Arc::new(|g| g.exe_names.clone()), clock: Arc::new(Instant::now), fetch: no_fetch(), unix_now: Arc::new(unix_now), settings_path: dir.join("settings.json") });
    let landed = Arc::new(AtomicUsize::new(0));
    let l2 = landed.clone();
    tx.send(Cmd::Rescan { force: false }).unwrap();
    tx.send(Cmd::Quit).unwrap();
    library_worker(rx, d, Arc::new(AtomicBool::new(true)), Arc::new(AtomicUsize::new(10)), move |_| { l2.fetch_add(1, Ordering::SeqCst); });
    assert_eq!(scans.load(Ordering::SeqCst), 0, "a cancelled rescan never reads the machine");
    assert_eq!(landed.load(Ordering::SeqCst), 0);
    assert!(!dir.join("library.json").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg(windows)]
fn the_library_worker_really_runs_at_background_priority() {
    use windows::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
    let (tx, rx) = channel();
    let dir = tmp("bgprio");
    let d = Arc::new(GamesDeps { library_path: dir.join("library.json"), art_dir: dir.join("art"), steam_root: Arc::new(|| None), scan: Arc::new(|| scan_of(vec![])), shell: Arc::new(|_| Ok(())), background: true, run: Arc::new(NoProcs), exe_index: Arc::new(|g| g.exe_names.clone()), clock: Arc::new(Instant::now), fetch: no_fetch(), unix_now: Arc::new(unix_now), settings_path: dir.join("settings.json") });
    let seen = Arc::new(Mutex::new(None));
    let s2 = seen.clone();
    tx.send(Cmd::Load).unwrap();
    tx.send(Cmd::Quit).unwrap();
    let w = std::thread::spawn(move || library_worker(rx, d, Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(10)), move |_| *s2.lock().unwrap() = Some(unsafe { GetThreadPriority(GetCurrentThread()) })));
    w.join().unwrap();
    let normal = std::thread::spawn(|| unsafe { GetThreadPriority(GetCurrentThread()) }).join().unwrap();
    assert!(seen.lock().unwrap().unwrap() < normal, "scan and save run below normal priority");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg_attr(not(windows), ignore = "game library is Windows-only until L5.3: art reads are confined, icons need an exe")]
fn a_picture_that_failed_is_tried_again_after_a_rescan() {
    let (d, rig) = art_rig("retry", 2, |i| Some(if i == 1 { b"broken".to_vec() } else { png(60, 90) }));
    let art_file = d.art_dir.join("steam-1-poster.png");
    let p = page(d);
    p.open();
    assert_eq!(p.h.st.borrow().jobs_sent, 2);
    assert!(!p.rows()[0][0].has_poster);
    // the file is replaced by a good one; a rescan clears the failure memory
    std::fs::write(&art_file, png(60, 90)).unwrap();
    p.ui.invoke_games_rescan();
    p.settle();
    assert!(p.rows().concat().iter().all(|t| t.has_poster), "retried and shown");
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
#[cfg(windows)]
fn the_picture_workers_run_at_background_priority_and_stop_when_the_page_goes() {
    use windows::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
    let (tx, rx) = channel();
    let (out_tx, out_rx) = channel();
    let (live, pending) = (Arc::new(AtomicU64::new(1)), Arc::new(AtomicUsize::new(1)));
    spawn_decoders(rx, true, live, pending, move |_, _, _, _| {
        let _ = out_tx.send(unsafe { GetThreadPriority(GetCurrentThread()) });
    });
    tx.send(Job { gen: 1, key: GameKey::parse("steam:1").unwrap(), kind: Kind::Poster, path: PathBuf::from(r"C:
ope.png"), roots: vec![] }).unwrap();
    let prio = out_rx.recv_timeout(Duration::from_secs(30)).expect("a result");
    let normal = std::thread::spawn(|| unsafe { GetThreadPriority(GetCurrentThread()) }).join().unwrap();
    assert!(prio < normal, "picture decoding runs below normal priority");
    // dropping the sender ends the workers (the channel closes)
    drop(tx);
    assert!(out_rx.recv_timeout(Duration::from_millis(500)).is_err());
}

#[test]
#[cfg_attr(not(windows), ignore = "game library is Windows-only until L5.3: art reads are confined, icons need an exe")]
fn hide_keeps_decoded_textures_and_decodes_nothing_again() {
    let small = png(60, 90);
    let (d, rig) = art_rig("hidekeep", 6, |_| Some(small.clone()));
    let p = page(d);
    p.open();
    let jobs = p.h.st.borrow().jobs_sent;
    let textures = p.h.st.borrow().textures.len();
    assert!(jobs >= 6 && textures >= 6);
    p.ui.invoke_games_hide("steam:3".into(), true);
    p.settle();
    assert_eq!(p.ui.get_games_count(), 5);
    assert_eq!(p.h.st.borrow().jobs_sent, jobs, "Hide decodes nothing again");
    assert_eq!(p.h.st.borrow().textures.len(), textures, "and drops no texture");
    assert!(p.rows().concat().iter().all(|t| t.has_poster), "the pictures are still on the tiles");
    p.ui.invoke_games_hide("steam:3".into(), false);
    p.settle();
    assert_eq!(p.h.st.borrow().jobs_sent, jobs);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
#[cfg_attr(not(windows), ignore = "game library is Windows-only until L5.3: art reads are confined, icons need an exe")]
fn a_snapshot_drops_only_the_pictures_of_games_whose_art_changed() {
    let small = png(60, 90);
    let (d, rig) = art_rig("snapchg", 3, |_| Some(small.clone()));
    let p = page(d);
    p.open();
    let (mut games, roots) = {
        let st = p.h.st.borrow();
        (st.games.clone(), st.roots.clone())
    };
    let moved = games.iter().position(|g| g.key.id == "2").unwrap();
    games[moved].art_poster = games[moved].art_poster.take().map(|a| a.with_file_name("other.png"));
    on_snapshot(&p.ui, Snapshot { games, hidden: BTreeSet::new(), roots, status: "", scanning: false, rescan: false, hide_seq: 0 });
    let mut st = p.h.st.borrow_mut();
    let mut has = |id: &str| st.textures.get(&(GameKey::parse(&format!("steam:{id}")).unwrap(), Kind::Poster)).is_some();
    assert!(has("1") && has("3"), "unchanged games keep their texture");
    assert!(!has("2"), "the game whose art path changed loses it");
    drop(st);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn a_second_click_within_two_seconds_does_not_launch_again() {
    let (d, rig) = deps("dbl", vec![game(620, "Portal 2")]);
    let p = page(d);
    p.open();
    p.ui.invoke_games_play("steam:620".into());
    p.ui.invoke_games_play("steam:620".into());
    p.settle();
    assert_eq!(rig.shell_calls.lock().unwrap().len(), 1);
    // after the gap it launches again
    p.h.st.borrow_mut().last_launch = Instant::now().checked_sub(Duration::from_secs(3));
    p.ui.invoke_games_play("steam:620".into());
    p.settle();
    assert_eq!(rig.shell_calls.lock().unwrap().len(), 2);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn no_art_folder_without_a_data_dir_and_steam_is_looked_up_again_on_rescan() {
    let (d, rig) = deps("roots", vec![]);
    let steam = Some(PathBuf::from(r"C:\Steam"));
    let mut none = d;
    none.art_dir = PathBuf::new();
    // `Path::join` adds `/` off Windows
    #[cfg(windows)]
    assert_eq!(roots_for(&none, &steam), [PathBuf::from(r"C:\Steam\appcache\librarycache")]);
    #[cfg(not(windows))]
    assert_eq!(roots_for(&none, &steam), [Path::new(r"C:\Steam").join("appcache").join("librarycache")]);
    assert!(roots_for(&none, &None).is_empty(), "an empty art folder is no root, not the working directory");
    none.art_dir = rig.dir.join("art");
    assert_eq!(roots_for(&none, &None), [rig.dir.join("art")]);
    // Rescan asks for the Steam folder again
    let (mut d, rig2) = deps("steamagain", vec![game(1, "A")]);
    let calls = Arc::new(AtomicUsize::new(0));
    let c2 = calls.clone();
    d.steam_root = Arc::new(move || {
        c2.fetch_add(1, Ordering::SeqCst);
        None
    });
    let p = page(d);
    p.open();
    assert_eq!(calls.load(Ordering::SeqCst), 2, "Load and the first Rescan");
    p.ui.invoke_games_rescan();
    p.settle();
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    let _ = std::fs::remove_dir_all(&rig.dir);
    let _ = std::fs::remove_dir_all(&rig2.dir);
}

#[test]
fn dropping_the_page_ends_the_picture_workers() {
    let small = png(60, 90);
    let (d, rig) = art_rig("dropw", 3, |_| Some(small.clone()));
    let p = page(d);
    p.open();
    let live = p.h.st.borrow().live_gen.clone();
    assert!(Arc::strong_count(&live) >= 3, "state and two workers share it");
    drop(p);
    let end = Instant::now() + Duration::from_secs(5);
    while Arc::strong_count(&live) > 1 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(Arc::strong_count(&live), 1, "the workers ended: the page state no longer lives in the thread-local");
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn a_decode_that_lands_after_its_row_scrolled_away_does_not_touch_the_tile() {
    let small = png(60, 90);
    let (d, rig) = art_rig("late", 120, |_| Some(small.clone()));
    let p = page(d);
    p.open();
    p.ui.invoke_games_viewport(10, 12);
    p.settle();
    let (gen, loaded0) = {
        let st = p.h.st.borrow();
        (st.gen, st.loaded_rows.contains(&0))
    };
    assert!(!loaded0, "row 0 is far from the viewport now");
    assert!(!p.rows()[0][0].has_poster);
    on_decoded(&p.ui, gen, GameKey::parse("steam:1").unwrap(), Kind::Poster, Some((2, 2, vec![255; 16])));
    assert!(!p.rows()[0][0].has_poster, "a row that is not loaded keeps its default picture");
    assert!(p.h.st.borrow().textures.len() > 0);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
#[cfg_attr(not(windows), ignore = "game library is Windows-only until L5.3: art reads are confined, icons need an exe")]
fn the_icon_job_is_confined_to_the_install_folder_and_needs_a_bare_exe_name() {
    let dir = tmp("iconjob");
    let (inst, out) = (dir.join("inst"), dir.join("out"));
    std::fs::create_dir_all(&inst).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    std::fs::copy(r"C:\\Windows\\System32\\notepad.exe", inst.join("g.exe")).unwrap();
    std::fs::copy(r"C:\\Windows\\System32\\notepad.exe", out.join("x.exe")).unwrap();
    let job = |path: PathBuf| Job { gen: 0, key: GameKey::parse("steam:1").unwrap(), kind: Kind::Icon, path, roots: vec![inst.clone()] };
    assert!(run_job(&job(inst.join("g.exe"))).is_some());
    assert!(run_job(&job(out.join("x.exe"))).is_none(), "outside the install folder");
    assert!(run_job(&job(inst.join("..").join("out").join("x.exe"))).is_none());
    // an absolute first exe name never becomes a request
    let mut g = game(1, "Abs");
    g.install_dir = inst.clone();
    g.exe_names = vec![out.join("x.exe").to_string_lossy().into_owned()];
    let (d, rig) = deps("iconjob-rig", vec![g]);
    let p = page(d);
    p.open();
    assert_eq!(p.h.st.borrow().jobs_sent, 0, "no job for an absolute exe name");
    assert!(p.rows()[0][0].icon.size().width == 0);
    let _ = std::fs::remove_dir_all(&rig.dir);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------- run detection

#[derive(Default)]
struct FakeRun {
    procs: Mutex<Vec<(u32, String)>>,
    snapshots: AtomicUsize,
}

impl FakeRun {
    fn set(&self, p: &[(u32, &str)]) {
        *self.procs.lock().unwrap() = p.iter().map(|(i, e)| (*i, e.to_string())).collect();
    }
}

impl RunSources for FakeRun {
    fn processes(&self) -> Vec<run::ProcInfo> {
        self.snapshots.fetch_add(1, Ordering::SeqCst);
        self.procs.lock().unwrap().iter().map(|(pid, exe)| run::ProcInfo { pid: *pid, exe: exe.clone() }).collect()
    }
    /// Every process runs from game 1's install folder (`C:\Games\G1`).
    fn identity(&self, pid: u32) -> Option<run::Identity> {
        let exe = self.procs.lock().unwrap().iter().find(|(p, _)| *p == pid)?.1.clone();
        Some(run::Identity { path: format!(r"C:\Games\G1\{exe}"), created: 1 })
    }
    fn windows(&self) -> Vec<run::GameWin> {
        Vec::new()
    }
}

/// A page whose process list and clock the test controls.
fn run_page(name: &str) -> (Page, Rig, Arc<FakeRun>, Arc<Mutex<Instant>>) {
    let mut g = game(1, "A");
    g.exe_names = vec!["a.exe".into()];
    let (mut d, rig) = deps(name, vec![g, game(2, "B")]);
    let (fake, clock) = (Arc::new(FakeRun::default()), Arc::new(Mutex::new(Instant::now() + Duration::from_secs(3600))));
    d.run = fake.clone();
    let c = clock.clone();
    d.clock = Arc::new(move || *c.lock().unwrap());
    let p = page(d);
    super::super::visible::wire(&p.ui);
    // the first pass records the initial values; only later writes count as changes
    changes();
    (p, rig, fake, clock)
}

/// Runs the `changed` handlers a property write queued (what the event loop does before a frame).
fn changes() {
    slint::platform::update_timers_and_animations();
}

fn live_keys(p: &Page) -> Vec<String> {
    p.rows().concat().iter().filter(|t| t.live).map(|t| t.key.to_string()).collect()
}

#[test]
fn timers_stop_when_page_hidden_or_minimised() {
    let (p, _rig, _fake, clock) = run_page("hidden");
    let visible = super::super::visible::set_minimized;
    p.open();
    changes();
    p.ui.set_page(0);
    changes();
    assert!(!poll_timer_running(), "page left");
    p.ui.set_page(PAGE);
    changes();
    assert!(poll_timer_running(), "page shown");
    visible(&p.ui, true);
    assert!(!poll_timer_running(), "minimised");
    visible(&p.ui, false);
    assert!(poll_timer_running(), "restored");
    // a game launched a minute ago keeps the poll alive on any page, minimised or not
    p.ui.set_page(0);
    changes();
    assert!(!poll_timer_running());
    p.h.st.borrow_mut().last_launch = Some(*clock.lock().unwrap() - Duration::from_secs(60));
    reevaluate(&p.ui);
    assert!(poll_timer_running(), "launched 1 min ago");
    visible(&p.ui, true);
    assert!(poll_timer_running(), "still within the launch window while minimised");
    visible(&p.ui, false);
}

#[test]
fn no_poll_without_games_page_or_recent_launch() {
    let (p, _rig, fake, clock) = run_page("window");
    p.open();
    p.ui.set_page(0);
    changes();
    p.h.st.borrow_mut().last_launch = Some(*clock.lock().unwrap());
    reevaluate(&p.ui);
    assert!(poll_timer_running());
    p.settle();
    *clock.lock().unwrap() += Duration::from_secs(11 * 60);
    let before = fake.snapshots.load(Ordering::SeqCst);
    tick(&p.ui);
    p.settle();
    assert!(!poll_timer_running(), "the launch window is over");
    assert_eq!(fake.snapshots.load(Ordering::SeqCst), before, "an expired tick takes no snapshot");
    assert!(p.h.running().is_empty());
}

#[test]
fn live_flag_set_from_detector_and_play_disabled_while_running() {
    let (p, rig, fake, _clock) = run_page("live");
    p.open();
    assert!(live_keys(&p).is_empty());
    fake.set(&[(7, "A.exe"), (8, "other.exe")]);
    tick(&p.ui);
    p.settle();
    assert_eq!(live_keys(&p), ["steam:1"]);
    assert_eq!(p.h.running().get(&GameKey { source: Source::Steam, id: "1".into() }), Some(&vec![7]));
    assert_eq!(running_games(), vec![(GameKey { source: Source::Steam, id: "1".into() }, "A".to_string(), vec![7])]);
    assert!(p.ui.get_games_hero().live, "hero shows the focused game, which runs");
    p.ui.invoke_games_play("steam:1".into());
    p.settle();
    assert!(rig.shell_calls.lock().unwrap().is_empty(), "Play is refused while the game runs");
    // the game ends: the next tick clears the badge and Play works again
    fake.set(&[]);
    tick(&p.ui);
    p.settle();
    assert!(live_keys(&p).is_empty() && !p.ui.get_games_hero().live);
    p.ui.invoke_games_play("steam:1".into());
    p.settle();
    assert_eq!(rig.shell_calls.lock().unwrap().len(), 1);
}

#[test]
fn a_hidden_page_drops_the_live_badge_and_a_busy_poll_skips_ticks() {
    let (p, _rig, fake, _clock) = run_page("busy");
    p.open();
    fake.set(&[(7, "a.exe")]);
    tick(&p.ui);
    p.settle();
    assert_eq!(live_keys(&p).len(), 1);
    // a poll in flight: the next tick does not start another
    p.h.st.borrow().poll_busy.store(true, Ordering::SeqCst);
    let n = fake.snapshots.load(Ordering::SeqCst);
    tick(&p.ui);
    p.settle();
    assert_eq!(fake.snapshots.load(Ordering::SeqCst), n);
    p.h.st.borrow().poll_busy.store(false, Ordering::SeqCst);
    p.ui.set_page(0);
    changes();
    assert!(!poll_timer_running(), "poll stopped");
    assert!(p.h.running().is_empty(), "nothing is claimed");
    assert!(live_keys(&p).is_empty(), "no badge");
}

#[test]
fn exe_names_are_indexed_on_the_worker_saved_and_reused_until_a_forced_rescan() {
    let (mut d, rig) = deps("exeidx", vec![game(1, "A"), game(2, "B")]);
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    d.exe_index = Arc::new(move |g| {
        c.fetch_add(1, Ordering::SeqCst);
        vec![format!("g{}.exe", g.key.id)]
    });
    let p = page(d);
    p.open();
    assert_eq!(calls.load(Ordering::SeqCst), 2, "one index per game, on the library worker");
    let saved = Library::load(&rig.dir.join("library.json"));
    assert_eq!(saved.games.iter().map(|g| g.exe_names.clone()).collect::<Vec<_>>(), [vec!["g1.exe"], vec!["g2.exe"]]);
    // a Rescan that is not forced (the first open of a later session) keeps the cached lists
    send_lib(&p.h.st.borrow(), Cmd::Rescan { force: false });
    p.settle();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    // the Rescan button reads every folder again
    p.ui.invoke_games_rescan();
    p.settle();
    assert_eq!(calls.load(Ordering::SeqCst), 4);
}

#[test]
fn a_result_landing_after_the_page_was_left_is_dropped() {
    let (p, _rig, fake, _clock) = run_page("late");
    p.open();
    fake.set(&[(7, "a.exe")]);
    tick(&p.ui);
    // the page is left while the snapshot is still on its way to the UI thread
    p.ui.set_page(0);
    changes();
    p.settle();
    assert!(p.h.running().is_empty() && live_keys(&p).is_empty());
}

#[test]
fn games_without_exe_names_cost_no_process_snapshot() {
    let (mut d, _rig) = deps("noexe", vec![game(1, "A")]);
    let fake = Arc::new(FakeRun::default());
    d.run = fake.clone();
    let p = page(d);
    super::super::visible::wire(&p.ui);
    changes();
    p.open();
    tick(&p.ui);
    p.settle();
    assert!(poll_timer_running());
    assert_eq!(fake.snapshots.load(Ordering::SeqCst), 0);
}

#[test]
fn a_rebuilt_grid_keeps_the_live_badge() {
    let (p, _rig, fake, _clock) = run_page("rebuild");
    p.open();
    fake.set(&[(7, "a.exe")]);
    tick(&p.ui);
    p.settle();
    assert_eq!(live_keys(&p), ["steam:1"]);
    p.ui.invoke_games_show_hidden_changed(true);
    assert_eq!(live_keys(&p), ["steam:1"], "new rows are built from the running set");
}

// ---------------------------------------------------------------- recording a game

/// Hooks: the game shows window 5 (`None`: no window), no fullscreen.
fn window_hooks(win: Option<isize>, fullscreen: bool) -> super::super::record::GameHooks {
    let gw = |hwnd| run::GameWin { pid: 7, hwnd, w: 800, h: 600, cloaked: false, minimized: false, tool: false, overlay: false };
    super::super::record::GameHooks { window_finder: Arc::new(move |_| win.map(gw)), fullscreen: Arc::new(move |_| fullscreen), ..super::super::record::fake::hooks() }
}

fn live_page(name: &str) -> (Page, Rig, Arc<FakeRun>, super::super::record::fake::TempDir) {
    let (p, rig, fake, _clock) = run_page(name);
    let out = super::super::record::fake::TempDir::new("gamerec");
    p.ui.set_out_dir(out.0.to_string_lossy().as_ref().into());
    p.ui.set_after_record_index(2);
    p.open();
    fake.set(&[(7, "a.exe")]);
    tick(&p.ui);
    p.settle();
    (p, rig, fake, out)
}

fn hero_state(p: &Page) -> (bool, bool) {
    let h = p.ui.get_games_hero();
    (h.live, h.recording)
}

#[test]
fn record_button_records_the_live_game_and_becomes_stop() {
    let (p, _rig, fake, _out) = live_page("rec");
    p.ctx.set_game_hooks(window_hooks(Some(5), false));
    assert_eq!(hero_state(&p), (true, false));
    p.ui.invoke_games_record("steam:1".into());
    super::super::record::fake::pump_until(|| p.ui.get_recording());
    assert_eq!(p.ctx.origin(), Some(super::super::record::Origin::Game));
    let g = p.ctx.game().unwrap();
    assert_eq!((g.key.as_str(), g.pid, g.hwnd, g.title.as_str()), ("steam:1", 7, 5, "A"));
    assert_eq!(hero_state(&p), (true, true), "REC badge and Stop on the hero");
    assert_eq!(status_game(&p.ctx).as_deref(), Some("A"), "the recorded game, though no poll runs");
    assert_eq!(p.ctx.game().map(|g| g.pids), Some(vec![(7, 1)]), "the creation time travels with the pid");
    assert_eq!(live_keys(&p), ["steam:1"]);
    assert!(p.rows().concat().iter().any(|t| t.recording));
    // no process snapshots while recording
    assert!(!poll_timer_running());
    let n = fake.snapshots.load(Ordering::SeqCst);
    tick(&p.ui);
    p.settle();
    assert_eq!(fake.snapshots.load(Ordering::SeqCst), n, "a recording is watched through the capture, not by polling");
    // the same button stops it, and the poll resumes
    p.ui.invoke_games_record("steam:1".into());
    super::super::record::fake::pump_until(|| !p.ui.get_recording() && !p.ui.get_busy());
    assert_eq!((p.counts.starts(), p.counts.stops()), (1, 1));
    assert!(poll_timer_running(), "the page is shown again without a recording");
    p.settle();
    assert_eq!(hero_state(&p), (true, false));
}

#[test]
fn audio_pid_is_the_window_owner_not_the_lowest_pid() {
    let (p, _rig, fake, _out) = live_page("audpid");
    fake.set(&[(7, "a.exe"), (9, "a.exe")]);
    tick(&p.ui);
    p.settle();
    let hooks = super::super::record::GameHooks {
        window_finder: Arc::new(|_| Some(run::GameWin { pid: 9, hwnd: 5, w: 800, h: 600, cloaked: false, minimized: false, tool: false, overlay: false })),
        ..window_hooks(None, false)
    };
    p.ctx.set_game_hooks(hooks);
    p.ui.invoke_games_record("steam:1".into());
    super::super::record::fake::pump_until(|| p.ui.get_recording());
    let g = p.ctx.game().unwrap();
    assert_eq!((g.pid, g.pids), (9, vec![(7, 1), (9, 1)]), "loopback audio follows the window's process");
}

#[test]
fn record_needs_a_live_game_and_a_window() {
    let (p, _rig, _fake, _out) = live_page("norec");
    p.ctx.set_game_hooks(window_hooks(None, false));
    p.ui.invoke_games_record("steam:1".into());
    super::super::record::fake::pump_until(|| p.ui.get_games_status().to_string() == NO_WINDOW);
    p.ui.invoke_games_record("steam:2".into()); // not running
    p.ui.invoke_games_record("steam:999".into());
    p.ui.invoke_games_record("bogus".into());
    assert_eq!(p.counts.starts(), 0);
    assert!(!p.ui.get_recording() && !p.ui.get_busy());
}

#[test]
fn fullscreen_warning_shows_in_status_and_recording_still_starts() {
    let (p, _rig, _fake, _out) = live_page("fs");
    p.ctx.set_game_hooks(window_hooks(Some(5), true));
    p.ui.invoke_games_record("steam:1".into());
    super::super::record::fake::pump_until(|| p.ui.get_recording());
    assert!(p.ui.get_status().to_string().contains(recorder::games::record::FULLSCREEN_WARNING), "{}", p.ui.get_status());
    assert_eq!(p.counts.starts(), 1);
}

#[test]
fn status_game_is_only_the_recorded_title_without_invisible_characters() {
    let (p, _rig, _fake, _out) = live_page("title");
    p.ctx.set_game_hooks(window_hooks(Some(5), false));
    assert_eq!(status_game(&p.ctx), None, "a running game that is not recorded stays private");
    p.h.st.borrow_mut().games[0].title = "Evil\u{202e}gpj".into();
    p.ui.invoke_games_record("steam:1".into());
    super::super::record::fake::pump_until(|| p.ui.get_recording());
    assert_eq!(status_game(&p.ctx).as_deref(), Some("Evilgpj"));
}

// ---------------------------------------------------------------- game database freshness

use recorder::games::net::NetError;
use recorder::games::sync::{SNOOZE_SECS, STALE_SECS};
use recorder::settings::Settings;

const NOW: i64 = 1_800_000_000;

/// Serves a PNG for every poster and an empty store answer; counts every request. No network.
struct Scripted {
    calls: AtomicUsize,
    offline: bool,
    cancel_on_first: bool,
}

impl Scripted {
    fn new() -> Arc<Scripted> {
        Arc::new(Scripted { calls: AtomicUsize::new(0), offline: false, cancel_on_first: false })
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Fetch for Scripted {
    fn get(&self, url: &str, _hosts: &[&str], _max: u64, dest: &Path, cancel: &AtomicBool) -> Result<(), NetError> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if self.offline {
            return Err(NetError::Offline);
        }
        if self.cancel_on_first && n == 0 {
            // a recording starts while the first request is on its way
            cancel_sync();
        }
        if cancel.load(Ordering::SeqCst) {
            return Err(NetError::Cancelled);
        }
        let body = if url.contains("GetItems") { br#"{"response":{"store_items":[]}}"#.to_vec() } else { png(4, 4) };
        std::fs::write(dest, body).unwrap();
        Ok(())
    }
}

fn no_fetch() -> Arc<dyn Fetch + Send + Sync> {
    Scripted::new()
}

/// A page whose clock is `NOW`, whose fetcher is `f`, and whose choice starts as `choice` with the given stamps.
fn db_page(name: &str, f: Arc<Scripted>, choice: GameDbChoice, last_synced: Option<i64>, dismissed: Option<i64>) -> (Page, Rig) {
    let (mut d, rig) = deps(name, vec![game(620, "Portal 2"), game(70, "Half-Life")]);
    d.fetch = f;
    d.unix_now = Arc::new(|| NOW);
    let p = page(d);
    super::super::settings::set_game_db(super::super::settings::GameDb { choice, last_synced, dismissed_until: dismissed });
    (p, rig)
}

/// Runs due timers (nothing else does in the headless platform) and queued work until `done`.
fn timers_until(mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < end, "timed out waiting");
        slint::platform::update_timers_and_animations();
        pump();
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn saved(rig: &Rig) -> Settings {
    Settings::load(&rig.dir.join("settings.json"))
}

#[test]
fn dialog_shows_on_first_games_visit_only_when_ask_and_not_snoozed() {
    for (choice, dismissed, want) in [
        (GameDbChoice::Ask, None, true),
        (GameDbChoice::Ask, Some(NOW), true),
        (GameDbChoice::Ask, Some(NOW + 1), false),
        (GameDbChoice::Yes, None, false),
        (GameDbChoice::Never, None, false),
    ] {
        let (p, rig) = db_page("dbsync-dlg", Scripted::new(), choice, Some(NOW), dismissed);
        p.open();
        assert_eq!(p.ui.get_game_sync_open(), want, "{choice:?} {dismissed:?}");
        if want {
            assert!(p.ui.get_game_sync_title().starts_with("Sync game database"));
            assert!(p.ui.get_game_sync_detail().contains("(2 games: about 0.6 MB)"), "{}", p.ui.get_game_sync_detail());
            assert!(!p.ui.get_game_sync_armed(), "dead for the first 500 ms");
            timers_until(|| p.ui.get_game_sync_armed());
        }
        let _ = std::fs::remove_dir_all(&rig.dir);
    }
}

#[test]
fn the_dialog_is_dead_again_every_time_it_reopens() {
    let (p, rig) = db_page("dbsync-rearm", Scripted::new(), GameDbChoice::Ask, None, None);
    p.open();
    timers_until(|| p.ui.get_game_sync_armed());
    p.ui.invoke_game_sync_later();
    assert!(!p.ui.get_game_sync_open() && !p.ui.get_game_sync_armed());
    p.ui.invoke_game_db_change();
    assert!(p.ui.get_game_sync_open() && !p.ui.get_game_sync_armed(), "a reopened dialog starts unarmed");
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn not_now_snoozes_7_days_and_stays_ask() {
    let f = Scripted::new();
    let (p, rig) = db_page("dbsync-later", f.clone(), GameDbChoice::Ask, None, None);
    p.open();
    p.ui.invoke_game_sync_later();
    assert!(!p.ui.get_game_sync_open());
    let s = saved(&rig);
    assert_eq!((s.game_db_sync_choice, s.game_db_hint_dismissed_until), (GameDbChoice::Ask, Some(NOW + SNOOZE_SECS)));
    p.ui.invoke_games_page_shown();
    assert!(!p.ui.get_game_sync_open(), "snoozed");
    assert_eq!(f.calls(), 0, "Not now never touches the network");
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn dont_ask_again_sets_never_and_hides_hint_forever() {
    let f = Scripted::new();
    let (p, rig) = db_page("dbsync-never", f.clone(), GameDbChoice::Ask, None, None);
    p.open();
    p.ui.invoke_game_sync_never();
    p.settle();
    assert_eq!(saved(&rig).game_db_sync_choice, GameDbChoice::Never);
    assert_eq!(p.ui.get_game_db_mode(), 2);
    p.ui.invoke_games_page_shown();
    p.settle();
    assert!(!p.ui.get_game_sync_open() && !p.ui.get_game_hint_visible());
    assert_eq!(f.calls(), 0);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn sync_now_sets_yes_and_starts_worker_with_fake_fetch() {
    let f = Scripted::new();
    let (p, rig) = db_page("dbsync-now", f.clone(), GameDbChoice::Ask, None, None);
    p.open();
    p.ui.invoke_game_sync_now();
    assert!(p.ui.get_game_sync_running());
    p.settle();
    assert!(f.calls() > 0);
    assert!(!p.ui.get_game_sync_running());
    let s = saved(&rig);
    assert_eq!((s.game_db_sync_choice, s.game_db_last_synced), (GameDbChoice::Yes, Some(NOW)));
    assert_eq!(p.ui.get_games_status().as_str(), "Updated art for 2 games");
    assert!(rig.dir.join("art").join("steam-620-poster.png").is_file());
    assert!(p.h.st.borrow().games.iter().all(|g| g.art_poster.is_some()), "the next rescan picks the posters up");
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn offline_message_shown_and_choice_kept() {
    let f = Arc::new(Scripted { calls: AtomicUsize::new(0), offline: true, cancel_on_first: false });
    let (p, rig) = db_page("dbsync-offline", f.clone(), GameDbChoice::Ask, None, None);
    p.open();
    p.ui.invoke_game_sync_now();
    p.settle();
    assert_eq!(p.ui.get_games_status().as_str(), "You're offline. Using games and art found on this PC.");
    let s = saved(&rig);
    assert_eq!((s.game_db_sync_choice, s.game_db_last_synced), (GameDbChoice::Yes, None), "the date stays so the hint keeps asking");
    assert_eq!(f.calls(), 1, "no retry loop");
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn never_choice_makes_no_fetch_calls() {
    let f = Scripted::new();
    let (p, rig) = db_page("dbsync-nofetch", f.clone(), GameDbChoice::Never, None, None);
    p.open();
    p.ui.invoke_games_rescan();
    p.settle();
    p.ui.invoke_game_db_update();
    p.ui.invoke_game_hint_update();
    p.ui.invoke_games_page_shown();
    p.settle();
    assert_eq!(f.calls(), 0);
    assert!(!p.ui.get_game_hint_visible() && !p.ui.get_game_sync_running());
    // "Change" asks again; answering "Not now" still leaves the network alone
    p.ui.invoke_game_db_change();
    assert!(p.ui.get_game_sync_open());
    p.ui.invoke_game_sync_later();
    assert_eq!(f.calls(), 0);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn hint_shows_when_stale_and_dismiss_snoozes() {
    let (p, rig) = db_page("dbsync-hint", Scripted::new(), GameDbChoice::Yes, Some(NOW - STALE_SECS - 86_400), None);
    p.open();
    assert!(p.ui.get_game_hint_visible());
    assert_eq!(p.ui.get_game_hint_text().as_str(), "Game art was last updated 31 days ago.");
    // once per visit: a rescan in the same visit does not bring it back
    p.ui.set_game_hint_visible(false);
    p.ui.invoke_games_rescan();
    p.settle();
    assert!(!p.ui.get_game_hint_visible());
    // a new visit shows it again, and Dismiss snoozes it
    p.ui.invoke_games_page_shown();
    assert!(p.ui.get_game_hint_visible());
    p.ui.invoke_game_hint_dismiss();
    assert!(!p.ui.get_game_hint_visible());
    assert_eq!(saved(&rig).game_db_hint_dismissed_until, Some(NOW + SNOOZE_SECS));
    p.ui.invoke_games_page_shown();
    assert!(!p.ui.get_game_hint_visible());
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn hint_hidden_while_game_running_or_recording() {
    let stale = Some(NOW - 2 * STALE_SECS);
    let (p, rig) = db_page("dbsync-hintrec", Scripted::new(), GameDbChoice::Yes, stale, None);
    p.ui.set_recording(true);
    p.open();
    assert!(!p.ui.get_game_hint_visible(), "recording");
    drop(p); // one page at a time: the page holds the UI pump lock
    let (p2, rig2) = db_page("dbsync-hintrun", Scripted::new(), GameDbChoice::Yes, stale, None);
    p2.h.st.borrow_mut().running.insert(GameKey { source: Source::Steam, id: "620".into() }, vec![7]);
    p2.open();
    assert!(!p2.ui.get_game_hint_visible(), "a game runs");
    let _ = std::fs::remove_dir_all(&rig.dir);
    let _ = std::fs::remove_dir_all(&rig2.dir);
}

#[test]
fn hint_update_runs_the_sync() {
    let f = Scripted::new();
    let (p, rig) = db_page("dbsync-hintgo", f.clone(), GameDbChoice::Yes, None, None);
    p.open();
    assert!(p.ui.get_game_hint_visible());
    p.ui.invoke_game_hint_update();
    assert!(!p.ui.get_game_hint_visible());
    p.settle();
    assert!(f.calls() > 0);
    assert_eq!(saved(&rig).game_db_last_synced, Some(NOW));
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn recording_start_cancels_sync() {
    let f = Arc::new(Scripted { calls: AtomicUsize::new(0), offline: false, cancel_on_first: true });
    let (p, rig) = db_page("dbsync-cancel", f.clone(), GameDbChoice::Yes, Some(NOW), None);
    p.open();
    p.ui.invoke_game_db_update();
    p.settle();
    assert_eq!(p.ui.get_games_status().as_str(), "Art update paused while recording");
    assert_eq!(saved(&rig).game_db_last_synced, None, "a paused run keeps the old date");
    assert_eq!(f.calls(), 1);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn a_real_recording_start_raises_the_cancel_flag() {
    let (p, rig) = db_page("dbsync-startcancel", Scripted::new(), GameDbChoice::Yes, Some(NOW), None);
    let out = super::super::record::fake::TempDir::new("synccancel");
    p.ui.set_out_dir(out.0.to_string_lossy().as_ref().into());
    let flag = Arc::new(AtomicBool::new(false));
    *SYNC_CANCEL.lock().unwrap() = Some(flag.clone());
    super::super::record::start_from(&p.ui, &p.ctx, super::super::record::Origin::User, None, None, None).unwrap();
    assert!(flag.load(Ordering::SeqCst));
    *SYNC_CANCEL.lock().unwrap() = None;
    super::super::record::fake::pump_until(|| p.ui.get_recording());
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn a_sync_never_starts_while_a_game_runs_or_a_recording_runs() {
    let f = Scripted::new();
    let (p, rig) = db_page("dbsync-blocked", f.clone(), GameDbChoice::Yes, None, None);
    p.open();
    p.ui.set_recording(true);
    p.ui.invoke_game_db_update();
    p.settle();
    assert_eq!(f.calls(), 0);
    assert_eq!(p.ui.get_games_status().as_str(), SYNC_WAIT);
    p.ui.set_recording(false);
    p.h.st.borrow_mut().running.insert(GameKey { source: Source::Steam, id: "620".into() }, vec![7]);
    p.ui.invoke_game_db_update();
    p.settle();
    assert_eq!(f.calls(), 0);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[test]
fn a_visible_hint_steps_aside_when_a_game_recording_starts() {
    let (p, rig) = db_page("dbsync-hintaside", Scripted::new(), GameDbChoice::Yes, None, None);
    p.open();
    assert!(p.ui.get_game_hint_visible());
    recording_changed(&p.ui, Some(GameKey { source: Source::Steam, id: "620".into() }));
    assert!(!p.ui.get_game_hint_visible());
    let _ = std::fs::remove_dir_all(&rig.dir);
}

fn running(v: &[(&str, &[u32])]) -> Vec<(String, Vec<u32>)> {
    v.iter().map(|(k, p)| (k.to_string(), p.to_vec())).collect()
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
fn rec_in_game_mode_starts_game_recording() {
    let (p, _rig, _fake, _out) = live_page("recgame");
    p.ctx.set_game_hooks(window_hooks(Some(5), false));
    p.ui.set_record_mode(4);
    p.ui.set_clicks(true);
    super::super::record::start_from(&p.ui, &p.ctx, super::super::record::Origin::User, None, None, None).unwrap();
    super::super::record::fake::pump_until(|| p.ui.get_recording());
    assert_eq!(p.ctx.origin(), Some(super::super::record::Origin::Game));
    assert_eq!(p.ctx.game().map(|g| (g.key, g.pids)), Some(("steam:1".into(), vec![(7, 1)])));
    let s = p.counts.last_settings().expect("settings of the start");
    assert!(!s.clicks && !s.text_overlay && !s.webcam, "game recordings get no overlays");
}

#[test]
fn rec_in_game_mode_with_no_game_shows_hint() {
    let (p, _rig, fake, _out) = live_page("recnogame");
    fake.set(&[]);
    tick(&p.ui);
    p.settle();
    p.ui.set_page(0);
    p.ui.set_record_mode(4);
    super::super::record::start_from(&p.ui, &p.ctx, super::super::record::Origin::User, None, None, None).unwrap();
    super::super::record::fake::pump_until(|| p.ui.get_page() == PAGE);
    assert_eq!(p.ui.get_status().to_string(), GAME_HINT);
    assert!(!p.ui.get_recording());
}

#[test]
fn no_detection_poll_added() {
    let (p, _rig, fake, clock) = run_page("nopoll");
    p.open();
    fake.set(&[(7, "a.exe")]);
    p.ui.set_page(0);
    p.ui.set_record_mode(4);
    super::super::visible::set_minimized(&p.ui, true);
    changes();
    p.settle();
    let n = fake.snapshots.load(Ordering::SeqCst);
    for _ in 0..5 {
        *clock.lock().unwrap() += Duration::from_secs(1);
        tick(&p.ui);
        p.settle();
    }
    super::super::visible::set_minimized(&p.ui, false);
    assert_eq!(fake.snapshots.load(Ordering::SeqCst), n, "game mode alone never polls");
}

fn say_of(p: &Page) -> (String, String) {
    (p.ui.get_status().to_string(), p.ui.get_games_status().to_string())
}

#[test]
fn rec_in_game_mode_says_so_when_the_games_state_is_gone() {
    let (p, _rig, _fake, _out) = live_page("recnostate");
    STATE.with(|s| *s.borrow_mut() = None);
    record_running(&p.ui);
    assert_eq!(say_of(&p).0, REC_NOT_READY);
}

#[test]
fn rec_in_game_mode_says_so_when_the_games_state_is_borrowed() {
    let (p, _rig, _fake, _out) = live_page("recborrowed");
    let _held = p.h.st.borrow_mut();
    record_running(&p.ui);
    assert_eq!(say_of(&p).0, REC_NOT_READY);
}

#[test]
fn record_says_why_when_the_game_is_gone_or_a_start_is_in_flight() {
    let (p, _rig, _fake, _out) = live_page("recwhy");
    p.ui.invoke_games_record("steam:99".into());
    assert_eq!(say_of(&p).1, GAME_GONE, "not a running game");
    p.ui.set_games_status("".into());
    p.h.st.borrow().record_busy.store(true, Ordering::SeqCst);
    p.ui.invoke_games_record("steam:1".into());
    assert_eq!(say_of(&p).1, REC_BUSY);
    p.h.st.borrow().record_busy.store(false, Ordering::SeqCst);
}

#[test]
fn a_rec_snapshot_does_not_change_what_the_next_page_poll_reports() {
    let (p, _rig, fake, _clock) = run_page("recsnap");
    p.open();
    p.settle();
    assert!(live_keys(&p).is_empty());
    fake.set(&[(7, "a.exe")]);
    p.ctx.set_game_hooks(window_hooks(None, false));
    p.ui.set_page(0);
    p.ui.set_record_mode(4);
    super::super::record::start_from(&p.ui, &p.ctx, super::super::record::Origin::User, None, None, None).unwrap();
    super::super::record::fake::pump_until(|| p.ui.get_games_status().as_str() == NO_WINDOW);
    p.settle();
    assert!(p.h.st.borrow().running.is_empty(), "the REC snapshot is not the page's state");
    p.ui.set_page(PAGE);
    changes();
    tick(&p.ui);
    p.settle();
    assert_eq!(live_keys(&p), ["steam:1"], "the page still sees the game start");
}
