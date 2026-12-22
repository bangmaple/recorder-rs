//! Game art: local Steam library-cache lookup, a confined file reader, bounded decode, a byte-budget LRU for
//! textures and the exe icon. Every file name, path and image byte here is untrusted (any local process can write
//! the Steam cache, the art folder and `library.json`).
use super::sys::{Hive, Sys, MAX_LIST};
use std::io::Cursor;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKind {
    Jpeg,
    Png,
}

/// Per-side cap. Steam's real hero art is 3840 wide, so the side cannot be lowered until a square MAX_DIM image fits
/// `MAX_ALLOC`; the decode also refuses any image whose RGBA pixels (`w * h * 4`) exceed `MAX_ALLOC`, so what passes
/// the checks always fits the decoder's allocation budget.
pub const MAX_DIM: u32 = 4096;
pub const TILE_W: u32 = 240;
pub const TILE_H: u32 = 360;
pub const TEXTURE_BUDGET: usize = 52_000_000;
/// Largest image file that is read or decoded.
pub const MAX_IMAGE: u64 = 8_388_608;
/// Entries looked at per directory.
const LIST_CAP: usize = 64;
/// Decoder allocation budget; see `MAX_DIM`.
const MAX_ALLOC: u64 = 32 << 20;

pub fn sniff(b: &[u8]) -> Option<ImageKind> {
    if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(ImageKind::Jpeg)
    } else if b.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some(ImageKind::Png)
    } else {
        None
    }
}

