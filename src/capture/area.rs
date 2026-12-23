//! Screen area selection geometry (T6). Every rectangle is in physical desktop pixels unless named otherwise; a monitor
//! left of or above the primary one has negative coordinates.

use super::RectPx;
use crate::settings::AreaSel;

/// Smallest area that can be recorded.
pub const MIN_W: i32 = 160;
pub const MIN_H: i32 = 120;

/// The rectangle spanned by two drag points (any direction), clamped to `mon`, width/height rounded down to even
/// (encoders need even sizes); `None` below 160×120.
pub fn normalize(a: (i32, i32), b: (i32, i32), mon: RectPx) -> Option<RectPx> {
    let cx = |v: i32| v.clamp(mon.x, mon.x + mon.w);
    let cy = |v: i32| v.clamp(mon.y, mon.y + mon.h);
    let (x0, x1) = (cx(a.0.min(b.0)), cx(a.0.max(b.0)));
    let (y0, y1) = (cy(a.1.min(b.1)), cy(a.1.max(b.1)));
    let (w, h) = ((x1 - x0) & !1, (y1 - y0) & !1);
    (w >= MIN_W && h >= MIN_H).then_some(RectPx { x: x0, y: y0, w, h })
}

/// gfxcapture crop (left, top, right, bottom) of area `a` on monitor `mon`; `a` must lie inside `mon`.
pub fn crop_for(mon: RectPx, a: RectPx) -> [u32; 4] {
    let d = |v: i32| v.max(0) as u32;
    [d(a.x - mon.x), d(a.y - mon.y), d(mon.x + mon.w - a.x - a.w), d(mon.y + mon.h - a.y - a.h)]
}

/// The saved area (relative to its monitor) as (monitor index, desktop rect); `None` when the monitor is gone or the
/// area no longer fits on it (resolution changed).
pub fn validate_saved(a: &AreaSel, monitors: &[(String, RectPx)]) -> Option<(usize, RectPx)> {
    let (i, (_, m)) = monitors.iter().enumerate().find(|(_, (n, _))| *n == a.monitor)?;
    let fits = a.x >= 0 && a.y >= 0 && a.w >= MIN_W && a.h >= MIN_H && a.x + a.w <= m.w && a.y + a.h <= m.h;
    // same device name, other display (re-plug, dock, reboot): treat as gone; 0 = unknown (older file)
    let same = (a.mon_w == 0 || a.mon_w == m.w) && (a.mon_h == 0 || a.mon_h == m.h);
    (fits && same).then_some((i, RectPx { x: m.x + a.x, y: m.y + a.y, w: a.w, h: a.h }))
}

/// A point on a selector window (logical px, window `scale`) in physical desktop px of its monitor `mon`.
pub fn to_physical(mon: RectPx, scale: f32, lx: f32, ly: f32) -> (i32, i32) {
    (mon.x + (lx * scale).round() as i32, mon.y + (ly * scale).round() as i32)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Esc,
    Enter,
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelOutcome {
    Continue,
    Confirm(RectPx),
    Cancel,
}

/// The selection on one monitor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelState {
    pub mon: RectPx,
    pub rect: Option<RectPx>,
}

impl SelState {
    /// Esc cancels, Enter confirms a selection; arrows nudge it 1 px (Shift: 10 px), kept inside the monitor.
    pub fn key(&mut self, k: Key, shift: bool) -> SelOutcome {
        let step = if shift { 10 } else { 1 };
        let (dx, dy) = match k {
            Key::Esc => return SelOutcome::Cancel,
            Key::Enter => return self.rect.map_or(SelOutcome::Continue, SelOutcome::Confirm),
            Key::Left => (-step, 0),
            Key::Right => (step, 0),
            Key::Up => (0, -step),
            Key::Down => (0, step),
        };
        if let Some(r) = &mut self.rect {
            let m = self.mon;
            r.x = (r.x + dx).min(m.x + m.w - r.w).max(m.x);
            r.y = (r.y + dy).min(m.y + m.h - r.h).max(m.y);
        }
        SelOutcome::Continue
    }
}

/// A display: GDI device name (`\\.\DISPLAYn`), desktop rect and `HMONITOR` (gfxcapture `hmonitor=`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Monitor {
    pub name: String,
    pub rect: RectPx,
    pub handle: u64,
}

#[cfg(windows)]
mod real {
    use super::{Monitor, RectPx};

    /// Every attached display. Physical px only if the process is per-monitor DPI aware (see the ignored DPI test).
    pub fn monitors() -> Vec<Monitor> {
        use windows::core::BOOL;
        use windows::Win32::Foundation::{LPARAM, RECT};
        use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW};
        unsafe extern "system" fn each(h: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
            let out = unsafe { &mut *(out.0 as *mut Vec<Monitor>) };
            let mut mi = MONITORINFOEXW::default();
            mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if unsafe { GetMonitorInfoW(h, &mut mi as *mut _ as *mut MONITORINFO) }.as_bool() {
                let n = mi.szDevice.iter().position(|&c| c == 0).unwrap_or(mi.szDevice.len());
                let r = mi.monitorInfo.rcMonitor;
                out.push(Monitor { name: String::from_utf16_lossy(&mi.szDevice[..n]), rect: RectPx { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top }, handle: h.0 as u64 });
            }
            true.into()
        }
        let mut v: Vec<Monitor> = Vec::new();
        unsafe {
            let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut v as *mut _ as isize));
        }
        v
    }
}

#[cfg(target_os = "macos")]
mod real {
    pub use crate::platform::macos::display::monitors;
}

// No display enumeration on Linux (the Wayland portal reports no geometry): the list is empty.
#[cfg(not(any(windows, target_os = "macos")))]
mod real {
    use super::Monitor;

