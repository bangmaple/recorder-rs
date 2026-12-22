//! The Games page against a temp library, a fixed scan and fake processes: nothing is launched or captured.

use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use gpui::{px, size, Modifiers, TestAppContext};
use recorder::app::games::GamesDeps;
use recorder::games::{
    net::{Fetch, NetError},
    run::{GameWin, Identity, ProcInfo, RunSources},
    Game, GameKey, Scan, Source,
};
use recorder::settings::{GameDbChoice, Settings};

use super::Ui;
use crate::{games, host, state::Page};

#[derive(Default)]
struct Procs {
    live: bool,
    looked: Arc<AtomicUsize>,
}

impl RunSources for Procs {
    fn processes(&self) -> Vec<ProcInfo> {
        self.looked.fetch_add(1, Ordering::SeqCst);
        self.live.then(|| ProcInfo { pid: 999, exe: "g.exe".into() }).into_iter().collect()
    }
    fn identity(&self, pid: u32) -> Option<Identity> {
        (pid == 999).then(|| Identity { path: r"C:\Games\G1\g.exe".into(), created: 1 })
    }
    fn windows(&self) -> Vec<GameWin> {
        let win = GameWin { pid: 999, hwnd: 5, w: 800, h: 600, cloaked: false, minimized: false, tool: false, overlay: false };
        self.live.then_some(win).into_iter().collect()
    }
}

struct NoNet;
impl Fetch for NoNet {
    fn get(&self, _: &str, _: &[&str], _: u64, _: &Path, _: &AtomicBool) -> Result<(), NetError> {
        panic!("a test reached the network");
    }
}

struct Rig {
    scans: Arc<AtomicUsize>,
    launched: Arc<Mutex<Vec<String>>>,
    looked: Arc<AtomicUsize>,
}

fn library(n: u32) -> Vec<Game> {
    (1..=n)
        .map(|id| Game {
            key: GameKey { source: Source::Steam, id: id.to_string() },
            title: format!("Game {id:03}"),
            install_dir: PathBuf::from(format!(r"C:\Games\G{id}")),
            exe_names: vec!["g.exe".into()],
            last_played: 0,
            epic: None,
            art_poster: None,
            art_hero: None,
        })
        .collect()
}

/// Games deps that find nothing and touch nothing outside `dir`; every test window starts with these.
pub(super) fn inert(dir: &Path) -> GamesDeps {
    GamesDeps {
        library_path: dir.join("library.json"),
        art_dir: dir.join("art"),
        steam_root: Arc::new(|| None),
        scan: Arc::new(|| Scan { games: vec![], steam_unread: false, steam_libs_unread: vec![], epic_unread: false }),
        shell: Arc::new(|_| Err("no launch in tests".into())),
        background: false,
        run: Arc::new(Procs::default()),
        exe_index: Arc::new(|g| g.exe_names.clone()),
        clock: Arc::new(Instant::now),
        fetch: Arc::new(NoNet),
        unix_now: Arc::new(|| 1_800_000_000),
        settings_path: dir.join("settings.json"),
    }
}

/// The window on the Games page, with `n` games behind fake workers.
fn open<'a>(cx: &'a mut TestAppContext, tag: &str, n: u32, live: bool, choice: GameDbChoice) -> (Ui<'a>, Rig) {
    let mut ui = Ui::new(cx, tag, Settings::default());
    let dir = ui.fx.path.with_file_name("games");
    let _ = std::fs::create_dir_all(&dir);
    let rig = Rig { scans: Default::default(), launched: Default::default(), looked: Default::default() };
    let (scans, launched, games_found) = (rig.scans.clone(), rig.launched.clone(), library(n));
    let deps = GamesDeps {
        scan: Arc::new(move || {
            scans.fetch_add(1, Ordering::SeqCst);
            Scan { games: games_found.clone(), steam_unread: false, steam_libs_unread: vec![], epic_unread: false }
        }),
        shell: Arc::new(move |uri| {
            launched.lock().unwrap().push(uri.to_string());
            Ok(())
        }),
        run: Arc::new(Procs { live, looked: rig.looked.clone() }),
        ..inert(&dir)
    };
    let state = ui.fx.state.clone();
    ui.cx.update(|_, cx| {
        state.update(cx, |s, _| {
            s.games.deps = Some(deps);
            s.store.game_db.choice = choice;
        });
        host::start_loops(state.clone(), cx);
        games::start(&state, cx);
    });
    ui.set(|s, cx| {
        s.page = Page::Games;
        cx.notify();
    });
    settle(&mut ui);
    (ui, rig)
}

