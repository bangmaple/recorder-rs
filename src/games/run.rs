//! Running-game detection. One process snapshot per poll, matched by exe name against the exe lists indexed per
//! game; every name match is opened (`PROCESS_QUERY_LIMITED_INFORMATION` only) once per pid to prove the image sits
//! in the game's install folder (a crash handler, a renamed copy or the same name elsewhere is no game). The same
//! handle gives the creation time, kept with the pid so a reused pid is never taken for the game. Everything
//! machine-specific sits behind `RunSources`, so tests need no real process.
use super::dataset::Dataset;
use super::sys::Sys;
use super::{exe_name_ok, safe_dir, Game, GameKey};
#[cfg(windows)]
use crate::meeting::win::exe_from_wide;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::Path;
use std::time::{Duration, Instant};

pub const POLL: Duration = Duration::from_secs(2);
/// After the user presses Play the poll keeps running this long even when the Games page is not shown.
pub const LAUNCH_WINDOW: Duration = Duration::from_secs(600);
const MAX_DEPTH: usize = 3;
const MAX_VISITED: usize = 2000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcInfo {
    pub pid: u32,
    pub exe: String,
}

/// What one open of a process tells: its image path and creation time (FILETIME ticks).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub path: String,
    pub created: u64,
}

/// A process id with its creation time: a pid alone can be reused by another process.
pub type Stamp = (u32, u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GameWin {
    pub pid: u32,
    pub hwnd: isize,
    pub w: i32,
    pub h: i32,
    pub cloaked: bool,
    pub minimized: bool,
    /// `WS_EX_TOOLWINDOW` (overlays, tool palettes).
    pub tool: bool,
    /// Layered window without a caption (an overlay drawn over the game, not the game).
    pub overlay: bool,
}

pub trait RunSources {
    fn processes(&self) -> Vec<ProcInfo>;
    /// Image path and creation time of a process from one limited-access open, None when it cannot be opened
    /// (protected process, gone).
    fn identity(&self, pid: u32) -> Option<Identity>;
    /// Visible, unowned top-level windows.
    fn windows(&self) -> Vec<GameWin>;
}

/// The exe names a game can run as: lowercase `*.exe` files up to three folders deep, at most 2000 entries looked
/// at, denied helpers removed. Nothing is indexed for a drive root, the Windows folder or a path that is not plain.
pub fn exe_index(sys: &dyn Sys, dir: &Path, ds: &Dataset) -> Vec<String> {
    let Some(dir) = safe_dir(&dir.to_string_lossy()) else { return Vec::new() };
    let lower = dir.to_string_lossy().to_lowercase();
    let in_windows = sys.env("SystemRoot").and_then(|r| safe_dir(&r)).is_some_and(|r| {
        let r = r.to_string_lossy().to_lowercase();
        lower == r || lower.starts_with(&format!("{}\\", r.trim_end_matches('\\')))
    });
    if lower.len() <= 3 || in_windows {
        return Vec::new();
    }
    let (mut out, mut visited) = (HashSet::new(), 0usize);
    let mut todo = VecDeque::from([(dir, 0usize)]);
    'walk: while let Some((d, depth)) = todo.pop_front() {
        for (name, is_dir) in sys.list(&d) {
            visited += 1;
            if visited > MAX_VISITED {
                break 'walk;
            }
            if is_dir {
                if depth < MAX_DEPTH {
                    todo.push_back((d.join(&name), depth + 1));
                }
            } else if exe_name_ok(&name) && !ds.exe_denied(&name) {
                out.insert(name.to_lowercase());
            }
        }
    }
    let mut v: Vec<String> = out.into_iter().collect();
    v.sort();
    v
}

#[derive(Default, Clone)]
pub struct Detector {
    /// pid -> game it was confirmed to belong to, with its creation time (None: confirmed not to). Forgotten when the
    /// pid leaves the snapshot.
    verdict: HashMap<u32, Option<(GameKey, u64)>>,
}

