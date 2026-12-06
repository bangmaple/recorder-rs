use super::super::sys::FakeSys;
use super::super::{dataset::baseline, Source};
use super::*;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;

fn game(id: &str, dir: &str, exes: &[&str]) -> Game {
    Game {
        key: GameKey { source: Source::Steam, id: id.into() },
        title: id.into(),
        install_dir: PathBuf::from(dir),
        exe_names: exes.iter().map(|s| s.to_string()).collect(),
        last_played: 0,
        epic: None,
        art_poster: None,
        art_hero: None,
    }
}

fn key(id: &str) -> GameKey {
    GameKey { source: Source::Steam, id: id.into() }
}

#[derive(Default)]
struct Fake {
    procs: RefCell<Vec<ProcInfo>>,
    paths: RefCell<HashMap<u32, String>>,
    opened: Cell<u32>,
    /// creation time per pid (1 when not set)
    created: RefCell<HashMap<u32, u64>>,
    wins: RefCell<Vec<GameWin>>,
}

impl Fake {
    fn with(procs: &[(u32, &str)], paths: &[(u32, &str)]) -> Fake {
        let f = Fake::default();
        f.set(procs, paths);
        f
    }
    fn set(&self, procs: &[(u32, &str)], paths: &[(u32, &str)]) {
        *self.procs.borrow_mut() = procs.iter().map(|(p, e)| ProcInfo { pid: *p, exe: e.to_string() }).collect();
        *self.paths.borrow_mut() = paths.iter().map(|(p, s)| (*p, s.to_string())).collect();
    }
}

impl RunSources for Fake {
    fn processes(&self) -> Vec<ProcInfo> {
        self.procs.borrow().clone()
    }
    fn identity(&self, pid: u32) -> Option<Identity> {
        self.opened.set(self.opened.get() + 1);
        let path = self.paths.borrow().get(&pid).cloned()?;
        Some(Identity { path, created: self.created.borrow().get(&pid).copied().unwrap_or(1) })
    }
    fn windows(&self) -> Vec<GameWin> {
        self.wins.borrow().clone()
    }
}

#[test]
fn exe_index_lists_exes_skips_denied_and_caps() {
    let s = FakeSys::new()
        .file(r"C:\G\Game.exe", b"")
        .file(r"C:\G\UnityCrashHandler64.exe", b"")
        .file(r"C:\G\unins000.exe", b"")
        .file(r"C:\G\readme.txt", b"")
        .file(r"C:\G\Bin\Win64\X-Win64-Shipping.exe", b"")
        .file(r"C:\G\a\b\c\ok3.exe", b"")
        .file(r"C:\G\a\b\c\d\too-deep.exe", b"");
    let ds = baseline();
    assert_eq!(exe_index(&s, Path::new(r"C:\G"), ds), ["game.exe", "ok3.exe", "x-win64-shipping.exe"]);
    let mut big = FakeSys::new();
    for i in 0..3000 {
        big = big.file(&format!(r"C:\Big\a{i:04}.exe"), b"");
    }
    let v = exe_index(&big, Path::new(r"C:\Big"), ds);
    assert_eq!(v.len(), 2000, "visits stop at 2000 entries");
    assert!(v.contains(&"a1999.exe".to_string()) && !v.contains(&"a2000.exe".to_string()));
}

#[test]
fn exe_index_refuses_drive_root_windows_folder_and_odd_paths() {
    let s = FakeSys::new().env("SystemRoot", r"C:\Windows").file(r"C:\x.exe", b"").file(r"C:\Windows\System32\cmd.exe", b"").file(r"C:\Windows\a.exe", b"");
    let ds = baseline();
    for p in [r"C:\", r"C:\Windows", r"c:\windows\system32", r"\\?\C:\G", r"relative", r"C:\G\..\Windows"] {
        assert!(exe_index(&s, Path::new(p), ds).is_empty(), "{p}");
    }
}

#[test]
fn every_name_match_is_confirmed_by_path_even_a_unique_name() {
    let g = [game("1", r"C:\Games\A", &["a-win64-shipping.exe"])];
    let f = Fake::with(&[(10, "A-Win64-Shipping.exe"), (11, "other.exe")], &[(10, r"C:\Games\A\Bin\A-Win64-Shipping.exe")]);
    let r = Detector::new().poll(&g, &f);
    assert_eq!(r, BTreeMap::from([(key("1"), vec![10])]));
    assert_eq!(f.opened.get(), 1, "only the name match is opened");
    f.set(&[(10, "a-win64-shipping.exe")], &[(10, r"D:\Other\a-win64-shipping.exe")]);
    assert!(Detector::new().poll(&g, &f).is_empty(), "same name in another folder");
    f.set(&[(10, "a-win64-shipping.exe")], &[]);
    assert!(Detector::new().poll(&g, &f).is_empty(), "unreadable path proves nothing");
}

