//! Game recording helpers: file names from untrusted titles, the 1080p cap, the capture-end rule and the window and
//! fullscreen facts. The Win32 parts are the only machine-specific code; everything else is pure.
use crate::meeting::win::Rect;
use std::time::SystemTime;

pub const FULLSCREEN_WARNING: &str = "This game runs in exclusive fullscreen. If the recording freezes, switch the game to Borderless or Windowed."; // tr
/// A title is never longer than this once it reaches a file name or an agent reply.
const MAX_TITLE: usize = 60;
const RESERVED: &[&str] = &["CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9"];

/// Zero-width, bidi-control and other format characters (they hide or reorder text).
fn invisible(c: char) -> bool {
    c.is_control() || matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206f}' | '\u{feff}')
}

/// A library title that is safe to show an agent: no control or invisible characters, at most 60 characters.
pub fn clean_title(title: &str) -> String {
    title.chars().filter(|c| !invisible(*c)).collect::<String>().trim().chars().take(MAX_TITLE).collect()
}

/// A library title as a file name stem (the title comes from a manifest on disk: untrusted).
pub fn file_title(title: &str) -> String {
    let kept: String = title.chars().filter(|c| !invisible(*c) && !"<>:\"/\\|?*".contains(*c)).collect();
    let t: String = kept.trim().chars().take(MAX_TITLE).collect();
    let t = t.trim_end_matches(['.', ' ']).to_string();
    if t.is_empty() {
        return "Game".into(); // a file name, never translated
    }
    let stem = t.split('.').next().unwrap_or("").trim_end().to_uppercase();
    if RESERVED.contains(&stem.as_str()) {
        format!("Game {t}")
    } else {
        t
    }
}

/// `"<title> - 2026-10-27 20-14-03.mp4"`; part 2 and later add `" (<part>)"` before the extension.
pub fn game_file_name(title: &str, t: SystemTime, part: u32) -> String {
    let when = chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H-%M-%S");
    let n = if part >= 2 { format!(" ({part})") } else { String::new() };
    format!("{} - {when}{n}.mp4", file_title(title))
}

/// None when the window already fits 1920x1080; else the size that fits inside it, aspect kept, both sides even.
pub fn cap_size(w: u32, h: u32) -> Option<(u32, u32)> {
    if w <= 1920 && h <= 1080 {
        return None;
    }
    let (w, h) = (u64::from(w.max(1)), u64::from(h.max(1)));
    let (nw, nh) = if w * 1080 >= h * 1920 { (1920, h * 1920 / w) } else { (w * 1080 / h, 1080) };
    let even = |v: u64| (v & !1).max(2) as u32;
    Some((even(nw), even(nh)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// The game lives on in another window: record it in a new file.
    Continue(isize),
    Finish,
}

pub fn on_capture_ended(game_pids_alive: bool, new_window: Option<isize>) -> Ended {
    match (game_pids_alive, new_window) {
        (true, Some(h)) => Ended::Continue(h),
        _ => Ended::Finish,
    }
}

/// `quns == 3` is `QUNS_RUNNING_D3D_FULL_SCREEN`.
pub fn exclusive_fullscreen(quns: i32, fg_pid: Option<u32>, game_pids: &[u32], fg_rect: Rect, mon_rect: Rect) -> bool {
    quns == 3 && fg_pid.is_some_and(|p| game_pids.contains(&p)) && fg_rect == mon_rect
}

/// Client size of the window and the DXGI output index of its monitor (searched on every adapter; ddagrab only
/// addresses the output index, so this is exact on one adapter and unverified on several), 0 when none matches.
#[cfg(windows)]
pub fn window_facts(hwnd: isize) -> Option<(i32, i32, u32)> {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
    use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, IsWindow};
    let h = HWND(hwnd as *mut _);
    unsafe {
        if !IsWindow(Some(h)).as_bool() {
            return None;
        }
        let mut r = RECT::default();
        GetClientRect(h, &mut r).ok()?;
        let mon = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
        let mut idx = 0;
        if let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() {
            // the monitor may hang off any adapter (a laptop's iGPU and dGPU): the first output that is it wins
            let mut ai = 0;
            'adapters: while let Ok(a) = f.EnumAdapters1(ai) {
                let mut o = 0;
                while let Ok(out) = a.EnumOutputs(o) {
                    if out.GetDesc().is_ok_and(|d| d.Monitor == mon) {
                        idx = o;
                        break 'adapters;
                    }
                    o += 1;
                }
                ai += 1;
            }
        }
        Some((r.right - r.left, r.bottom - r.top, idx))
    }
}
#[cfg(not(windows))]
pub fn window_facts(_hwnd: isize) -> Option<(i32, i32, u32)> {
    None
}