impl Detector {
    pub fn new() -> Detector {
        Detector::default()
    }

    pub fn poll(&mut self, games: &[Game], src: &dyn RunSources) -> BTreeMap<GameKey, Vec<u32>> {
        let mut by_exe: HashMap<&str, Vec<&Game>> = HashMap::new();
        for g in games {
            for n in &g.exe_names {
                by_exe.entry(n.as_str()).or_default().push(g);
            }
        }
        let procs = src.processes();
        let alive: HashSet<u32> = procs.iter().map(|p| p.pid).collect();
        self.verdict.retain(|pid, _| alive.contains(pid));
        let mut found: BTreeMap<GameKey, Vec<u32>> = BTreeMap::new();
        for p in procs {
            let exe = p.exe.to_lowercase();
            let Some(cands) = by_exe.get(exe.as_str()) else { continue };
            if let Some(k) = self.confirm(p.pid, cands, src) {
                found.entry(k).or_default().push(p.pid);
            }
        }
        found
    }

    /// The candidate whose install folder holds the process image (the deepest one when folders nest). A process
    /// that cannot be opened is no match: a name alone proves nothing.
    fn confirm(&mut self, pid: u32, cands: &[&Game], src: &dyn RunSources) -> Option<GameKey> {
        self.verdict
            .entry(pid)
            .or_insert_with(|| {
                let id = src.identity(pid)?;
                let img = id.path.to_lowercase().replace('/', "\\");
                cands
                    .iter()
                    .filter(|g| img.starts_with(&format!("{}\\", g.install_dir.to_string_lossy().to_lowercase().trim_end_matches('\\'))))
                    .max_by_key(|g| g.install_dir.as_os_str().len())
                    .map(|g| (g.key.clone(), id.created))
            })
            .as_ref()
            .map(|(k, _)| k.clone())
    }

    /// The creation times recorded when these pids were matched (a pid never matched is left out).
    pub fn stamps(&self, pids: &[u32]) -> Vec<Stamp> {
        pids.iter().filter_map(|p| self.verdict.get(p)?.as_ref().map(|(_, c)| (*p, *c))).collect()
    }
}

/// The window to capture: the largest visible, uncloaked, non-minimised, non-tool, non-overlay one of the game's pids;
/// the lowest handle on a tie.
pub fn pick_window(wins: &[GameWin], pids: &[u32]) -> Option<GameWin> {
    wins.iter()
        .filter(|w| pids.contains(&w.pid) && !w.cloaked && !w.minimized && !w.tool && !w.overlay && w.w > 0 && w.h > 0)
        .max_by(|a, b| (a.w as i64 * a.h as i64).cmp(&(b.w as i64 * b.h as i64)).then(b.hwnd.cmp(&a.hwnd)))
        .copied()
}

/// Whether the process still runs as the same process: in the snapshot and with the creation time it was matched at.
pub fn stamp_alive(src: &dyn RunSources, procs: &[ProcInfo], s: Stamp) -> bool {
    procs.iter().any(|p| p.pid == s.0) && src.identity(s.0).is_some_and(|i| i.created == s.1)
}

/// Whether any of these processes still runs as itself (one snapshot). Worker thread only.
pub fn any_alive(src: &dyn RunSources, stamps: &[Stamp]) -> bool {
    let procs = src.processes();
    stamps.iter().any(|s| stamp_alive(src, &procs, *s))
}

/// The window to capture among the processes that still run as themselves (one snapshot, one window enumeration).
/// Worker thread only.
pub fn live_window(src: &dyn RunSources, stamps: &[Stamp]) -> Option<GameWin> {
    let procs = src.processes();
    let pids: Vec<u32> = stamps.iter().filter(|s| stamp_alive(src, &procs, **s)).map(|s| s.0).collect();
    if pids.is_empty() {
        return None;
    }
    pick_window(&src.windows(), &pids)
}