    /// Every attached display; always empty here.
    pub fn monitors() -> Vec<Monitor> {
        Vec::new()
    }
}

pub use real::monitors;

#[cfg(test)]
mod tests {
    use super::*;

    const M1: RectPx = RectPx { x: 0, y: 0, w: 1920, h: 1080 };
    /// Left of the primary, 150 %: 1920×1080 logical = 2880×1620 physical.
    const M2: RectPx = RectPx { x: -2880, y: 0, w: 2880, h: 1620 };

    #[test]
    fn normalize_any_direction_clamp_even_min() {
        let want = Some(RectPx { x: 100, y: 50, w: 400, h: 300 });
        assert_eq!(normalize((100, 50), (500, 350), M1), want);
        assert_eq!(normalize((500, 350), (100, 50), M1), want);
        assert_eq!(normalize((100, 350), (500, 50), M1), want);
        assert_eq!(normalize((100, 50), (501, 351), M1), want, "odd sizes round down");
        assert_eq!(normalize((1800, 1000), (5000, -40), M1), None, "120 wide is below the minimum");
        assert_eq!(normalize((1700, 1000), (5000, -40), M1), Some(RectPx { x: 1700, y: 0, w: 220, h: 1000 }), "clamped to the monitor");
        assert_eq!(normalize((0, 0), (159, 500), M1), None);
        assert_eq!(normalize((0, 0), (500, 119), M1), None);
        assert_eq!(normalize((0, 0), (160, 120), M1), Some(RectPx { x: 0, y: 0, w: 160, h: 120 }));
    }

    #[test]
    fn crop_for_values() {
        assert_eq!(crop_for(M1, RectPx { x: 100, y: 50, w: 400, h: 300 }), [100, 50, 1420, 730]);
        assert_eq!(crop_for(M1, M1), [0; 4]);
        assert_eq!(crop_for(M2, RectPx { x: -2800, y: 20, w: 1280, h: 720 }), [80, 20, 1520, 880]);
    }

    #[test]
    fn mixed_dpi_fixtures() {
        // a drag on monitor 2 (logical px of its 150 % window) past its right edge stays on monitor 2
        let a = to_physical(M2, 1.5, 100.0, 100.0);
        let b = to_physical(M2, 1.5, 2000.0, 900.0); // 3000 physical: beyond monitor 2, onto monitor 1
        assert_eq!((a, b), ((-2730, 150), (120, 1350)));
        let r = normalize(a, b, M2).unwrap();
        assert_eq!(r, RectPx { x: -2730, y: 150, w: 2730, h: 1200 });
        assert!(r.x >= M2.x && r.x + r.w <= M2.x + M2.w, "{r:?} left monitor 2");
        assert_eq!(crop_for(M2, r), [150, 150, 0, 270]);
        // monitor 1 at 100 %: logical = physical
        assert_eq!(to_physical(M1, 1.0, 10.0, 20.0), (10, 20));
    }

    #[test]
    fn validate_saved_monitor_gone_or_does_not_fit() {
        let mons = vec![("D1".to_string(), M1), ("D2".to_string(), M2)];
        let a = AreaSel { monitor: "D2".into(), x: 80, y: 20, w: 1280, h: 720, mon_w: 0, mon_h: 0 };
        assert_eq!(validate_saved(&a, &mons), Some((1, RectPx { x: -2800, y: 20, w: 1280, h: 720 })));
        assert_eq!(validate_saved(&AreaSel { monitor: "D3".into(), ..a.clone() }, &mons), None, "monitor gone");
        assert_eq!(validate_saved(&AreaSel { monitor: "D1".into(), x: 1000, ..a.clone() }, &mons), None, "does not fit");
        assert_eq!(validate_saved(&AreaSel { x: -1, ..a.clone() }, &mons), None);
        assert_eq!(validate_saved(&AreaSel { mon_w: 1920, mon_h: 1080, ..a.clone() }, &mons), None, "other display under the same name");
        assert!(validate_saved(&AreaSel { mon_w: 0, mon_h: 0, ..a }, &mons).is_some(), "old file: size unknown");
    }

    #[test]
    fn selection_wider_than_monitor_does_not_panic() {
        let tiny = RectPx { x: 0, y: 0, w: 100, h: 100 };
        let mut s = SelState { mon: tiny, rect: Some(RectPx { x: 0, y: 0, w: 400, h: 300 }) };
        s.key(Key::Right, true);
        s.key(Key::Down, false);
        assert_eq!(normalize((-50, -50), (900, 900), tiny), None);
    }

    #[test]
    fn keyboard_state_machine() {
        let mut s = SelState { mon: M1, rect: None };
        assert_eq!(s.key(Key::Enter, false), SelOutcome::Continue, "nothing selected yet");
        assert_eq!(s.key(Key::Right, true), SelOutcome::Continue);
        assert_eq!(s.key(Key::Esc, false), SelOutcome::Cancel);
        let r = RectPx { x: 100, y: 100, w: 400, h: 300 };
        s.rect = Some(r);
        s.key(Key::Right, true);
        s.key(Key::Down, false);
        assert_eq!(s.rect, Some(RectPx { x: 110, y: 101, ..r }));
        for _ in 0..300 {
            s.key(Key::Right, true);
            s.key(Key::Up, true);
        }
        assert_eq!(s.rect, Some(RectPx { x: 1520, y: 0, ..r }), "clamped at the edge");
        s.key(Key::Left, false);
        assert_eq!(s.key(Key::Enter, false), SelOutcome::Confirm(RectPx { x: 1519, y: 0, ..r }));
    }
}