#[test]
fn crash_handler_and_renamed_exe_never_mark_a_game_live() {
    // the denylist keeps the handler out of the index, the index keeps a renamed copy out of the match
    let s = FakeSys::new().file(r"C:\Games\A\Game.exe", b"").file(r"C:\Games\A\UnityCrashHandler64.exe", b"");
    assert_eq!(exe_index(&s, Path::new(r"C:\Games\A"), baseline()), ["game.exe"]);
    let g = [game("1", r"C:\Games\A", &["game.exe"])];
    let f = Fake::with(
        &[(10, "UnityCrashHandler64.exe"), (11, "renamed.exe"), (12, "game.exe")],
        &[(10, r"C:\Games\A\UnityCrashHandler64.exe"), (11, r"C:\Games\A\game.exe"), (12, r"E:\Tools\game.exe")],
    );
    assert!(Detector::new().poll(&g, &f).is_empty(), "handler, renamed copy and a game.exe elsewhere");
}

#[test]
fn matched_pids_keep_their_creation_time() {
    let g = [game("1", r"C:\Games\A", &["a.exe"])];
    let f = Fake::with(&[(10, "a.exe"), (11, "a.exe")], &[(10, r"C:\Games\A\a.exe"), (11, r"C:\Games\A\a.exe")]);
    f.created.borrow_mut().insert(10, 555);
    let mut d = Detector::new();
    d.poll(&g, &f);
    assert_eq!(d.stamps(&[10, 11, 99]), vec![(10, 555), (11, 1)], "an unmatched pid has no stamp");
}

#[test]
fn a_reused_pid_is_not_alive_and_gives_no_window() {
    let f = Fake::with(&[(10, "a.exe")], &[(10, r"C:\Games\A\a.exe")]);
    f.created.borrow_mut().insert(10, 555);
    let procs = f.processes();
    assert!(stamp_alive(&f, &procs, (10, 555)));
    assert!(!stamp_alive(&f, &procs, (10, 554)), "same pid, other creation time: a different process");
    assert!(!stamp_alive(&f, &procs, (11, 555)), "not in the snapshot");
    f.set(&[(10, "a.exe")], &[]);
    assert!(!stamp_alive(&f, &f.processes(), (10, 555)), "cannot be opened: gone");
    let f = Fake::with(&[(10, "a.exe")], &[(10, r"C:\Games\A\a.exe")]);
    f.created.borrow_mut().insert(10, 999);
    *f.wins.borrow_mut() = vec![win(10, 5, 800, 600)];
    assert_eq!(live_window(&f, &[(10, 555)]), None, "the pid now belongs to another process");
    assert_eq!(live_window(&f, &[(10, 999)]).map(|w| w.hwnd), Some(5));
    assert!(!any_alive(&f, &[(10, 555)]));
    assert!(any_alive(&f, &[(10, 555), (10, 999)]));
}

#[test]
fn generic_name_requires_path_under_install_dir() {
    let g = [game("1", r"C:\Games\A", &["game.exe"]), game("2", r"C:\Games\AB", &["game.exe"])];
    let f = Fake::with(&[(10, "game.exe")], &[(10, r"C:\Games\AB\bin\game.exe")]);
    assert_eq!(Detector::new().poll(&g, &f), BTreeMap::from([(key("2"), vec![10])]), "C:\\Games\\A is not a prefix of C:\\Games\\AB\\");
    f.set(&[(10, "game.exe")], &[(10, r"D:\Elsewhere\game.exe")]);
    assert!(Detector::new().poll(&g, &f).is_empty());
    f.set(&[(10, "game.exe")], &[]);
    assert!(Detector::new().poll(&g, &f).is_empty(), "protected process: no proof, no match");
    let one = [game("1", r"C:\Games\A", &["game.exe"])];
    f.set(&[(10, "game.exe")], &[(10, r"C:\Games\AB\game.exe")]);
    assert!(Detector::new().poll(&one, &f).is_empty(), "a sibling folder with the same prefix is not inside");
    f.set(&[(10, "GAME.EXE")], &[(10, r"c:\games\a\GAME.EXE")]);
    assert_eq!(Detector::new().poll(&one, &f).len(), 1, "case-insensitive");
}

#[test]
fn shared_name_is_confirmed_once_per_pid() {
    let g = [game("1", r"C:\Games\A", &["shared.exe"]), game("2", r"C:\Games\B", &["shared.exe"])];
    let f = Fake::with(&[(10, "shared.exe")], &[(10, r"C:\Games\A\shared.exe")]);
    let mut d = Detector::new();
    for _ in 0..3 {
        assert_eq!(d.poll(&g, &f), BTreeMap::from([(key("1"), vec![10])]));
    }
    assert_eq!(f.opened.get(), 1);
}

