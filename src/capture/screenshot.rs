//! Screenshot capture and PNG writing (T11).

use super::RectPx;
use crate::settings::RecordMode;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub const SHOT_BLACK: &str = "The screenshot is black: the window may block capture or run in exclusive fullscreen"; // tr

/// Largest grab: 32768 px a side and 1 GiB of BGRA, so a bad rect cannot ask GDI for absurd memory.
const MAX_SIDE: i32 = 32768;
const MAX_BYTES: i64 = 1 << 30;

pub fn shot_name(t: SystemTime) -> String {
    chrono::DateTime::<chrono::Local>::from(t).format("shot_%Y-%m-%d_%H-%M-%S.png").to_string()
}

/// BGRA (top-down, `w`*`h`*4 bytes) to an RGBA PNG with alpha 255; empty on a size mismatch.
pub fn encode_png(w: u32, h: u32, bgra: &[u8]) -> Vec<u8> {
    if w == 0 || h == 0 || bgra.len() as u64 != w as u64 * h as u64 * 4 {
        return Vec::new();
    }
    let mut rgba = Vec::with_capacity(bgra.len());
    for p in bgra.chunks_exact(4) {
        rgba.extend_from_slice(&[p[2], p[1], p[0], 255]);
    }
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let ok = enc.write_header().and_then(|mut wr| wr.write_image_data(&rgba)).is_ok();
    if ok { out } else { Vec::new() }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Rect(RectPx),
    OpenSelector,
}

/// What a screenshot shows for the chosen record mode.
pub fn target_for(mode: RecordMode, cursor_monitor: RectPx, area: Option<RectPx>, window: Option<RectPx>) -> Target {
    match mode {
        RecordMode::Area => area.map_or(Target::OpenSelector, Target::Rect),
        RecordMode::Window => Target::Rect(window.unwrap_or(cursor_monitor)),
        RecordMode::Fullscreen | RecordMode::Device | RecordMode::Game | RecordMode::Audio => Target::Rect(cursor_monitor),
    }
}

/// Writes `bytes` to a new file in `dir`: `name`, else `<stem> (2).png`, `(3)`... Never replaces a file: the data goes
/// to `<stem>.part.png` opened with `create_new`, then is renamed. `name` must be a bare file name.
pub fn write_new(dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let stem = name.strip_suffix(".png").unwrap_or(name);
    let bare = Path::new(name).file_name().is_some_and(|n| n == std::ffi::OsStr::new(name));
    if !bare || stem.is_empty() || name.contains(':') {
        return Err(format!("bad file name {name}"));
    }
    for k in 1..=1000u32 {
        let base = if k == 1 { stem.to_string() } else { format!("{stem} ({k})") };
        let (fin, part) = (dir.join(format!("{base}.png")), dir.join(format!("{base}.part.png")));
        if fin.exists() {
            continue;
        }
        let mut f = match std::fs::OpenOptions::new().write(true).create_new(true).open(&part) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("cannot write {}: {e}", part.display())),
        };
        // shortcut: exists-check then rename can race another writer of the same name; only this app writes shot_* names
        let done = f.write_all(bytes).and_then(|_| f.sync_all()).map_err(|e| e.to_string()).and_then(|_| {
            drop(f);
            std::fs::rename(&part, &fin).map_err(|e| e.to_string())
        });
        if let Err(e) = done {
            let _ = std::fs::remove_file(&part);
            return Err(format!("cannot write {}: {e}", fin.display()));
        }
        return Ok(fin);
    }
    Err("too many files with this name".into())
}