/// Process id of the foreground window, None when there is none.
#[cfg(windows)]
pub fn foreground_pid() -> Option<u32> {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        (pid != 0).then_some(pid)
    }
}
#[cfg(not(windows))]
pub fn foreground_pid() -> Option<u32> {
    None
}

/// True when one of `game_pids` owns the foreground window and it covers its whole monitor while Windows reports a
/// D3D fullscreen app (exclusive fullscreen: window capture may freeze).
#[cfg(windows)]
pub fn fullscreen_now(game_pids: &[u32]) -> bool {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    use windows::Win32::UI::Shell::SHQueryUserNotificationState;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId};
    unsafe {
        let Ok(quns) = SHQueryUserNotificationState() else { return false };
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        let mut wr = RECT::default();
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetWindowRect(fg, &mut wr).is_err() || !GetMonitorInfoW(MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() {
            return false;
        }
        let rect = |r: RECT| Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
        exclusive_fullscreen(quns.0, Some(pid), game_pids, rect(wr), rect(mi.rcMonitor))
    }
}
#[cfg(not(windows))]
pub fn fullscreen_now(_game_pids: &[u32]) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn file_title_sanitises_reserved_and_caps() {
        assert_eq!(file_title("Portal 2: <Beta>?"), "Portal 2 Beta");
        assert_eq!(file_title("CON"), "Game CON");
        assert_eq!(file_title("con"), "Game con");
        assert_eq!(file_title("nul.txt"), "Game nul.txt");
        assert_eq!(file_title("COM9"), "Game COM9");
        assert_eq!(file_title("Console"), "Console");
        assert_eq!(file_title(&"x".repeat(80)), "x".repeat(60));
        assert_eq!(file_title("..."), "Game");
        assert_eq!(file_title(""), "Game");
        assert_eq!(file_title("Evil\u{202e}gpj.exe"), "Evilgpj.exe");
        assert_eq!(file_title("A\u{200b}B\r\nC"), "ABC");
        assert_eq!(file_title("Name. "), "Name");
        assert_eq!(file_title("日本語のゲーム"), "日本語のゲーム");
        let long: String = "é".repeat(80);
        assert_eq!(file_title(&long).chars().count(), 60);
    }

    #[test]
    fn clean_title_drops_invisible_and_caps() {
        assert_eq!(clean_title(" A\u{202e}B\u{0}C "), "ABC");
        assert_eq!(clean_title(&"y".repeat(99)).len(), 60);
    }

    #[test]
    fn game_file_name_format_and_parts() {
        let t: SystemTime = chrono::Local.with_ymd_and_hms(2026, 10, 27, 20, 14, 3).unwrap().into();
        assert_eq!(game_file_name("Portal 2", t, 1), "Portal 2 - 2026-10-27 20-14-03.mp4");
        assert_eq!(game_file_name("Portal 2", t, 2), "Portal 2 - 2026-10-27 20-14-03 (2).mp4");
    }

    #[test]
    fn cap_size_table() {
        assert_eq!(cap_size(1920, 1080), None);
        assert_eq!(cap_size(1280, 720), None);
        assert_eq!(cap_size(3840, 2160), Some((1920, 1080)));
        assert_eq!(cap_size(2560, 1080), Some((1920, 810)));
        assert_eq!(cap_size(1081, 1081), Some((1080, 1080)));
        let (w, h) = cap_size(3841, 2161).unwrap();
        assert!(w % 2 == 0 && h % 2 == 0 && w <= 1920 && h <= 1080, "{w}x{h}");
        assert_eq!(cap_size(1000, 2000), Some((540, 1080)));
    }

    #[test]
    fn capture_end_rule() {
        assert_eq!(on_capture_ended(true, Some(5)), Ended::Continue(5));
        assert_eq!(on_capture_ended(true, None), Ended::Finish);
        assert_eq!(on_capture_ended(false, Some(5)), Ended::Finish);
        assert_eq!(on_capture_ended(false, None), Ended::Finish);
    }

    #[test]
    fn exclusive_fullscreen_needs_all_three() {
        let (a, b) = (Rect { left: 0, top: 0, right: 1920, bottom: 1080 }, Rect { left: 0, top: 0, right: 1280, bottom: 720 });
        for quns in [2, 3] {
            for pid in [Some(7), Some(8), None] {
                for rect in [a, b] {
                    let want = quns == 3 && pid == Some(7) && rect == a;
                    assert_eq!(exclusive_fullscreen(quns, pid, &[7], rect, a), want, "{quns} {pid:?} {rect:?}");
                }
            }
        }
    }

    #[test]
    fn window_facts_of_a_dead_handle_is_none() {
        assert_eq!(window_facts(0x7fff_fff0), None);
    }
}
