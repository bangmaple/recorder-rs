//! Screenshot capture and PNG writing (T11).

use super::RectPx;
use crate::settings::RecordMode;
use crate::i18n::tr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub const SHOT_BLACK: &str = "The screenshot is black: the window may block capture or run in exclusive fullscreen"; // tr

/// Largest grab: 32768 px a side and 256 MiB of BGRA (8K fits), so a bad rect cannot ask GDI for absurd memory.
const MAX_SIDE: i32 = 32768;
const MAX_BYTES: i64 = 256 << 20;

pub const TOO_BIG: &str = "The screenshot is too large"; // tr

pub fn size_ok(w: i32, h: i32) -> bool {
    w > 0 && h > 0 && w <= MAX_SIDE && h <= MAX_SIDE && w as i64 * h as i64 * 4 <= MAX_BYTES
}

fn inter(a: RectPx, b: RectPx) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

/// The rect a Window-mode shot takes: the window's frame, else (minimised, no rect, or off every monitor) the cursor
/// monitor. The bool is true when it fell back, so the caller can say so.
pub fn window_target(iconic: bool, rect: Option<RectPx>, monitors: &[RectPx], cursor_monitor: RectPx) -> (RectPx, bool) {
    match rect {
        Some(r) if !iconic && monitors.iter().any(|m| inter(r, *m)) => (r, false),
        _ => (cursor_monitor, true),
    }
}

pub const WINDOW_FALLBACK: &str = "The window is minimised or off screen: showing the whole screen"; // tr

pub const SHOT_CANCELLED: &str = "The screenshot was cancelled"; // tr
pub const SHOT_NO_IMAGE: &str = "The screenshot service returned no usable image"; // tr

/// A source of one PNG that the desktop makes itself (the Linux portal `Screenshot` call, macOS `screencapture`): it
/// answers with the `file://` URI of the new image, or the translated reason it could not.
pub trait ScreenshotPortal {
    fn screenshot(&mut self) -> Result<String, String>;
    /// The image at `shot` has been read: a source that made a temporary file removes it here.
    fn discard(&mut self, _shot: &Path) {}
}

/// Why region screenshots are off here (`Capability::RegionScreenshot`), None when they work.
pub fn region_blocked() -> Option<&'static str> {
    match crate::platform::caps::support(crate::platform::caps::Capability::RegionScreenshot) {
        crate::platform::caps::Support::Yes => None,
        crate::platform::caps::Support::No(r) => Some(r),
    }
}

/// `file:///a/b%20c.png` to `/a/b c.png` (on Windows `file:///C:/x` to `C:/x`); None for any other scheme, a host part, or bytes that are not UTF-8.
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    if !rest.starts_with('/') {
        return None;
    }
    let b = rest.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(h, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    let path = String::from_utf8(out).ok()?;
    // a Windows file URI carries the drive after the root slash
    let drive = cfg!(windows) && path.as_bytes().get(2) == Some(&b':');
    Some(PathBuf::from(if drive { &path[1..] } else { &path[..] }))
}

/// Asks the desktop for a shot and files it in `dir` as `shot_<time>.png` (never replacing a file). The
/// image the desktop wrote stays where it is unless the source discards it; only a real PNG of a sane size is accepted.
pub fn take_via_portal(p: &mut dyn ScreenshotPortal, dir: &Path, now: SystemTime) -> Result<PathBuf, String> {
    let bad = || tr(SHOT_NO_IMAGE).into_owned();
    let src = uri_to_path(&p.screenshot()?).ok_or_else(bad)?;
    let filed = file_shot(&src, dir, now);
    p.discard(&src);
    filed
}

fn file_shot(src: &Path, dir: &Path, now: SystemTime) -> Result<PathBuf, String> {
    let bad = || tr(SHOT_NO_IMAGE).into_owned();
    let len = std::fs::metadata(src).map_err(|_| bad())?.len();
    if len == 0 || len > MAX_BYTES as u64 {
        return Err(bad());
    }
    let bytes = std::fs::read(src).map_err(|_| bad())?;
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(bad());
    }
    write_new(dir, &shot_name(now), &bytes)
}

pub fn shot_name(t: SystemTime) -> String {
    chrono::DateTime::<chrono::Local>::from(t).format("shot_%Y-%m-%d_%H-%M-%S.png").to_string()
}