fn is_hex40(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn hashed_image(n: &str) -> bool {
    n.strip_suffix(".jpg").or_else(|| n.strip_suffix(".png")).is_some_and(is_hex40)
}

/// Pixel size from the file header only (no pixel allocation).
pub fn header_dims(bytes: &[u8]) -> Option<(u32, u32)> {
    match sniff(bytes)? {
        // read straight from IHDR: a decoder only reports the size once it has seen pixel data
        ImageKind::Png => {
            let ihdr = bytes.get(12..24).filter(|h| &h[..4] == b"IHDR")?;
            Some((u32::from_be_bytes(ihdr[4..8].try_into().ok()?), u32::from_be_bytes(ihdr[8..12].try_into().ok()?)))
        }
        ImageKind::Jpeg => image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?.into_dimensions().ok(),
    }
}

const POSTER_NAMES: [&str; 2] = ["library_600x900_2x.jpg", "library_600x900.jpg"];
const HERO_NAME: &str = "library_hero.jpg";
/// Last resort for both the poster (cover-cropped) and the hero.
const HEADER_NAME: &str = "header.jpg";
/// Hashed files whose header is looked at, and how many bytes of each.
const HASHED_CANDIDATES: usize = 8;
pub const HEAD_BYTES: usize = 64 << 10;

fn has_name(ents: &[(String, bool)], name: &str) -> Option<String> {
    ents.iter().find(|(n, d)| !d && n.eq_ignore_ascii_case(name)).map(|(n, _)| n.clone())
}

fn wanted_name(n: &str) -> bool {
    POSTER_NAMES.iter().chain([&HERO_NAME, &HEADER_NAME]).any(|w| n.eq_ignore_ascii_case(w))
}

/// Poster and hero from `<steam>\appcache\librarycache`, trying in order: named files in `<appid>\`, the same names
/// inside `<appid>\<40 hex>\`, the legacy flat `<appid>_library_*.jpg`, then hashed files picked by aspect ratio, then `header.jpg` for whatever is still missing.
/// Only paths are returned; nothing is read except headers for the last step.
pub fn local_steam_art(sys: &dyn Sys, steam_root: &Path, appid: &str) -> (Option<PathBuf>, Option<PathBuf>) {
    if !appid.bytes().all(|b| b.is_ascii_digit()) || appid.is_empty() || appid.len() > 10 {
        return (None, None);
    }
    let root = steam_root.join("appcache").join("librarycache");
    let dir = root.join(appid);
    let ents = sys.list_matching(&dir, &|n, d| if d { is_hex40(n) } else { wanted_name(n) || hashed_image(n) }, LIST_CAP);
    let (mut poster, mut hero, mut header): (Option<PathBuf>, Option<PathBuf>, Option<PathBuf>) = (None, None, None);
    let take = |from: &Path, e: &[(String, bool)], poster: &mut Option<PathBuf>, hero: &mut Option<PathBuf>, header: &mut Option<PathBuf>| {
        if header.is_none() {
            *header = has_name(e, HEADER_NAME).map(|n| from.join(n));
        }
        if poster.is_none() {
            *poster = POSTER_NAMES.iter().find_map(|w| has_name(e, w)).map(|n| from.join(n));
        }
        if hero.is_none() {
            *hero = has_name(e, HERO_NAME).map(|n| from.join(n));
        }
    };
    take(&dir, &ents, &mut poster, &mut hero, &mut header);
    for (sub, _) in ents.iter().filter(|(_, d)| *d) {
        if poster.is_some() && hero.is_some() {
            break;
        }
        let sd = dir.join(sub);
        let inner = sys.list_matching(&sd, &|n, d| !d && wanted_name(n), LIST_CAP);
        take(&sd, &inner, &mut poster, &mut hero, &mut header);
    }
    if poster.is_none() || hero.is_none() {
        let pre = format!("{appid}_");
        let flat = sys.list_matching(&root, &|n, d| !d && n.len() > pre.len() && n[..pre.len()].eq_ignore_ascii_case(&pre) && wanted_name(&n[pre.len()..]), 8);
        let strip = |names: &[&str]| names.iter().find_map(|w| flat.iter().find(|(n, _)| n[pre.len()..].eq_ignore_ascii_case(w)).map(|(n, _)| root.join(n)));
        poster = poster.or_else(|| strip(&POSTER_NAMES));
        hero = hero.or_else(|| strip(&[HERO_NAME]));
        header = header.or_else(|| strip(&[HEADER_NAME]));
    }
    if poster.is_none() || hero.is_none() {
        // headers only, of a few files: a hostile folder of big hashed files costs a few 64 KB reads
        for (n, _) in ents.iter().filter(|(n, d)| !d && hashed_image(n)).take(HASHED_CANDIDATES) {
            if poster.is_some() && hero.is_some() {
                break;
            }
            let p = dir.join(n);
            let Some((w, h)) = sys.read_head(&p, HEAD_BYTES).and_then(|b| header_dims(&b)) else { continue };
            if poster.is_none() && u64::from(w) * 3 == u64::from(h) * 2 && h >= 600 {
                poster = Some(p);
            } else if hero.is_none() && w >= 1280 && u64::from(w) * 10 >= u64::from(h) * 28 {
                hero = Some(p);
            }
        }
    }
    (poster.or_else(|| header.clone()), hero.or(header))
}

/// Decode a JPEG or PNG and cover-crop it to `w x h` (RGBA8). Refuses oversize input, non-images and images over
/// `MAX_DIM` per side before any pixel is allocated; the decoder also runs under an allocation limit. Error texts
/// are fixed.
pub fn decode_scaled(bytes: &[u8], w: u32, h: u32) -> Result<(u32, u32, Vec<u8>), String> {
    if bytes.len() as u64 > MAX_IMAGE {
        return Err("image file too large".into());
    }
    let (iw, ih) = header_dims(bytes).ok_or("not a supported image")?;
    if iw == 0 || ih == 0 || iw > MAX_DIM || ih > MAX_DIM || u64::from(iw) * u64::from(ih) * 4 > MAX_ALLOC {
        return Err("image dimensions too large".into());
    }
    let mut r = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().map_err(|_| "not a supported image")?;
    let mut limits = image::Limits::no_limits();
    limits.max_image_width = Some(MAX_DIM);
    limits.max_image_height = Some(MAX_DIM);
    limits.max_alloc = Some(MAX_ALLOC);
    r.limits(limits);
    let img = r.decode().map_err(|_| "image could not be decoded")?;
    let out = img.resize_to_fill(w, h, image::imageops::FilterType::Triangle).to_rgba8();
    Ok((out.width(), out.height(), out.into_raw()))
}

/// Remote drives are never opened (an SMB connect leaks credentials and can hang).
pub fn drive_type_is_remote(t: u32) -> bool {
    t == 4
}

#[cfg(windows)]
fn drive_remote(path: &str) -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    let b = path.as_bytes();
    if b.len() < 2 || !b[0].is_ascii_alphabetic() || b[1] != b':' {
        return true; // not a drive path: refuse
    }
    let root: Vec<u16> = format!("{}:\\", b[0] as char).encode_utf16().chain(Some(0)).collect();
    drive_type_is_remote(unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) })
}

