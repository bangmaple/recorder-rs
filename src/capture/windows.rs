//! Top-level window enumeration for the window picker (T7). Nothing here sends a message to another window (a hung
//! app cannot block us): titles come from `InternalGetWindowText`, never `GetWindowText`/`WM_GETTEXT`.

pub const WINDOW_CLOSED: &str = "The window closed; recording saved"; // tr
pub const WINDOW_BLOCKS: &str = "This window blocks recording; the video will be black or empty"; // tr

/// Titles are untrusted text: shown and exposed only after `pickable` cleaned and capped them.
const MAX_TITLE: usize = 200;
const MIN_SIDE: i32 = 100;

#[derive(Clone, Debug, PartialEq)]
pub struct RawWin {
    pub hwnd: u64,
    pub pid: u32,
    pub title: String,
    pub exe: String,
    pub visible: bool,
    pub cloaked: bool,
    pub tool: bool,
    pub minimized: bool,
    pub w: i32,
    pub h: i32,
    pub own: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WinRow {
    pub hwnd: u64,
    pub pid: u32,
    pub title: String,
    pub exe: String,
    pub minimized: bool,
}

pub trait WindowSource {
    fn list(&self) -> Vec<RawWin>;
}

/// The rows the picker shows: no invisible, cloaked, tool, own, untitled, tiny, nameless or oddly named (bad exe, bidi/zero-width chars) windows (a minimised
/// window reports a tiny rect, so it is kept and flagged). Z-order kept; rows of `last_exe` first.
pub fn pickable(raw: Vec<RawWin>, last_exe: Option<&str>) -> Vec<WinRow> {
    let mut rows: Vec<WinRow> = raw
        .into_iter()
        .filter(|r| r.visible && !r.cloaked && !r.tool && !r.own && !crate::settings::bad_exe(&r.exe) && !r.exe.chars().any(crate::control::names::is_invisible))
        .filter(|r| r.minimized || (r.w >= MIN_SIDE && r.h >= MIN_SIDE))
        .map(|r| WinRow { hwnd: r.hwnd, pid: r.pid, title: crate::control::activity::sanitize(r.title.trim(), MAX_TITLE), exe: r.exe, minimized: r.minimized })
        .filter(|r| !r.title.trim().is_empty())
        .collect();
    if let Some(e) = last_exe {
        rows.sort_by_key(|r| !r.exe.eq_ignore_ascii_case(e)); // stable: z-order kept inside each group
    }
    rows
}

/// Indices of the rows whose title or exe contains `q` (case-insensitive, any script).
pub fn filter(rows: &[WinRow], q: &str) -> Vec<usize> {
    let q = q.trim().to_lowercase();
    (0..rows.len()).filter(|&i| q.is_empty() || rows[i].title.to_lowercase().contains(&q) || rows[i].exe.to_lowercase().contains(&q)).collect()
}

/// The top window of `exe` that is recordable now (not minimised).
pub fn find(src: &dyn WindowSource, exe: &str) -> Option<u64> {
    pickable(src.list(), None).into_iter().find(|r| !r.minimized && r.exe.eq_ignore_ascii_case(exe)).map(|r| r.hwnd)
}

#[cfg(windows)]
mod real {
    use super::{RawWin, WindowSource};


    /// `Some(true)` when the window excludes itself from capture; `None` when the call fails. Advisory only.
    pub fn blocks_capture(hwnd: u64) -> Option<bool> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::GetWindowDisplayAffinity;
        let mut a = 0u32;
        unsafe { GetWindowDisplayAffinity(HWND(hwnd as *mut _), &mut a) }.ok()?;
        Some(a != 0)
    }