/// Poll while the Games page is shown in a window that is not minimised, or for `LAUNCH_WINDOW` after Play; never
/// while a game is being recorded (the recording itself notices when the game goes: no extra load on the game).
pub fn should_poll(page_visible: bool, minimized: bool, last_launch: Option<Instant>, now: Instant, recording: bool) -> bool {
    // a clock that went backwards counts as a fresh launch
    let recent = last_launch.is_some_and(|t| now.checked_duration_since(t).is_none_or(|d| d < LAUNCH_WINDOW));
    !recording && ((page_visible && !minimized) || recent)
}

pub struct WinRunSources;

#[cfg(windows)]
impl RunSources for WinRunSources {
    fn processes(&self) -> Vec<ProcInfo> {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Diagnostics::ToolHelp::*;
        let mut out = Vec::new();
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
            let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut ok = Process32FirstW(snap, &mut e).is_ok();
            while ok {
                out.push(ProcInfo { pid: e.th32ProcessID, exe: exe_from_wide(&e.szExeFile) });
                ok = Process32NextW(snap, &mut e).is_ok();
            }
            let _ = CloseHandle(snap);
        }
        out
    }

    fn identity(&self, pid: u32) -> Option<Identity> {
        use windows::core::PWSTR;
        use windows::Win32::Foundation::{CloseHandle, FILETIME};
        use windows::Win32::System::Threading::{GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = [0u16; 1024];
            let mut n = buf.len() as u32;
            let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n);
            let (mut c, mut x, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
            let t = GetProcessTimes(h, &mut c, &mut x, &mut k, &mut u);
            let _ = CloseHandle(h);
            r.ok()?;
            t.ok()?;
            let created = (u64::from(c.dwHighDateTime) << 32) | u64::from(c.dwLowDateTime);
            Some(Identity { path: String::from_utf16_lossy(&buf[..n as usize]), created })
        }
    }

    fn windows(&self) -> Vec<GameWin> {
        use windows::core::BOOL;
        use windows::Win32::Foundation::{HWND, LPARAM, RECT};
        use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
        use windows::Win32::UI::WindowsAndMessaging::*;
        unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
            let out = &mut *(l.0 as *mut Vec<GameWin>);
            let owned = GetWindow(h, GW_OWNER).map(|o| !o.is_invalid()).unwrap_or(false);
            if !IsWindowVisible(h).as_bool() || owned {
                return BOOL(1);
            }
            let (mut pid, mut r, mut cloaked) = (0u32, RECT::default(), 0u32);
            GetWindowThreadProcessId(h, Some(&mut pid));
            if GetWindowRect(h, &mut r).is_err() {
                return BOOL(1);
            }
            let cl = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4).is_ok() && cloaked != 0;
            let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
            let style = GetWindowLongW(h, GWL_STYLE) as u32;
            out.push(GameWin {
                pid,
                hwnd: h.0 as isize,
                w: r.right - r.left,
                h: r.bottom - r.top,
                cloaked: cl,
                minimized: IsIconic(h).as_bool(),
                tool: ex & WS_EX_TOOLWINDOW.0 != 0,
                overlay: ex & WS_EX_LAYERED.0 != 0 && style & WS_CAPTION.0 != WS_CAPTION.0,
            });
            BOOL(1)
        }
        let mut out: Vec<GameWin> = Vec::new();
        unsafe {
            let _ = EnumWindows(Some(each), LPARAM(&mut out as *mut Vec<GameWin> as isize));
        }
        out
    }
}

/// No process or window enumeration off Windows: nothing is ever detected as running.
#[cfg(not(windows))]
impl RunSources for WinRunSources {
    fn processes(&self) -> Vec<ProcInfo> {
        Vec::new()
    }

    fn identity(&self, _pid: u32) -> Option<Identity> {
        None
    }

    fn windows(&self) -> Vec<GameWin> {
        Vec::new()
    }
}

#[cfg(test)]
#[path = "run_tests.rs"]
mod tests;