/// Final path of an open handle, `\\?\` prefix removed. None for UNC or anything unreadable.
#[cfg(windows)]
fn final_path(h: windows::Win32::Foundation::HANDLE) -> Option<String> {
    use windows::Win32::Storage::FileSystem::{GetFinalPathNameByHandleW, FILE_NAME_NORMALIZED};
    let mut buf = vec![0u16; 2048];
    let n = unsafe { GetFinalPathNameByHandleW(h, &mut buf, FILE_NAME_NORMALIZED) } as usize;
    if n == 0 || n >= buf.len() {
        return None;
    }
    let s = String::from_utf16(&buf[..n]).ok()?;
    let s = s.strip_prefix("\\\\?\\")?;
    (!s.starts_with("UNC\\")).then(|| s.to_string())
}

#[cfg(windows)]
fn canonical_dir(dir: &Path) -> Option<String> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let f = std::fs::OpenOptions::new().access_mode(0).share_mode(7).custom_flags(BACKUP_SEMANTICS).open(dir).ok()?;
    let p = final_path(windows::Win32::Foundation::HANDLE(f.as_raw_handle()))?;
    (!drive_remote(&p)).then_some(p)
}

#[cfg(windows)]
fn inside(path: &str, root: &str) -> bool {
    let (p, r) = (path.to_lowercase(), root.trim_end_matches('\\').to_lowercase());
    p.len() > r.len() + 1 && p.starts_with(&r) && p.as_bytes()[r.len()] == b'\\'
}

/// Opens a file only when, resolved by the open handle, it is a plain file below one of `roots` (also resolved by
/// handle). Refuses UNC and device paths, `..`, remote drives, reparse points (symlink, junction as the file itself)
/// and anything whose final path is elsewhere (a planted junction or symlinked folder). Returns the checked handle
/// and its final path; `share` is the sharing mode it was opened with (1 = others may only read, so the file and its
/// folders cannot be renamed or replaced while the handle lives).
#[cfg(windows)]
fn open_confined(path: &Path, roots: &[PathBuf], max: u64, share: u32) -> Option<(std::fs::File, PathBuf)> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT};
    let lexical = super::safe_dir(&path.to_string_lossy())?;
    if drive_remote(&lexical.to_string_lossy()) {
        return None;
    }
    let f = std::fs::OpenOptions::new().read(true).share_mode(share).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(&lexical).ok()?;
    let h = windows::Win32::Foundation::HANDLE(f.as_raw_handle());
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(h, &mut info) }.ok()?;
    if info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
        return None;
    }
    if (u64::from(info.nFileSizeHigh) << 32 | u64::from(info.nFileSizeLow)) > max {
        return None;
    }
    let fin = final_path(h)?;
    if drive_remote(&fin) || !roots.iter().filter_map(|r| canonical_dir(r)).any(|r| inside(&fin, &r)) {
        return None;
    }
    Some((f, PathBuf::from(fin)))
}
/// Off Windows nothing is ever confined-readable: the game library is Windows-only and its paths are drive paths,
/// so every open is refused (never a fall back to a plain open).
#[cfg(not(windows))]
fn open_confined(_path: &Path, _roots: &[PathBuf], _max: u64, _share: u32) -> Option<(std::fs::File, PathBuf)> {
    None
}