    /// The window still exists (a reused handle is caught by the exe check of `find`).
    pub fn is_window(hwnd: u64) -> bool {
        use windows::Win32::Foundation::HWND;
        unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(HWND(hwnd as *mut _))).as_bool() }
    }

    /// The real desktop (call off the GUI thread when you can; it sends no messages either way).
    pub struct RealWindows;

    impl WindowSource for RealWindows {
        fn list(&self) -> Vec<RawWin> {
            use windows::core::BOOL;
            use windows::Win32::Foundation::{HWND, LPARAM, RECT};
            use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
            use windows::Win32::UI::WindowsAndMessaging::*;
            unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
                let out = &mut *(l.0 as *mut Vec<RawWin>);
                if GetWindow(h, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
                    return BOOL(1);
                }
                let (mut pid, mut r, mut cloaked) = (0u32, RECT::default(), 0u32);
                GetWindowThreadProcessId(h, Some(&mut pid));
                let _ = GetWindowRect(h, &mut r);
                let mut t = [0u16; 512];
                let n = InternalGetWindowText(h, &mut t).max(0) as usize;
                let cl = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4).is_ok() && cloaked != 0;
                out.push(RawWin {
                    hwnd: h.0 as u64,
                    pid,
                    title: String::from_utf16_lossy(&t[..n]),
                    exe: String::new(),
                    visible: IsWindowVisible(h).as_bool(),
                    cloaked: cl,
                    tool: GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0,
                    minimized: IsIconic(h).as_bool(),
                    w: r.right - r.left,
                    h: r.bottom - r.top,
                    own: pid == std::process::id(),
                });
                BOOL(1)
            }
            let mut out: Vec<RawWin> = Vec::new();
            unsafe {
                let _ = EnumWindows(Some(each), LPARAM(&mut out as *mut Vec<RawWin> as isize));
            }
            let mut names = std::collections::HashMap::new();
            for w in out.iter_mut().filter(|w| w.visible) {
                w.exe = names.entry(w.pid).or_insert_with(|| exe_of(w.pid)).clone();
            }
            out
        }
    }

    fn exe_of(pid: u32) -> String {
        use windows::core::PWSTR;
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
        unsafe {
            let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
            let mut buf = [0u16; 1024];
            let mut n = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
            let _ = CloseHandle(h);
            if !ok {
                return String::new();
            }
            let path = String::from_utf16_lossy(&buf[..n as usize]);
            path.rsplit('\\').next().unwrap_or("").to_string()
        }
    }
}

// On Linux there is no window enumeration (Wayland offers none; the portal picker replaces the in-app list).
#[cfg(target_os = "macos")]
mod real {
    use super::{RawWin, WindowSource};
    use crate::platform::macos::windows as os;

    /// Nothing on macOS tells that a window will come out black.
    pub fn blocks_capture(_hwnd: u64) -> Option<bool> {
        None
    }

    /// The window still exists (`hwnd` is its `CGWindowID`).
    pub fn is_window(hwnd: u64) -> bool {
        u32::try_from(hwnd).is_ok_and(os::exists)
    }

    pub struct RealWindows;

