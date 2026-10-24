use super::{MicUser, Proc, Sources, Win};
use windows::core::{BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const CONSENT: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone";

pub fn looks_blocked(luma: f64) -> bool {
    luma < 2.0
}

pub fn consent_in_use(start: Option<u64>, stop: Option<u64>) -> bool {
    matches!((start, stop), (Some(a), Some(0)) if a != 0)
}

pub fn is_app_key(name: &str) -> bool {
    !name.is_empty() && name != "NonPackaged"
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
    let sum: f64 = px.chunks_exact(4).map(|p| 0.0722 * p[0] as f64 + 0.7152 * p[1] as f64 + 0.2126 * p[2] as f64).sum();
    Some(sum / n as f64)
}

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
    let mut title = [0u16; 512];
    let n = GetWindowTextW(h, &mut title).max(0) as usize;
    let mut pid = 0u32;
    GetWindowThreadProcessId(h, Some(&mut pid));
    let owned = GetWindow(h, GW_OWNER).map(|o| !o.is_invalid()).unwrap_or(false);
    out.extend(window_entry(IsWindowVisible(h).as_bool(), owned, &String::from_utf16_lossy(&title[..n]), pid, h.0 as isize));
    BOOL(1)
}

pub struct WinSources;

impl Sources for WinSources {
    fn mic_users(&self) -> Vec<MicUser> {
        let Some(root) = open(HKEY_CURRENT_USER, CONSENT) else { return vec![] };
        let mut out = Vec::new();
        let mut scan = |parent: &Key, skip_container: bool| {
            for name in subkeys(parent) {
                if !is_app_key(&name) && skip_container {
                    continue;
                }
                if let Some(k) = open(parent.0, &name) {
                    out.push(MicUser { key: name, in_use: consent_in_use(qword(&k, "LastUsedTimeStart"), qword(&k, "LastUsedTimeStop")) });
                }
            }
        };
        scan(&root, true);
        if let Some(np) = open(root.0, "NonPackaged") {
            scan(&np, false);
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
    unsafe {
        let h = HWND(hwnd as *mut _);
        let mut r = RECT::default();
        if IsIconic(h).as_bool() || GetWindowRect(h, &mut r).is_err() || r.right <= r.left || r.bottom <= r.top {
            return None;
        }
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, W, H);
        let old = SelectObject(dc, bmp.into());
        SetStretchBltMode(dc, HALFTONE);
        let ok = StretchBlt(dc, 0, 0, W, H, Some(screen), r.left, r.top, r.right - r.left, r.bottom - r.top, SRCCOPY).as_bool();
        let mut bi = BITMAPINFO::default();
        bi.bmiHeader = BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: W, biHeight: -H, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() };
        let mut px = vec![0u8; (W * H * 4) as usize];
        let got = ok && GetDIBits(dc, bmp, 0, H as u32, Some(px.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS) != 0;
        SelectObject(dc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        if got { mean_luma_bgra(&px) } else { None }
    }
}