/// Reads an image file confined like `open_confined`, from the same handle that was checked, capped at `max` bytes.
pub fn read_confined(path: &Path, roots: &[PathBuf], max: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let (f, _) = open_confined(path, roots, max, 7)?;
    let mut buf = Vec::new();
    f.take(max.saturating_add(1)).read_to_end(&mut buf).ok()?;
    (buf.len() as u64 <= max).then_some(buf)
}

/// The first `n` bytes of a confined file of any size (enough for an image header).
pub fn read_head_confined(path: &Path, roots: &[PathBuf], n: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let (f, _) = open_confined(path, roots, u64::MAX, 7)?;
    let mut buf = Vec::new();
    f.take(n as u64).read_to_end(&mut buf).ok()?;
    Some(buf)
}

/// `install_dir\name` when `name` is a bare `*.exe` file name (an absolute name would replace the folder in a join).
pub fn exe_path(install_dir: &Path, name: &str) -> Option<PathBuf> {
    super::exe_name_ok(name).then(|| install_dir.join(name))
}

/// `Sys` for the art lookup on the real machine: directory names come from the file system, but every file read
/// goes through `read_confined`, so a planted link or UNC path is never opened.
pub struct ConfinedSys {
    pub roots: Vec<PathBuf>,
}

impl Sys for ConfinedSys {
    fn read(&self, path: &Path, max: u64) -> Option<Vec<u8>> {
        read_confined(path, &self.roots, max)
    }
    fn read_head(&self, path: &Path, n: usize) -> Option<Vec<u8>> {
        read_head_confined(path, &self.roots, n)
    }
    fn list(&self, dir: &Path) -> Vec<(String, bool)> {
        super::sys::RealSys.list(dir)
    }
    fn list_matching(&self, dir: &Path, keep: &dyn Fn(&str, bool) -> bool, limit: usize) -> Vec<(String, bool)> {
        super::sys::RealSys.list_matching(dir, keep, limit.min(MAX_LIST))
    }
    fn reg(&self, hive: Hive, key: &str, value: &str) -> Option<String> {
        super::sys::RealSys.reg(hive, key, value)
    }
    fn env(&self, name: &str) -> Option<String> {
        super::sys::RealSys.env(name)
    }
}

/// Least-recently-used map bounded by a byte budget (not an entry count): decoded textures cost width*height*4.
pub struct ByteLru<K, V> {
    budget: usize,
    bytes: usize,
    /// oldest first
    items: Vec<(K, V, usize)>,
}