    impl WindowSource for RealWindows {
        fn list(&self) -> Vec<RawWin> {
            os::list()
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod real {
    use super::{RawWin, WindowSource};

    /// Always `None`: there is no window to ask.
    pub fn blocks_capture(_hwnd: u64) -> Option<bool> {
        None
    }

    /// No handle names a window here.
    pub fn is_window(_hwnd: u64) -> bool {
        false
    }

    /// A desktop with no listable windows.
    pub struct RealWindows;

    impl WindowSource for RealWindows {
        fn list(&self) -> Vec<RawWin> {
            Vec::new()
        }
    }
}

pub use real::{blocks_capture, is_window, RealWindows};

#[cfg(test)]
mod tests {
    use super::*;

    fn w(hwnd: u64, title: &str, exe: &str) -> RawWin {
        RawWin { hwnd, pid: hwnd as u32, title: title.into(), exe: exe.into(), visible: true, cloaked: false, tool: false, minimized: false, w: 800, h: 600, own: false }
    }

    struct Fake(Vec<RawWin>);
    impl WindowSource for Fake {
        fn list(&self) -> Vec<RawWin> {
            self.0.clone()
        }
    }

    #[test]
    fn pickable_rules() {
        let raw = vec![
            w(1, "Doc", "word.exe"),
            RawWin { cloaked: true, ..w(2, "c", "a.exe") },
            RawWin { tool: true, ..w(3, "t", "a.exe") },
            RawWin { own: true, ..w(4, "o", "recorder-rs.exe") },
            RawWin { w: 99, ..w(5, "tiny", "a.exe") },
            RawWin { visible: false, ..w(6, "hidden", "a.exe") },
            RawWin { minimized: true, w: 0, h: 0, ..w(7, "Min", "b.exe") },
            w(8, "Notes", "notepad.exe"),
            w(9, "", "a.exe"),
            w(10, "noexe", ""),
            w(11, "x\u{202E}y\n", "z.exe"),
            w(12, "bidi", "harmless\u{202E}exe.scr"),
            w(13, "zw", "a\u{200B}.exe"),
            w(14, "con", "CON.exe"),
        ];
        let rows = pickable(raw.clone(), Some("NOTEPAD.EXE"));
        assert_eq!(rows.iter().map(|r| r.hwnd).collect::<Vec<_>>(), [8, 1, 7, 11]);
        assert!(rows[2].minimized && !rows[0].minimized);
        assert_eq!(rows[3].title, "x y", "bidi and control chars stripped");
        let long = pickable(vec![w(1, &"é".repeat(600), "a.exe")], None);
        assert_eq!(long[0].title.chars().count(), MAX_TITLE);
        assert_eq!(find(&Fake(raw), "b.exe"), None, "minimised windows are not recordable");
        assert_eq!(find(&Fake(vec![w(3, "a", "A.EXE")]), "a.exe"), Some(3));
    }

    #[test]
    fn invisible_chars_cover_bidi_and_zero_width() {
        use crate::control::names::is_invisible;
        for c in ('\u{202A}'..='\u{202E}').chain('\u{2066}'..='\u{2069}').chain('\u{200B}'..='\u{200F}').chain(['\u{FEFF}']) {
            assert!(is_invisible(c), "{:x}", c as u32);
        }
    }

    #[test]
    fn filter_title_and_exe_case_insensitive() {
        let rows = pickable(vec![w(1, "Tài liệu Ghi chú", "Notepad.exe"), w(2, "東京の地図", "maps.exe"), w(3, "ÉDITEUR", "ed.exe")], None);
        assert_eq!(filter(&rows, ""), [0, 1, 2]);
        assert_eq!(filter(&rows, "NOTEPAD"), [0]);
        assert_eq!(filter(&rows, "ghi CHÚ"), [0]);
        assert_eq!(filter(&rows, "地図"), [1]);
        assert_eq!(filter(&rows, "éditeur"), [2]);
        assert!(filter(&rows, "zzz").is_empty());
    }

    #[cfg(windows)]
    const HELPER_TITLE: &str = "rs-test-123";

    #[cfg(windows)]
    /// Child side of `helper_window_is_enumerated`: a hidden (never shown) top-level window, kept for 20 s.
    #[test]
    #[ignore]
    fn helper_child() {
        let Ok(title) = std::env::var("RS_TEST_WINDOW") else { return };
        hidden_window(&title);
        std::thread::sleep(std::time::Duration::from_secs(20));
    }

    #[cfg(windows)]
    fn hidden_window(title: &str) -> u64 {
        use windows::core::{w, HSTRING};
        use windows::Win32::UI::WindowsAndMessaging::*;
        unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), &HSTRING::from(title), WS_OVERLAPPEDWINDOW, 0, 0, 400, 300, None, None, None, None) }.expect("window").0 as u64
    }

    #[cfg(windows)]
    #[test]
    fn helper_window_is_enumerated() {
        let mine = hidden_window(HELPER_TITLE);
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "capture::windows::tests::helper_child", "--ignored", "--nocapture"])
            .env("RS_TEST_WINDOW", HELPER_TITLE)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let theirs = loop {
            let hit = RealWindows.list().into_iter().find(|r| r.title == HELPER_TITLE && r.pid == child.id());
            if hit.is_some() || std::time::Instant::now() > end {
                break hit;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        let _ = child.kill();
        let _ = child.wait();
        let theirs = theirs.expect("helper window enumerated");
        assert!(!theirs.own && !theirs.visible);
        let list = RealWindows.list();
        let me = list.iter().find(|r| r.hwnd == mine).expect("own window enumerated");
        assert!(me.own);
        // as if both were shown: only the foreign one is pickable
        let both = vec![RawWin { visible: true, exe: "a.exe".into(), ..me.clone() }, RawWin { visible: true, exe: "b.exe".into(), ..theirs.clone() }];
        assert_eq!(pickable(both, None).iter().map(|r| r.hwnd).collect::<Vec<_>>(), [theirs.hwnd]);
        assert!(is_window(mine) && !is_window(0));
        assert_eq!(blocks_capture(mine), Some(false));
    }
}