/// BGRA (top-down, `w`*`h`*4 bytes) to an RGBA PNG with alpha 255; empty on a size mismatch. The buffer is
/// swizzled in place (it holds RGBA afterwards), so no second full-size copy exists.
pub fn encode_png(w: u32, h: u32, px: &mut [u8]) -> Vec<u8> {
    if w == 0 || h == 0 || px.len() as u64 != w as u64 * h as u64 * 4 {
        return Vec::new();
    }
    for p in px.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
        p[3] = 255;
    }
    let rgba = &*px;
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let ok = enc.write_header().and_then(|mut wr| wr.write_image_data(rgba)).is_ok();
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
/// to `<stem>.png.part` (not listed by the Images tab) opened with `create_new`, then is renamed without replacing. `name` must be a bare file name.
pub fn write_new(dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let stem = name.strip_suffix(".png").unwrap_or(name);
    let bare = Path::new(name).file_name().is_some_and(|n| n == std::ffi::OsStr::new(name));
    if !bare || stem.is_empty() || name.contains(':') {
        return Err(tr("bad file name").into_owned()); // tr
    }
    for k in 1..=1000u32 {
        let base = if k == 1 { stem.to_string() } else { format!("{stem} ({k})") };
        let (fin, part) = (dir.join(format!("{base}.png")), dir.join(format!("{base}.png.part")));
        if fin.exists() {
            continue;
        }
        let mut f = match std::fs::OpenOptions::new().write(true).create_new(true).open(&part) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err(tr("cannot write the screenshot").into_owned()), // tr
        };
        // the exists-check above is only a fast path: `rename_new` itself refuses an existing final name
        let done = f.write_all(bytes).and_then(|_| f.sync_all()).map_err(|e| e.kind()).and_then(|_| {
            drop(f);
            rename_new(&part, &fin).map_err(|e| e.kind())
        });
        match done {
            Ok(()) => return Ok(fin),
            Err(std::io::ErrorKind::AlreadyExists) => {
                let _ = std::fs::remove_file(&part);
                continue; // another writer took the name between the check and the rename
            }
            Err(_) => {
                let _ = std::fs::remove_file(&part);
                return Err(tr("cannot write the screenshot").into_owned()); // tr
            }
        }
    }
    Err(tr("too many files with this name").into_owned()) // tr
}

#[cfg(windows)]
mod real {
    use super::{size_ok, RectPx, TOO_BIG};
    use crate::i18n::tr;
    use std::path::Path;

    /// Renames `from` to `to` and fails with `AlreadyExists` when `to` exists (MoveFileExW without REPLACE_EXISTING).
    pub(super) fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
        use std::os::windows::ffi::OsStrExt;
        let w = |p: &Path| p.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<u16>>();
        let (a, b) = (w(from), w(to));
        // SAFETY: both buffers are NUL-terminated and outlive the call.
        unsafe { windows::Win32::Storage::FileSystem::MoveFileExW(windows::core::PCWSTR(a.as_ptr()), windows::core::PCWSTR(b.as_ptr()), windows::Win32::Storage::FileSystem::MOVE_FILE_FLAGS(0)) }
            .map_err(|e| if e.code() == windows::core::HRESULT::from_win32(183) { std::io::ErrorKind::AlreadyExists.into() } else { std::io::Error::from_raw_os_error((e.code().0 & 0xFFFF) as i32) })
    }

    /// Blits desktop rect `r` from the screen DC (BGRA, top-down). `CAPTUREBLT` includes layered windows.
    pub fn capture_rect(r: RectPx) -> Result<Vec<u8>, String> {
        use windows::Win32::Graphics::Gdi::*;
        if !size_ok(r.w, r.h) {
            return Err(tr(if r.w > 0 && r.h > 0 { TOO_BIG } else { "bad screenshot size" }).into_owned()); // tr
        }
        let n = r.w as usize * r.h as usize * 4;
        // SAFETY: every GDI object created here is released on every path; the DIB memory is copied while its bitmap is alive.
        unsafe {
            let screen = GetDC(None);
            if screen.is_invalid() {
                return Err(tr("cannot read the screen").into_owned()) // tr;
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
                    let out = blt.map(|_| std::slice::from_raw_parts(bits as *const u8, n).to_vec()).map_err(|_| tr("screen capture failed").into_owned()); // tr
                    SelectObject(mem, old);
                    let _ = DeleteObject(bmp.into());
                    out
                }
                _ => Err(tr("cannot allocate the screenshot").into_owned()) // tr,
            };
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            res
        }
    }
}