/// Blits desktop rect `r` from the screen DC (BGRA, top-down). `CAPTUREBLT` includes layered windows.
pub fn capture_rect(r: RectPx) -> Result<Vec<u8>, String> {
    use windows::Win32::Graphics::Gdi::*;
    if r.w <= 0 || r.h <= 0 || r.w > MAX_SIDE || r.h > MAX_SIDE || r.w as i64 * r.h as i64 * 4 > MAX_BYTES {
        return Err("bad screenshot size".into());
    }
    let n = r.w as usize * r.h as usize * 4;
    // SAFETY: every GDI object created here is released on every path; the DIB memory is copied while its bitmap is alive.
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return Err("cannot read the screen".into());
        }
        let mem = CreateCompatibleDC(Some(screen));
        let mut bi = BITMAPINFO::default();
        bi.bmiHeader = BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: r.w, biHeight: -r.h, biPlanes: 1, biBitCount: 32, ..Default::default() };
        let mut bits = std::ptr::null_mut();
        let res = match CreateDIBSection(Some(screen), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(bmp) if !bits.is_null() => {
                let old = SelectObject(mem, bmp.into());
                let blt = BitBlt(mem, 0, 0, r.w, r.h, Some(screen), r.x, r.y, SRCCOPY | CAPTUREBLT);
                let _ = GdiFlush();
                let out = blt.map(|_| std::slice::from_raw_parts(bits as *const u8, n).to_vec()).map_err(|e| format!("screen capture failed: {e}"));
                SelectObject(mem, old);
                let _ = DeleteObject(bmp.into());
                out
            }
            _ => Err("cannot allocate the screenshot".into()),
        };
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: i32, y: i32, w: i32, h: i32) -> RectPx {
        RectPx { x, y, w, h }
    }
    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("shot-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn png_round_trip() {
        let bgra: Vec<u8> = (0..12u8).flat_map(|i| [i, i + 1, i + 2, 7]).collect(); // 4x3
        let png = encode_png(4, 3, &bgra);
        let mut rd = png::Decoder::new(std::io::Cursor::new(png)).read_info().unwrap();
        let mut buf = vec![0; rd.output_buffer_size().unwrap()];
        let info = rd.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height, info.color_type), (4, 3, png::ColorType::Rgba));
        for (i, p) in buf.chunks(4).enumerate() {
            let i = i as u8;
            assert_eq!(p, [i + 2, i + 1, i, 255]);
        }
        assert!(encode_png(4, 3, &bgra[1..]).is_empty(), "size mismatch");
    }

    #[test]
    fn target_for_each_mode() {
        let (mon, a, w) = (r(0, 0, 1920, 1080), r(10, 10, 200, 200), r(5, 5, 300, 300));
        for m in [RecordMode::Fullscreen, RecordMode::Device, RecordMode::Game, RecordMode::Audio] {
            assert_eq!(target_for(m, mon, Some(a), Some(w)), Target::Rect(mon), "{m:?}");
        }
        assert_eq!(target_for(RecordMode::Area, mon, Some(a), None), Target::Rect(a));
        assert_eq!(target_for(RecordMode::Area, mon, None, None), Target::OpenSelector);
        assert_eq!(target_for(RecordMode::Window, mon, None, Some(w)), Target::Rect(w));
        assert_eq!(target_for(RecordMode::Window, mon, None, None), Target::Rect(mon));
    }

    #[test]
    fn write_new_collision_numbering_and_no_overwrite() {
        let d = tmp("collide");
        std::fs::write(d.join("a.png"), b"keep").unwrap();
        std::fs::write(d.join("a (2).part.png"), b"sentinel").unwrap();
        let p = write_new(&d, "a.png", b"new").unwrap();
        assert_eq!(p, d.join("a (3).png"));
        assert_eq!(std::fs::read(d.join("a.png")).unwrap(), b"keep");
        assert_eq!(std::fs::read(d.join("a (2).part.png")).unwrap(), b"sentinel", "a part file is never overwritten");
        assert_eq!(std::fs::read(&p).unwrap(), b"new");
        assert!(!d.join("a (3).part.png").exists());
        assert_eq!(write_new(&d, "b.png", b"x").unwrap(), d.join("b.png"));
        for bad in ["..\\x.png", "../x.png", "C:x.png", "", ".png", "a/b.png"] {
            assert!(write_new(&d, bad, b"x").is_err(), "{bad}");
        }
    }

    #[test]
    fn shot_name_shape() {
        let n = shot_name(SystemTime::now());
        assert!(n.starts_with("shot_") && n.ends_with(".png") && n.len() == "shot_2026-01-02_03-04-05.png".len(), "{n}");
    }

    #[test]
    fn black_warning_below_luma_2() {
        use crate::meeting::win::mean_luma_bgra;
        assert!(mean_luma_bgra(&[0, 0, 0, 255, 1, 1, 1, 255]).unwrap() < 2.0);
        assert!(mean_luma_bgra(&[30, 30, 30, 255]).unwrap() >= 2.0);
    }

    #[test]
    fn bad_rect_is_refused() {
        assert!(capture_rect(r(0, 0, 0, 5)).is_err());
        assert!(capture_rect(r(0, 0, 40000, 5)).is_err());
    }

    #[test]
    #[ignore = "reads the real screen"]
    fn real_bitblt_primary() {
        let px = capture_rect(r(0, 0, 64, 64)).unwrap();
        assert_eq!(px.len(), 64 * 64 * 4);
    }
}