#[test]
fn pid_reuse_is_reconfirmed() {
    let g = [game("1", r"C:\Games\A", &["game.exe"]), game("2", r"C:\Games\B", &["game.exe"])];
    let f = Fake::with(&[(10, "game.exe")], &[(10, r"C:\Games\A\game.exe")]);
    let mut d = Detector::new();
    assert!(d.poll(&g, &f).contains_key(&key("1")));
    f.set(&[], &[]);
    assert!(d.poll(&g, &f).is_empty());
    f.set(&[(10, "game.exe")], &[(10, r"C:\Games\B\game.exe")]);
    assert_eq!(d.poll(&g, &f), BTreeMap::from([(key("2"), vec![10])]));
    assert_eq!(f.opened.get(), 2);
}

#[test]
fn launcher_bootstrap_then_game() {
    let g = [game("1", r"C:\Games\A", &["alauncher.exe", "a-win64-shipping.exe"])];
    let f = Fake::with(&[(5, "alauncher.exe")], &[(5, r"C:\Games\A\alauncher.exe")]);
    let mut d = Detector::new();
    assert_eq!(d.poll(&g, &f), BTreeMap::from([(key("1"), vec![5])]));
    f.set(&[(9, "a-win64-shipping.exe")], &[(9, r"C:\Games\A\Bin\a-win64-shipping.exe")]);
    assert_eq!(d.poll(&g, &f), BTreeMap::from([(key("1"), vec![9])]));
    f.set(&[], &[]);
    assert!(d.poll(&g, &f).is_empty());
}

fn win(pid: u32, hwnd: isize, w: i32, h: i32) -> GameWin {
    GameWin { pid, hwnd, w, h, cloaked: false, minimized: false, tool: false, overlay: false }
}

#[test]
fn pick_window_largest_visible_uncloaked() {
    let w = [win(1, 30, 100, 100), win(1, 20, 800, 600), win(1, 10, 800, 600), win(2, 5, 4000, 4000), GameWin { cloaked: true, ..win(1, 7, 3000, 3000) }];
    assert_eq!(pick_window(&w, &[1]).map(|w| w.hwnd), Some(10), "largest area, lowest handle on a tie, other pids ignored");
    assert_eq!(pick_window(&w, &[1, 2]).map(|w| (w.hwnd, w.pid)), Some((5, 2)));
}

#[test]
fn pick_window_skips_tool_windows_and_layered_overlays() {
    let w = [GameWin { tool: true, ..win(1, 1, 3000, 3000) }, GameWin { overlay: true, ..win(1, 2, 2000, 2000) }, win(1, 3, 800, 600)];
    assert_eq!(pick_window(&w, &[1]).map(|w| w.hwnd), Some(3), "bigger, but overlay and tool window are not the game");
    assert_eq!(pick_window(&w[..2], &[1]), None);
}

#[test]
fn pick_window_none_when_all_minimised_or_cloaked() {
    let w = [GameWin { minimized: true, ..win(1, 1, 800, 600) }, GameWin { cloaked: true, ..win(1, 2, 800, 600) }];
    assert_eq!(pick_window(&w, &[1]), None);
    assert_eq!(pick_window(&[], &[1]), None);
}

#[test]
fn should_poll_table() {
    let now = Instant::now() + Duration::from_secs(3600);
    let ago = |s: u64| Some(now - Duration::from_secs(s));
    assert!(should_poll(true, false, None, now, false));
    assert!(!should_poll(false, false, None, now, false));
    assert!(!should_poll(true, true, None, now, false), "minimised window, no launch");
    assert!(should_poll(true, true, ago(60), now, false), "minimised but a launch is recent");
    assert!(should_poll(false, false, ago(540), now, false), "9 min");
    assert!(!should_poll(false, false, ago(660), now, false), "11 min");
    assert!(should_poll(false, false, Some(now + Duration::from_secs(5)), now, false), "clock went backwards");
    // a recording stops the poll whatever else wants it
    assert!(!should_poll(true, false, None, now, true), "recording, page shown");
    assert!(!should_poll(false, false, ago(60), now, true), "recording, recent launch");
}

#[cfg(windows)]
#[test]
fn real_sources_see_this_process_and_close_their_handle() {
    let me = std::process::id();
    let procs = WinRunSources.processes();
    assert!(procs.iter().any(|p| p.pid == me), "own pid in the snapshot");
    let id = WinRunSources.identity(me).expect("own identity");
    assert!(id.path.to_lowercase().ends_with(".exe") && id.created > 0, "{id:?}");
    assert_eq!(WinRunSources.identity(me), Some(id), "creation time is stable");
    assert_eq!(WinRunSources.identity(0xFFFF_FFF0), None);
    let _ = WinRunSources.windows();
}

#[cfg(not(windows))]
#[test]
fn real_sources_are_empty_off_windows() {
    assert!(WinRunSources.processes().is_empty());
    assert_eq!(WinRunSources.identity(std::process::id()), None);
    assert!(WinRunSources.windows().is_empty());
}