// No screen grab off Windows: `capture_rect` reports why; `rename_new` keeps the never-replace rule with a hard link.
#[cfg(not(windows))]
mod real {
    use super::RectPx;
    use crate::i18n::tr;
    use std::path::Path;

    /// Links `from` to `to` and drops `from`; fails with `AlreadyExists` when `to` exists (`hard_link` never replaces).
    pub(super) fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
        std::fs::hard_link(from, to)?;
        let _ = std::fs::remove_file(from);
        Ok(())
    }

    /// No screen grab is implemented for this operating system.
    pub fn capture_rect(_r: RectPx) -> Result<Vec<u8>, String> {
        Err(tr(crate::engine::video_input::NO_CAPTURE_BACKEND).into_owned())
    }
}

use real::rename_new;
pub use real::capture_rect;

#[cfg(test)]
mod tests {
    use super::*;

    struct FakePortal(Result<String, String>);
    impl ScreenshotPortal for FakePortal {
        fn screenshot(&mut self) -> Result<String, String> {
            self.0.clone()
        }
    }
    const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

    #[test]
    fn screenshot_returns_png_in_pictures_dir_name_pattern() {
        let pictures = tmp("pic");
        let src = pictures.join("Screenshot from 2026 12 07.png");
        let mut png = PNG_MAGIC.to_vec();
        png.extend_from_slice(&[0; 16]);
        std::fs::write(&src, &png).unwrap();
        // `file:///tmp/x` on Unix, `file:///C:/x` on Windows
        let slashed = src.to_string_lossy().replace('\\', "/").replace(' ', "%20");
        let uri = format!("file:///{}", slashed.trim_start_matches('/'));
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000);
        let got = take_via_portal(&mut FakePortal(Ok(uri.clone())), &pictures, t).unwrap();
        assert_eq!(got.parent().unwrap(), pictures);
        let name = got.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(name, shot_name(t));
        assert!(name.starts_with("shot_") && name.ends_with(".png"), "{name}");
        assert_eq!(std::fs::read(&got).unwrap(), png);
        assert!(src.exists(), "the portal's own file is left alone");
        // a second shot in the same second never replaces the first
        let again = take_via_portal(&mut FakePortal(Ok(uri)), &pictures, t).unwrap();
        assert_ne!(again, got);
        std::fs::remove_dir_all(&pictures).ok();
    }

    #[test]
    fn portal_screenshot_refuses_bad_answers() {
        let d = tmp("bad");
        let f = d.join("x.png");
        std::fs::write(&f, b"not a png").unwrap();
        let t = SystemTime::now();
        for uri in [format!("file://{}", f.display()), "https://example.com/a.png".into(), "file://host/a.png".into(), "file:///no/such.png".into()] {
            assert!(take_via_portal(&mut FakePortal(Ok(uri)), &d, t).is_err());
        }
        assert_eq!(take_via_portal(&mut FakePortal(Err("cancelled".into())), &d, t), Err("cancelled".to_string()));
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "nothing was written");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn uri_decoding() {
        assert_eq!(uri_to_path("file:///a/b%20c.png"), Some(PathBuf::from("/a/b c.png")));
        assert_eq!(uri_to_path("file:///a/%zz"), None);
        assert_eq!(uri_to_path("file:///a/%4"), None);
    }

    #[test]
    fn region_screenshot_is_disabled_with_reason() {
        // Windows grabs the rect itself; on Linux and macOS the desktop does, offered by the GPUI app
        let offered = cfg!(windows) || cfg!(all(feature = "gpui-ui", any(target_os = "linux", target_os = "macos")));
        let why = region_blocked();
        assert_eq!(why.is_none(), offered, "{why:?}");
        assert!(why.is_none_or(|r| !r.trim().is_empty()));
    }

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
        let mut bgra = bgra;
        let png = encode_png(4, 3, &mut bgra);
        let mut rd = png::Decoder::new(std::io::Cursor::new(png)).read_info().unwrap();
        let mut buf = vec![0; rd.output_buffer_size().unwrap()];
        let info = rd.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height, info.color_type), (4, 3, png::ColorType::Rgba));
        for (i, p) in buf.chunks(4).enumerate() {
            let i = i as u8;
            assert_eq!(p, [i + 2, i + 1, i, 255]);
        }
        // swizzled in place: the caller's buffer now holds the RGBA pixels, no second full-size copy
        for (i, p) in bgra.chunks(4).enumerate() {
            let i = i as u8;
            assert_eq!(p, [i + 2, i + 1, i, 255]);
        }
        assert!(encode_png(4, 3, &mut bgra[1..]).is_empty(), "size mismatch");
    }

    #[test]
    fn size_cap_is_256_mib() {
        assert!(size_ok(7680, 4320), "8K fits");
        assert!(size_ok(8192, 8192), "exactly 256 MiB");
        assert!(!size_ok(8193, 8192));
        assert!(!size_ok(16384, 16384), "1 GiB refused");
        assert!(!size_ok(0, 5) && !size_ok(40000, 5));
    }

    #[test]
    fn window_target_cases() {
        let (mon, other) = (r(0, 0, 1920, 1080), r(1920, 0, 1920, 1080));
        let w = r(100, 100, 800, 600);
        assert_eq!(window_target(false, Some(w), &[mon, other], mon), (w, false), "normal");
        let span = r(1800, 100, 400, 300);
        assert_eq!(window_target(false, Some(span), &[mon, other], mon), (span, false), "straddles two monitors");
        assert_eq!(window_target(true, Some(r(-32000, -32000, 160, 28)), &[mon], mon), (mon, true), "minimised");
        assert_eq!(window_target(true, Some(w), &[mon], mon), (mon, true), "iconic wins even with a sane rect");
        assert_eq!(window_target(false, Some(r(-32000, -32000, 800, 600)), &[mon], mon), (mon, true), "off screen");
        assert_eq!(window_target(false, None, &[mon], mon), (mon, true), "no rect");
    }

    #[test]
    fn rename_never_replaces() {
        let d = tmp("rename");
        std::fs::write(d.join("x.png"), b"keep").unwrap();
        std::fs::write(d.join("x.png.part"), b"new").unwrap();
        let e = rename_new(&d.join("x.png.part"), &d.join("x.png")).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(d.join("x.png")).unwrap(), b"keep");
        std::fs::write(d.join("y.png.part"), b"new").unwrap();
        rename_new(&d.join("y.png.part"), &d.join("y.png")).unwrap();
        assert_eq!(std::fs::read(d.join("y.png")).unwrap(), b"new");
    }

    #[test]
    fn leftover_part_is_not_listed_as_an_image() {
        let d = tmp("scan");
        std::fs::write(d.join("a.png.part"), b"x").unwrap();
        std::fs::write(d.join("b.png"), b"x").unwrap();
        let names: Vec<_> = crate::videos::scan_kind(&d, crate::videos::MediaKind::Image).into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["b.png"]);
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
        std::fs::write(d.join("a (2).png.part"), b"sentinel").unwrap();
        let p = write_new(&d, "a.png", b"new").unwrap();
        assert_eq!(p, d.join("a (3).png"));
        assert_eq!(std::fs::read(d.join("a.png")).unwrap(), b"keep");
        assert_eq!(std::fs::read(d.join("a (2).png.part")).unwrap(), b"sentinel", "a part file is never overwritten");
        assert_eq!(std::fs::read(&p).unwrap(), b"new");
        assert!(!d.join("a (3).png.part").exists());
        assert_eq!(write_new(&d, "b.png", b"x").unwrap(), d.join("b.png"));
        for bad in ["../x.png", "C:x.png", "", ".png", "a/b.png"] {
            assert!(write_new(&d, bad, b"x").is_err(), "{bad}");
        }
        // a backslash separates path components on Windows only; on unix it is an ordinary file-name character
        #[cfg(windows)]
        assert!(write_new(&d, "..\\x.png", b"x").is_err());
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

    #[cfg(windows)]
    #[test]
    #[ignore = "reads the real screen"]
    fn real_bitblt_primary() {
        let px = capture_rect(r(0, 0, 64, 64)).unwrap();
        assert_eq!(px.len(), 64 * 64 * 4);
    }
}
