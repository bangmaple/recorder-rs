use super::Win;

pub fn looks_blocked(luma: f64) -> bool {
    luma < 2.0
}

pub fn consent_in_use(start: Option<u64>, stop: Option<u64>) -> bool {
    matches!((start, stop), (Some(a), Some(0)) if a != 0)
}

pub fn is_app_key(name: &str) -> bool {
    !name.is_empty() && name != "NonPackaged"
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

pub fn visible_part(win: Rect, screen: Rect) -> Option<Rect> {
    let r = Rect { left: win.left.max(screen.left), top: win.top.max(screen.top), right: win.right.min(screen.right), bottom: win.bottom.min(screen.bottom) };
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

impl Rect {
    pub fn is_empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }
    fn area(&self) -> i64 {
        if self.is_empty() { 0 } else { (self.right - self.left) as i64 * (self.bottom - self.top) as i64 }
    }
}

/// The largest part of `win` that `strip` does not cover (empty when nothing is left): the recording strip sits
/// top-centre, where a maximised meeting window is too, and must not be what gets measured.
pub fn region_excluding(win: Rect, strip: Rect) -> Rect {
    let Some(o) = visible_part(win, strip) else { return win };
    [
        Rect { bottom: o.top, ..win },
        Rect { top: o.bottom, ..win },
        Rect { right: o.left, ..win },
        Rect { left: o.right, ..win },
    ]
    .into_iter()
    .max_by_key(Rect::area)
    .unwrap_or(win)
}

/// What to measure of the on-screen part of a window: the part outside `avoid`, or None when nothing is left.
pub fn region_to_measure(visible: Rect, avoid: Option<Rect>) -> Option<Rect> {
    let r = avoid.map_or(visible, |a| region_excluding(visible, a));
    (!r.is_empty()).then_some(r)
}

pub fn scan_plan() -> [(&'static str, bool); 2] {
    [("", true), ("NonPackaged", false)]
}

pub fn exe_from_wide(w: &[u16]) -> String {
    String::from_utf16_lossy(&w[..w.iter().position(|&c| c == 0).unwrap_or(w.len())])
}

pub fn window_entry(visible: bool, owned: bool, title: &str, pid: u32, hwnd: isize) -> Option<Win> {
    (visible && !owned && !title.is_empty()).then(|| Win { pid, title: title.to_string(), hwnd })
}

pub fn mean_luma_bgra(px: &[u8]) -> Option<f64> {
    let n = px.len() / 4;
    if n == 0 {
        return None;
    }
    let sum: f64 = px.as_chunks::<4>().0.iter().map(|p| 0.0722 * p[0] as f64 + 0.7152 * p[1] as f64 + 0.2126 * p[2] as f64).sum();
    Some(sum / n as f64)
}

#[cfg(windows)]
mod real {
    use crate::meeting::{MicUser, Proc, Sources, Win};
    use super::{consent_in_use, exe_from_wide, is_app_key, mean_luma_bgra, region_to_measure, scan_plan, visible_part, window_entry, Rect};
    use windows::core::{BOOL, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::System::Diagnostics::ToolHelp::*;
    use windows::Win32::System::Registry::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    const CONSENT: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone";

    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn open(parent: HKEY, path: &str) -> Option<Key> {
        let mut h = HKEY::default();
        unsafe { RegOpenKeyExW(parent, PCWSTR(wide(path).as_ptr()), None, KEY_READ, &mut h).ok().ok()? };
        Some(Key(h))
    }

    fn qword(k: &Key, name: &str) -> Option<u64> {
        let (mut v, mut size, mut ty) = (0u64, 8u32, REG_VALUE_TYPE::default());
        let r = unsafe { RegQueryValueExW(k.0, PCWSTR(wide(name).as_ptr()), None, Some(&mut ty), Some(&mut v as *mut u64 as *mut u8), Some(&mut size)) };
        (r.is_ok() && ty == REG_QWORD && size == 8).then_some(v)
    }

    fn subkeys(k: &Key) -> Vec<String> {
        let mut out = Vec::new();
        for i in 0.. {
            let mut buf = [0u16; 512];
            let mut len = buf.len() as u32;
            let r = unsafe { RegEnumKeyExW(k.0, i, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None) };
            if r.is_err() {
                break;
            }
            out.push(String::from_utf16_lossy(&buf[..len as usize]));
        }
        out
    }

    unsafe extern "system" fn collect(h: HWND, l: LPARAM) -> BOOL {
        let out = &mut *(l.0 as *mut Vec<Win>);
        let owned = GetWindow(h, GW_OWNER).map(|o| !o.is_invalid()).unwrap_or(false);
        if !IsWindowVisible(h).as_bool() || owned {
            return BOOL(1);
        }
        let mut title = [0u16; 512];
        let n = GetWindowTextW(h, &mut title).max(0) as usize;
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        out.extend(window_entry(true, false, &String::from_utf16_lossy(&title[..n]), pid, h.0 as isize));
        BOOL(1)
    }

    pub struct WinSources;

    impl Sources for WinSources {
        fn mic_users(&self) -> Vec<MicUser> {
            let mut out = Vec::new();
            for (sub, skip_container) in scan_plan() {
                let path = if sub.is_empty() { CONSENT.to_string() } else { format!(r"{CONSENT}\{sub}") };
                let Some(parent) = open(HKEY_CURRENT_USER, &path) else { continue };
                for name in subkeys(&parent) {
                    if skip_container && !is_app_key(&name) {
                        continue;
                    }
                    if let Some(k) = open(parent.0, &name) {
                        out.push(MicUser { key: name, in_use: consent_in_use(qword(&k, "LastUsedTimeStart"), qword(&k, "LastUsedTimeStop")) });
                    }
                }
            }
            out
        }

        fn processes(&self) -> Vec<Proc> {
            let mut out = Vec::new();
            unsafe {
                let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
                let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
                let mut ok = Process32FirstW(snap, &mut e).is_ok();
                while ok {
                    out.push(Proc { pid: e.th32ProcessID, exe: exe_from_wide(&e.szExeFile) });
                    ok = Process32NextW(snap, &mut e).is_ok();
                }
                let _ = CloseHandle(snap);
            }
            out
        }

        fn windows(&self) -> Vec<Win> {
            let mut out: Vec<Win> = Vec::new();
            unsafe {
                let _ = EnumWindows(Some(collect), LPARAM(&mut out as *mut Vec<Win> as isize));
            }
            out
        }
    }

    const W: i32 = 64;
    const H: i32 = 36;

    pub fn mean_luma_of_window(hwnd: isize) -> Option<f64> {
        mean_luma_of_window_excluding(hwnd, None)
    }

    /// As `mean_luma_of_window`, measuring only the part of the window `avoid` (screen coordinates) does not cover.
    pub fn mean_luma_of_window_excluding(hwnd: isize, avoid: Option<Rect>) -> Option<f64> {
        unsafe {
            let h = HWND(hwnd as *mut _);
            let mut wr = RECT::default();
            if IsIconic(h).as_bool() || GetWindowRect(h, &mut wr).is_err() {
                return None;
            }
            let mut cloaked = 0u32;
            if DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4).is_ok() && cloaked != 0 {
                return None;
            }
            let (x, y) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
            let screen = Rect { left: x, top: y, right: x + GetSystemMetrics(SM_CXVIRTUALSCREEN), bottom: y + GetSystemMetrics(SM_CYVIRTUALSCREEN) };
            let r = region_to_measure(visible_part(Rect { left: wr.left, top: wr.top, right: wr.right, bottom: wr.bottom }, screen)?, avoid)?;
            let sdc = GetDC(None);
            if sdc.is_invalid() {
                return None;
            }
            let dc = CreateCompatibleDC(Some(sdc));
            let bmp = CreateCompatibleBitmap(sdc, W, H);
            let mut res = None;
            if !dc.is_invalid() && !bmp.is_invalid() {
                let old = SelectObject(dc, bmp.into());
                SetStretchBltMode(dc, HALFTONE);
                let ok = StretchBlt(dc, 0, 0, W, H, Some(sdc), r.left, r.top, r.right - r.left, r.bottom - r.top, SRCCOPY).as_bool();
                SelectObject(dc, old);
                let mut bi = BITMAPINFO::default();
                bi.bmiHeader = BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: W, biHeight: -H, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() };
                let mut px = vec![0u8; (W * H * 4) as usize];
                if ok && GetDIBits(dc, bmp, 0, H as u32, Some(px.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS) != 0 {
                    res = mean_luma_bgra(&px);
                }
            }
            if !bmp.is_invalid() {
                let _ = DeleteObject(bmp.into());
            }
            if !dc.is_invalid() {
                let _ = DeleteDC(dc);
            }
            ReleaseDC(None, sdc);
            res
        }
    }
}

// No meeting detection off Windows: no mic-consent store, process snapshot or desktop window list is read.
#[cfg(not(windows))]
mod real {
    use crate::meeting::{MicUser, Proc, Sources, Win};
    use super::Rect;

    /// Reads nothing: every list is empty, so `detect` never sees a meeting.
    pub struct WinSources;

    impl Sources for WinSources {
        fn mic_users(&self) -> Vec<MicUser> {
            Vec::new()
        }

        fn processes(&self) -> Vec<Proc> {
            Vec::new()
        }

        fn windows(&self) -> Vec<Win> {
            Vec::new()
        }
    }

    pub fn mean_luma_of_window(_hwnd: isize) -> Option<f64> {
        None
    }

    pub fn mean_luma_of_window_excluding(_hwnd: isize, _avoid: Option<Rect>) -> Option<f64> {
        None
    }
}

pub use real::{mean_luma_of_window, mean_luma_of_window_excluding, WinSources};

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;
    use crate::meeting::{detect, Sources};

    #[test]
    fn stub_sources_see_no_meeting_on_non_windows() {
        assert!(WinSources.mic_users().is_empty() && WinSources.processes().is_empty() && WinSources.windows().is_empty());
        assert!(detect(&WinSources).is_none());
        assert_eq!(mean_luma_of_window(1), None);
        assert_eq!(mean_luma_of_window_excluding(1, Some(Rect { left: 0, top: 0, right: 1, bottom: 1 })), None);
    }
}