/// Runs the page until the workers have answered and the debounce timers have fired.
fn settle(ui: &mut Ui) {
    let mut quiet = 0;
    for _ in 0..1000 {
        std::thread::sleep(Duration::from_millis(3));
        ui.cx.executor().advance_clock(Duration::from_millis(40));
        ui.cx.run_until_parked();
        let idle = ui.get(|s| {
            s.games.core.as_ref().is_some_and(|g| {
                g.lib_pending.load(Ordering::SeqCst) == 0 && g.job_pending.load(Ordering::SeqCst) == 0 && !g.loading
            })
        });
        quiet = if idle { quiet + 1 } else { 0 };
        if quiet == 8 {
            return;
        }
    }
    panic!("the games workers never finished");
}

fn wait(ui: &mut Ui, what: &str, done: fn(&crate::state::AppState) -> bool) {
    for _ in 0..600 {
        if ui.get(done) {
            return;
        }
        settle(ui);
    }
    panic!("never: {what}: {}", ui.get(|s| s.status.to_string()));
}

fn focus(ui: &mut Ui) -> i32 {
    ui.get(|s| s.games.core.as_ref().unwrap().focus)
}

fn cols(ui: &mut Ui) -> usize {
    ui.get(|s| s.games.core.as_ref().unwrap().chunk)
}

#[gpui::test]
fn scans_once_on_first_visit(cx: &mut TestAppContext) {
    let (mut ui, rig) = open(cx, "games-scan", 3, false, GameDbChoice::Never);
    ui.at("game-tile-2");
    ui.at("game-hero");
    ui.set(|s, cx| {
        s.page = Page::Home;
        cx.notify();
    });
    ui.set(|s, cx| {
        s.page = Page::Games;
        cx.notify();
    });
    settle(&mut ui);
    assert_eq!(rig.scans.load(Ordering::SeqCst), 1);
}

#[gpui::test]
fn only_visible_rows_are_built_and_cols_follow_the_width(cx: &mut TestAppContext) {
    let (mut ui, _rig) = open(cx, "games-rows", 600, false, GameDbChoice::Never);
    ui.at("game-tile-0");
    assert!(ui.cx.debug_bounds("game-tile-599").is_none());
    let narrow = cols(&mut ui);
    ui.cx.simulate_resize(size(px(1280.), px(720.)));
    settle(&mut ui);
    let wide = cols(&mut ui);
    assert!(narrow > 1 && wide > narrow, "{narrow} {wide}");
    let (first, last) = (ui.at("game-tile-0"), ui.at("game-tile-1"));
    assert_eq!(f32::from(first.size.width), 120.);
    assert_eq!(f32::from(last.origin.x - first.origin.x), 132.);
}

#[gpui::test]
fn arrows_move_the_focus_and_reveal_it(cx: &mut TestAppContext) {
    let (mut ui, _rig) = open(cx, "games-arrows", 600, false, GameDbChoice::Never);
    ui.click("game-tile-0");
    ui.press("right");
    assert_eq!(focus(&mut ui), 1);
    let per_row = cols(&mut ui) as i32;
    ui.press("down");
    assert_eq!(focus(&mut ui), 1 + per_row);
    ui.press("end");
    settle(&mut ui);
    assert_eq!(focus(&mut ui), 599);
    ui.at("game-tile-599");
    ui.press("home");
    settle(&mut ui);
    assert_eq!(focus(&mut ui), 0);
    ui.at("game-tile-0");
}

#[gpui::test]
fn slash_and_escape_drive_the_search(cx: &mut TestAppContext) {
    let (mut ui, _rig) = open(cx, "games-search", 12, false, GameDbChoice::Never);
    ui.click("game-tile-0");
    ui.press("/");
    ui.cx.simulate_input("012");
    settle(&mut ui);
    assert_eq!(ui.get(|s| s.games.core.as_ref().unwrap().shown.len()), 1);
    ui.press("escape");
    settle(&mut ui);
    assert_eq!(ui.get(|s| s.games.core.as_ref().unwrap().shown.len()), 12);
}

#[gpui::test]
fn enter_launches_once_within_two_seconds(cx: &mut TestAppContext) {
    let (mut ui, rig) = open(cx, "games-enter", 3, false, GameDbChoice::Never);
    ui.click("game-tile-1");
    ui.press("enter");
    ui.press("enter");
    settle(&mut ui);
    assert_eq!(*rig.launched.lock().unwrap(), ["steam://rungameid/2"]);
}