impl<K: PartialEq, V> ByteLru<K, V> {
    pub fn new(budget: usize) -> Self {
        ByteLru { budget, bytes: 0, items: Vec::new() }
    }
    /// An entry larger than the whole budget is not kept. Returns the values that are no longer (or never were) held.
    pub fn insert(&mut self, k: K, v: V, bytes: usize) -> Vec<V> {
        let mut gone = Vec::new();
        if let Some(i) = self.items.iter().position(|e| e.0 == k) {
            let old = self.items.remove(i);
            self.bytes -= old.2;
            gone.push(old.1);
        }
        if bytes > self.budget {
            gone.push(v);
            return gone;
        }
        self.items.push((k, v, bytes));
        self.bytes += bytes;
        while self.bytes > self.budget {
            let old = self.items.remove(0);
            self.bytes -= old.2;
            gone.push(old.1);
        }
        gone
    }
    pub fn get(&mut self, k: &K) -> Option<&V> {
        let i = self.items.iter().position(|e| &e.0 == k)?;
        let e = self.items.remove(i);
        self.items.push(e);
        self.items.last().map(|e| &e.1)
    }
    /// Keeps the entries whose key `keep` accepts; returns the dropped values.
    pub fn retain(&mut self, keep: impl Fn(&K) -> bool) -> Vec<V> {
        let (kept, gone): (Vec<_>, Vec<_>) = std::mem::take(&mut self.items).into_iter().partition(|e| keep(&e.0));
        self.items = kept;
        self.bytes = self.items.iter().map(|e| e.2).sum();
        gone.into_iter().map(|e| e.1).collect()
    }
    pub fn bytes(&self) -> usize {
        self.bytes
    }
    pub fn len(&self) -> usize {
        self.items.len()
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Icon of an exe as RGBA8, `size x size` when Windows can supply that size. The exe (a plain file below `roots`,
/// see `open_confined`) is only parsed for its icon resource, never run. It stays open without write/delete sharing
/// while the icon is extracted from its resolved path, so it cannot be swapped between the check and the extraction.
#[cfg(windows)]
pub fn exe_icon_rgba(exe: &Path, roots: &[PathBuf], size: u32) -> Option<(u32, u32, Vec<u8>)> {
    use windows::Win32::Graphics::Gdi::{CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS};
    use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, PrivateExtractIconsW, HICON, ICONINFO};
    if !exe.file_name().and_then(|n| n.to_str()).is_some_and(super::exe_name_ok) {
        return None;
    }
    let (_held, p) = open_confined(exe, roots, u64::MAX, 1)?;
    let mut wide = [0u16; 260];
    let units: Vec<u16> = p.to_string_lossy().encode_utf16().collect();
    if units.len() >= wide.len() || size == 0 || size > 256 {
        return None;
    }
    wide[..units.len()].copy_from_slice(&units);
    let mut icons = [HICON::default()];
    let n = unsafe { PrivateExtractIconsW(&wide, 0, size as i32, size as i32, Some(&mut icons), None, 0) };
    if n == 0 || icons[0].is_invalid() {
        return None;
    }
    let out = unsafe {
        let mut ii = ICONINFO::default();
        let mut result = None;
        if GetIconInfo(icons[0], &mut ii).is_ok() {
            let mut bm = BITMAP::default();
            if GetObjectW(ii.hbmColor.into(), std::mem::size_of::<BITMAP>() as i32, Some((&mut bm as *mut BITMAP).cast())) != 0 && bm.bmWidth > 0 && bm.bmHeight > 0 && bm.bmWidth <= 256 && bm.bmHeight <= 256 {
                let (w, h) = (bm.bmWidth as u32, bm.bmHeight as u32);
                let mut bi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w as i32, biHeight: -(h as i32), biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() }, ..Default::default() };
                let mut px = vec![0u8; (w * h * 4) as usize];
                let dc = CreateCompatibleDC(None);
                if GetDIBits(dc, ii.hbmColor, 0, h, Some(px.as_mut_ptr().cast()), &mut bi, DIB_RGB_COLORS) != 0 {
                    // BGRA -> RGBA; an icon without an alpha channel comes back all-zero alpha: make it opaque
                    let opaque = px.chunks_exact(4).all(|c| c[3] == 0);
                    for c in px.chunks_exact_mut(4) {
                        c.swap(0, 2);
                        if opaque {
                            c[3] = 255;
                        }
                    }
                    result = Some((w, h, px));
                }
                let _ = DeleteDC(dc);
            }
            let _ = DeleteObject(ii.hbmColor.into());
            let _ = DeleteObject(ii.hbmMask.into());
        }
        let _ = DestroyIcon(icons[0]);
        result
    };
    out
}
/// No icon extraction off Windows.
#[cfg(not(windows))]
pub fn exe_icon_rgba(_exe: &Path, _roots: &[PathBuf], _size: u32) -> Option<(u32, u32, Vec<u8>)> {
    None
}

#[cfg(test)]
#[path = "art_tests.rs"]
mod tests;
