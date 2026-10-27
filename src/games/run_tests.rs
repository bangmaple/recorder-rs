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
    fn image_path(&self, pid: u32) -> Option<String> {
        self.opened.set(self.opened.get() + 1);
        self.paths.borrow().get(&pid).cloned()
    }
    fn windows(&self) -> Vec<GameWin> {
        Vec::new()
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
fn unique_name_matches_without_opening_process() {
    let g = [game("1", r"C:\Games\A", &["a-win64-shipping.exe"])];
    let f = Fake::with(&[(10, "A-Win64-Shipping.exe"), (11, "other.exe")], &[]);
    let r = Detector::new().poll(&g, &f);
    assert_eq!(r, BTreeMap::from([(key("1"), vec![10])]));
    assert_eq!(f.opened.get(), 0);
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
    assert_eq!(Detector::new().poll(&one, &f).len(), 1, "case-insensitive, generic name of a single game still confirmed");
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
    let f = Fake::with(&[(5, "alauncher.exe")], &[]);
    let mut d = Detector::new();
    assert_eq!(d.poll(&g, &f), BTreeMap::from([(key("1"), vec![5])]));
    f.set(&[(9, "a-win64-shipping.exe")], &[]);
    assert_eq!(d.poll(&g, &f), BTreeMap::from([(key("1"), vec![9])]));
    f.set(&[], &[]);
    assert!(d.poll(&g, &f).is_empty());
}

fn win(pid: u32, hwnd: isize, w: i32, h: i32) -> GameWin {
    GameWin { pid, hwnd, w, h, cloaked: false, minimized: false }
}

#[test]
fn pick_window_largest_visible_uncloaked() {
    let w = [win(1, 30, 100, 100), win(1, 20, 800, 600), win(1, 10, 800, 600), win(2, 5, 4000, 4000), GameWin { cloaked: true, ..win(1, 7, 3000, 3000) }];
    assert_eq!(pick_window(&w, &[1]), Some(10), "largest area, lowest handle on a tie, other pids ignored");
    assert_eq!(pick_window(&w, &[1, 2]), Some(5));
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

#[test]
fn real_sources_see_this_process_and_close_their_handle() {
    let me = std::process::id();
    let procs = WinRunSources.processes();
    assert!(procs.iter().any(|p| p.pid == me), "own pid in the snapshot");
    let img = WinRunSources.image_path(me).expect("own image path");
    assert!(img.to_lowercase().ends_with(".exe"), "{img}");
    assert_eq!(WinRunSources.image_path(0xFFFF_FFF0), None);
    let _ = WinRunSources.windows();
}