#[gpui::test]
fn record_button_becomes_stop(cx: &mut TestAppContext) {
    let (mut ui, _rig) = open(cx, "games-record", 1, true, GameDbChoice::Never);
    // the next poll finds the process
    ui.cx.executor().advance_clock(recorder::games::run::POLL);
    settle(&mut ui);
    assert!(ui.get(|s| s.games.core.as_ref().unwrap().hero.as_ref().unwrap().live), "the running game is live");
    ui.get(|s| {
        let mut hooks = s.rec.hooks();
        hooks.window_finder =
            Arc::new(|_| Some(GameWin { pid: 999, hwnd: 5, w: 800, h: 600, cloaked: false, minimized: false, tool: false, overlay: false }));
        hooks.alive = Arc::new(|_| true);
        hooks.window_facts = Arc::new(|_| Some((800, 600, 60)));
        hooks.fullscreen = Arc::new(|_| false);
        hooks.gfxcapture = Arc::new(|| true);
        s.rec.set_game_hooks(hooks);
    });
    ui.click("game-record");
    wait(&mut ui, "recording", |s| s.recording && !s.busy);
    assert!(ui.get(|s| s.games.core.as_ref().unwrap().hero.as_ref().unwrap().recording));
    ui.click("game-record");
    wait(&mut ui, "stopped", |s| !s.recording && !s.busy);
}

#[gpui::test]
fn timers_stop_when_the_page_is_left(cx: &mut TestAppContext) {
    let (mut ui, rig) = open(cx, "games-timers", 1, true, GameDbChoice::Never);
    ui.set(|s, cx| {
        s.page = Page::Home;
        cx.notify();
    });
    let looked = rig.looked.load(Ordering::SeqCst);
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(3));
        ui.cx.executor().advance_clock(Duration::from_secs(5));
        ui.cx.run_until_parked();
    }
    assert_eq!(rig.looked.load(Ordering::SeqCst), looked);
}

#[gpui::test]
fn sync_dialog_ignores_enter_until_armed_then_means_not_now(cx: &mut TestAppContext) {
    let (mut ui, _rig) = open(cx, "games-sync", 3, false, GameDbChoice::Ask);
    let asking = |ui: &mut Ui| ui.get(|s| s.games.core.as_ref().unwrap().sync_dialog.is_some());
    assert!(asking(&mut ui));
    ui.cx.simulate_resize(gpui::size(gpui::px(640.), gpui::px(480.)));
    ui.cx.run_until_parked();
    super::sweep::inside(&mut ui, 640., 480., &["sync-dialog", "sync-never", "sync-later", "sync-now"]);
    // a fresh dialog, so the arming time starts now
    ui.click("sync-later");
    ui.set(|s, cx| s.games(cx, |g, env| {
        env.db.choice = GameDbChoice::Ask;
        env.db.dismissed_until = None;
        g.db_change(env);
    }));
    ui.cx.run_until_parked();
    assert!(asking(&mut ui));
    ui.press("enter");
    ui.press("space");
    assert!(asking(&mut ui));
    ui.cx.executor().advance_clock(Duration::from_millis(600));
    ui.cx.run_until_parked();
    ui.press("enter");
    assert!(!asking(&mut ui));
    assert_eq!(ui.get(|s| s.store.game_db.choice), GameDbChoice::Ask);
}

#[gpui::test]
fn empty_library_offers_to_scan_again(cx: &mut TestAppContext) {
    let (mut ui, rig) = open(cx, "games-empty", 0, false, GameDbChoice::Never);
    assert!(ui.cx.debug_bounds("game-hero").is_none());
    let at = ui.at("games-scan-again").center();
    ui.cx.simulate_click(at, Modifiers::default());
    settle(&mut ui);
    assert_eq!(rig.scans.load(Ordering::SeqCst), 2);
}

#[gpui::test]
fn tab_stays_in_the_sync_dialog_over_a_meeting_prompt(cx: &mut TestAppContext) {
    let (mut ui, _rig) = open(cx, "games-sync-tab", 3, false, GameDbChoice::Ask);
    ui.set(|s, _| s.meetings.prompt = Some(recorder::meeting::MeetingApp::Teams));
    // armed, so there is more than one stop to move between
    ui.cx.executor().advance_clock(Duration::from_millis(600));
    ui.cx.run_until_parked();
    let before = ui.cx.update(|window, cx| window.focused(cx));
    ui.press("tab");
    assert!(ui.cx.update(|window, cx| window.focused(cx)) != before, "Tab was taken by the prompt");
}

#[gpui::test]
fn a_hidden_window_stops_the_game_poll(cx: &mut TestAppContext) {
    let (mut ui, rig) = open(cx, "games-hidden", 1, true, GameDbChoice::Never);
    let ticks = |ui: &mut Ui| {
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(3));
            ui.cx.executor().advance_clock(Duration::from_secs(5));
            ui.cx.run_until_parked();
        }
    };
    ui.cx.simulate_visibility_change(gpui::WindowVisibility::Hidden);
    ticks(&mut ui);
    let looked = rig.looked.load(Ordering::SeqCst);
    ticks(&mut ui);
    assert_eq!(rig.looked.load(Ordering::SeqCst), looked);
    ui.cx.simulate_visibility_change(gpui::WindowVisibility::Visible);
    ticks(&mut ui);
    assert!(rig.looked.load(Ordering::SeqCst) > looked, "polling comes back");
}
