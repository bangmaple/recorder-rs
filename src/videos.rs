use crate::editor::probe::{probe, MediaInfo};
use chrono::{DateTime, Local};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Debug, PartialEq)]
pub struct VideoEntry {
    pub path: PathBuf,
    pub name: String,
    pub size_bytes: u64,
    pub modified: SystemTime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortBy {
    Date,
    Name,
    Size,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Video,
    Image,
    Audio,
}

/// Extensions listed for a kind (lower case).
pub fn exts(k: MediaKind) -> &'static [&'static str] {
    match k {
        MediaKind::Video => &["mp4"],
        MediaKind::Image => &["png"],
        MediaKind::Audio => &["m4a"],
    }
}

/// Regular `.mp4` files directly inside `dir` (not recursive). Missing or unreadable dir gives an empty Vec.
/// Symlinked mp4 files are not listed: `DirEntry::metadata` does not follow links, so they are not regular files.
pub fn scan(dir: &Path) -> Vec<VideoEntry> {
    scan_kind(dir, MediaKind::Video)
}

/// `scan` for any kind. shortcut: `.part.<ext>` is a file still being written (or left by a killed app); it is
/// not listed and nothing cleans it up. Upgrade when a "recover/clean up" action exists.
pub fn scan_kind(dir: &Path, k: MediaKind) -> Vec<VideoEntry> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    read.filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let ext = path.extension().and_then(|e| e.to_str())?.to_ascii_lowercase();
            let is_part = entry.file_name().to_string_lossy().to_ascii_lowercase().ends_with(&format!(".part.{ext}"));
            if !exts(k).contains(&ext.as_str()) || is_part {
                return None;
            }
            let meta = entry.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            Some(VideoEntry {
                name: entry.file_name().to_string_lossy().into_owned(),
                path,
                size_bytes: meta.len(),
                modified: meta.modified().ok()?,
            })
        })
        .collect()
}

#[cfg(windows)]
mod real {
    use std::{fs, io, path::Path};

    pub(super) fn open_link_itself(path: &Path) -> io::Result<fs::File> {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(0x0020_0000) // FILE_FLAG_OPEN_REPARSE_POINT
            .open(path)
    }
}

#[cfg(not(windows))]
mod real {
    use std::{fs, io, path::Path};

    /// `O_NOFOLLOW`: a symlink as the last component fails to open instead of opening its target.
    pub(super) fn open_link_itself(path: &Path) -> io::Result<fs::File> {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path)
    }
}

fn unreadable<E>(_: E) -> String {
    crate::i18n::tr("cannot read the image").into_owned() // tr
}

const PREVIEW_MAX_DIM: u32 = 4096;
const PREVIEW_MAX_BYTES: u64 = 8 << 20;

/// Decodes a PNG to RGBA8, downscaled (nearest) so the longer side is at most `max_side`. Refuses files over 8 MiB
/// and images over 4096x4096 before any pixel buffer is allocated. Call off the UI thread.
pub fn decode_preview(path: &Path, max_side: u32) -> Result<(u32, u32, Vec<u8>), String> {
    // open the link itself (not its target), then check the handle: a symlink or junction is not a regular file
    let f = real::open_link_itself(path).map_err(unreadable)?;
    let meta = f.metadata().map_err(unreadable)?;
    if !meta.is_file() {
        return Err(crate::i18n::tr("cannot read the image").into_owned()); // tr
    }
    if meta.len() > PREVIEW_MAX_BYTES {
        return Err(crate::i18n::tr("image too large").into_owned()); // tr
    }
    let mut dec = png::Decoder::new(std::io::BufReader::new(f));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = dec.read_info().map_err(unreadable)?;
    let (w, h) = (r.info().width, r.info().height);
    if w == 0 || h == 0 || w > PREVIEW_MAX_DIM || h > PREVIEW_MAX_DIM {
        return Err(crate::i18n::tr("image too large").into_owned()); // tr
    }
    let mut buf = vec![0u8; r.output_buffer_size().ok_or_else(|| crate::i18n::tr("image too large").into_owned())?]; // tr
    let fr = r.next_frame(&mut buf).map_err(unreadable)?;
    let n = match fr.color_type {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => return Err(crate::i18n::tr("cannot read the image").into_owned()), // tr
    };
    let (ow, oh) = if w.max(h) > max_side {
        let sc = max_side.max(1) as f64 / w.max(h) as f64;
        (((w as f64 * sc).round() as u32).max(1), ((h as f64 * sc).round() as u32).max(1))
    } else {
        (w, h)
    };
    let mut out = Vec::with_capacity(ow as usize * oh as usize * 4);
    for y in 0..oh {
        let sy = (y as u64 * h as u64 / oh as u64) as usize;
        for x in 0..ow {
            let sx = (x as u64 * w as u64 / ow as u64) as usize;
            let p = &buf[(sy * w as usize + sx) * n..][..n];
            out.extend_from_slice(&match n {
                1 => [p[0], p[0], p[0], 255],
                2 => [p[0], p[0], p[0], p[1]],
                3 => [p[0], p[1], p[2], 255],
                _ => [p[0], p[1], p[2], p[3]],
            });
        }
    }
    Ok((ow, oh, out))
}

pub fn sort(entries: &mut [VideoEntry], by: SortBy) {
    entries.sort_by(|a, b| {
        let by_name = a.name.to_lowercase().cmp(&b.name.to_lowercase());
        match by {
            SortBy::Date => b.modified.cmp(&a.modified).then(by_name),
            SortBy::Name => by_name,
            SortBy::Size => b.size_bytes.cmp(&a.size_bytes).then(by_name),
        }
    });
}

/// 1024-based; one decimal from KB up. Rounds into the next unit when the tenth reaches 1024.
pub fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while (value * 10.0).round() >= 10240.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{:.1} {}", value, UNITS[unit])
}

/// Local time as `YYYY-MM-DD HH:MM` (always 16 chars for years 1000-9999).
pub fn format_date(t: SystemTime) -> String {
    DateTime::<Local>::from(t).format("%Y-%m-%d %H:%M").to_string()
}

/// What this system calls the place a deleted file goes.
pub const BIN: &str = if cfg!(windows) { "Recycle Bin" } else { "Trash" }; // tr

#[cfg(windows)]
pub const NO_BIN: &str = "The Recycle Bin is missing, off or too small for this file; the recording was not deleted"; // tr
#[cfg(not(windows))]
pub const NO_BIN: &str = "This volume has no Trash; the recording was not deleted"; // tr

/// The one delete of both apps, the Videos tabs and agents alike. Where the volume has no trash (a share, a removable
/// drive) the `trash` crate would delete for good without a word, so it is refused there.
pub fn delete_to_trash(path: &Path) -> Result<(), String> {
    if !crate::control::volume::has_recycle_bin(path) {
        return Err(NO_BIN.to_string());
    }
    trash::delete(path).map_err(|e| crate::i18n::trf("cannot move {0} to the trash: {1}", &[&path.display(), &e]))
}

/// `(name, size, date)` strings of a list row.
pub fn row_strings(e: &VideoEntry) -> (String, String, String) {
    (e.name.clone(), format_size(e.size_bytes), format_date(e.modified))
}

fn format_fps(fps: f64) -> String {
    if (fps - fps.round()).abs() < 0.005 { format!("{}", fps.round()) } else { format!("{fps:.2}") }
}

/// Details badges of the selected video: size, fps, video codec, audio codec (if any), `h:mm:ss`, `x.x Mbps` (if known).
pub fn details_badges(i: &MediaInfo) -> Vec<String> {
    let secs = i.duration_s.max(0.0).round() as u64;
    let mut v = vec![format!("{}\u{d7}{}", i.width, i.height), format!("{} fps", format_fps(i.fps)), i.vcodec.clone()];
    v.extend(i.acodec.clone());
    v.push(format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60));
    v.extend(i.bit_rate.map(|b| format!("{:.1} Mbps", b as f64 / 1e6)));
    v
}

/// Runs a probe; a panic counts as a failed probe (no badges), so the caller still gets its completion and frees its slot.
pub fn guard_probe<T>(probe: impl FnOnce() -> Option<T>) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(probe)).unwrap_or(None)
}

/// Probes `path` on a worker thread and calls `done(path, badges)` there; `None` when the probe failed (no badges shown).
/// False when the thread could not start (`done` never runs).
pub fn probe_badges_async(path: PathBuf, done: impl FnOnce(PathBuf, Option<Vec<String>>) + Send + 'static) -> bool {
    probe_badges_with(probe, path, done)
}

/// `probe_badges_async` with the probe injected (tests); a panic in it still ends in `done(path, None)`.
fn probe_badges_with(
    probe_fn: impl FnOnce(&Path) -> Result<MediaInfo, String> + Send + 'static,
    path: PathBuf,
    done: impl FnOnce(PathBuf, Option<Vec<String>>) + Send + 'static,
) -> bool {
    std::thread::Builder::new()
        .name("probe".into())
        .spawn(move || {
            let badges = guard_probe(|| probe_fn(&path).ok().map(|i| details_badges(&i)));
            done(path, badges);
        })
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant, SystemTime};

    #[test]
    fn guard_probe_turns_a_panic_into_no_badges_and_passes_results_through() {
        assert_eq!(guard_probe::<Vec<String>>(|| panic!("ffprobe blew up")), None);
        assert_eq!(guard_probe(|| Some(vec!["a".to_string()])), Some(vec!["a".to_string()]));
        assert_eq!(guard_probe::<Vec<String>>(|| None), None);
    }

    #[test]
    fn a_panicking_probe_still_completes_and_frees_the_probe_slot() {
        use crate::videos_state::ProbeSlot;
        use std::sync::{mpsc, Arc, Mutex};
        let slot = Arc::new(Mutex::new(ProbeSlot::<u32>::default()));
        assert_eq!(slot.lock().unwrap().request(1), Some(1)); // the probe starts: slot busy
        let (tx, rx) = mpsc::channel();
        let s = slot.clone();
        let started = probe_badges_with(
            |_| -> Result<MediaInfo, String> { panic!("ffprobe blew up") },
            PathBuf::from("a.mp4"),
            move |_, badges| {
                // what the UI completion does first: free the slot
                let next = s.lock().unwrap().finish();
                let _ = tx.send((badges, next));
            },
        );
        assert!(started);
        let (badges, next) = rx.recv_timeout(Duration::from_secs(5)).expect("done ran despite the panic");
        assert_eq!((badges, next), (None, None));
        assert_eq!(slot.lock().unwrap().request(2), Some(2), "slot is free again");
    }

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let n = NEXT.fetch_add(1, Ordering::SeqCst);
            let dir = std::env::temp_dir().join(format!("videos-test-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp dir");
            TempDir(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_file(dir: &Path, name: &str, size: usize, modified: Option<SystemTime>) {
        let path = dir.join(name);
        fs::write(&path, vec![0u8; size]).expect("write file");
        if let Some(t) = modified {
            fs::File::options()
                .write(true)
                .open(&path)
                .expect("open for mtime")
                .set_modified(t)
                .expect("set mtime");
        }
    }

    #[test]
    fn scan_only_mp4_non_recursive() {
        let tmp = TempDir::new();
        let dir = tmp.path();
        for name in ["a.mp4", "B.MP4", "c.txt", "d.mp4.part", "e.tmp", "f.part.mp4", "G.PART.MP4"] {
            write_file(dir, name, 4, None);
        }
        fs::create_dir(dir.join("sub")).expect("mkdir sub");
        write_file(&dir.join("sub"), "nested.mp4", 4, None);
        fs::create_dir(dir.join("folder.mp4")).expect("mkdir folder.mp4");

        let mut names: Vec<String> = scan(dir).into_iter().map(|e| e.name).collect();
        names.sort();
        assert_eq!(names, ["B.MP4", "a.mp4"]);
    }

    #[test]
    fn scan_missing_dir_is_empty() {
        let tmp = TempDir::new();
        assert!(scan(&tmp.path().join("does-not-exist")).is_empty());
    }

    #[test]
    fn scan_1000_files_fast() {
        let tmp = TempDir::new();
        for i in 0..1000 {
            write_file(tmp.path(), &format!("clip-{i:04}.mp4"), 1, None);
        }
        // best of 3: one slow scan (cold cache, antivirus) must not fail the bound
        let (mut found, mut elapsed) = (Vec::new(), Duration::MAX);
        for _ in 0..3 {
            let start = Instant::now();
            found = scan(tmp.path());
            elapsed = elapsed.min(start.elapsed());
        }
        assert_eq!(found.len(), 1000);
        assert!(elapsed < Duration::from_millis(200), "scan took {elapsed:?}");
    }

    #[test]
    fn sort_orders() {
        let tmp = TempDir::new();
        let dir = tmp.path();
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        write_file(dir, "beta.mp4", 100, Some(t0));
        write_file(dir, "Alpha.mp4", 100, Some(t0));
        write_file(dir, "Zeta.mp4", 1, Some(t0));
        write_file(dir, "gamma.mp4", 500, Some(t0 + Duration::from_secs(60)));
        write_file(dir, "delta.mp4", 10, Some(t0 - Duration::from_secs(60)));

        let order = |by: SortBy| {
            let mut v = scan(dir);
            sort(&mut v, by);
            v.into_iter().map(|e| e.name).collect::<Vec<_>>()
        };
        // Date: newest first; equal mtimes tie-break by name (case-insensitive).
        assert_eq!(order(SortBy::Date), ["gamma.mp4", "Alpha.mp4", "beta.mp4", "Zeta.mp4", "delta.mp4"]);
        // Name: case-insensitive ascending ("beta" before "Zeta").
        assert_eq!(order(SortBy::Name), ["Alpha.mp4", "beta.mp4", "delta.mp4", "gamma.mp4", "Zeta.mp4"]);
        // Size: largest first; equal sizes tie-break by name.
        assert_eq!(order(SortBy::Size), ["gamma.mp4", "Alpha.mp4", "beta.mp4", "delta.mp4", "Zeta.mp4"]);
    }

    #[test]
    fn format_size_table() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(812), "812 B");
        assert_eq!(format_size(1023), "1023 B");
        assert_eq!(format_size(1024), "1.0 KB");
        assert_eq!(format_size(1434), "1.4 KB");
        assert_eq!(format_size(1_048_535), "1.0 MB");
        assert_eq!(format_size(3_040_870), "2.9 MB");
        assert_eq!(format_size(1_288_490_189), "1.2 GB");
        assert_eq!(format_size(1_048_576), "1.0 MB");
        assert_eq!(format_size(1_073_741_824), "1.0 GB");
        assert!(format_size(u64::MAX).ends_with(" PB"), "u64::MAX must not panic and stays in the largest unit");
    }

    #[test]
    fn format_date_shape() {
        let s = format_date(SystemTime::now());
        let b = s.as_bytes();
        assert_eq!(b.len(), 16, "got {s:?}");
        assert!(b[4] == b'-' && b[7] == b'-' && b[10] == b' ' && b[13] == b':', "got {s:?}");
    }

    #[cfg(windows)]
    #[test]
    fn delete_to_trash_moves_file() {
        let tmp = TempDir::new();
        let file = tmp.path().join("trash-me.mp4");
        fs::write(&file, b"x").expect("write file");
        match delete_to_trash(&file) {
            Ok(()) => assert!(!file.exists(), "file still present after Ok"),
            // no usable trash backend (no Recycle Bin, headless session): the environment, not the code, is at fault
            Err(e) => {
                println!("note: skipping trash assertion, trash backend error: {e}");
                assert!(file.exists(), "failed delete must leave the file in place");
            }
        }
    }

    /// Unix: the user's data dir is pointed at a scratch dir (the file lives inside it, so same volume), never the
    /// real home trash. The env var is process-wide: only this test sets it, and it restores the old value.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn delete_to_trash_moves_file() {
        let tmp = TempDir::new();
        let xdg = tmp.path().join("xdg");
        fs::create_dir_all(&xdg).expect("xdg dir");
        let file = tmp.path().join("trash-me.mp4");
        fs::write(&file, b"x").expect("write file");
        let old = std::env::var_os("XDG_DATA_HOME");
        std::env::set_var("XDG_DATA_HOME", &xdg);
        let r = delete_to_trash(&file);
        match old {
            Some(v) => std::env::set_var("XDG_DATA_HOME", v),
            None => std::env::remove_var("XDG_DATA_HOME"),
        }
        if let Err(e) = r {
            println!("note: skipping trash assertion, trash backend error: {e}");
            assert!(file.exists(), "failed delete must leave the file in place");
            return;
        }
        assert!(!file.exists(), "file still present after Ok");
        let trashed = xdg.join("Trash").join("files").join("trash-me.mp4");
        assert!(trashed.exists(), "file not in the scratch trash at {}", trashed.display());
        assert_eq!(fs::read(&trashed).expect("read trashed"), b"x", "content survives the move");
    }

    /// A volume with no trash (here another tmpfs, with no `.Trash-<uid>`) is refused: the file is neither deleted nor
    /// moved. On Windows the same check refuses shares and removable drives (`control::volume`).
    #[cfg(target_os = "linux")]
    #[test]
    fn delete_refuses_a_volume_without_a_trash() {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: getuid has no failure mode and no arguments.
        let uid = unsafe { libc::getuid() };
        if Path::new("/dev/shm").join(format!(".Trash-{uid}")).exists() || Path::new("/dev/shm/.Trash").exists() {
            println!("note: /dev/shm has a trash of its own, nothing to check");
            return;
        }
        let dir = Path::new("/dev/shm").join(format!("rs-no-bin-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("dir");
        let file = dir.join("keep.mp4");
        fs::write(&file, b"x").expect("write file");
        let data = dirs::data_dir().expect("data dir");
        let anchor = data.ancestors().find_map(|a| fs::metadata(a).ok()).expect("anchor");
        assert_ne!(anchor.dev(), fs::metadata(&file).expect("md").dev(), "the test needs a second volume");
        let r = delete_to_trash(&file);
        let kept = file.exists();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(r, Err(NO_BIN.to_string()));
        assert!(kept, "the file must stay");
    }

    fn info(fps: f64, acodec: Option<&str>, bit_rate: Option<u64>) -> MediaInfo {
        MediaInfo { duration_s: 7.0, width: 3840, height: 2160, fps, fps_num: fps.round() as u32, fps_den: 1, pix_fmt: "yuv420p".into(), vcodec: "hevc".into(), acodec: acodec.map(str::to_string), bit_rate, size_bytes: 0 }
    }

    #[test]
    fn badges_format_and_omit_missing_parts() {
        assert_eq!(
            details_badges(&info(60.0, Some("aac"), Some(3_361_576))),
            ["3840×2160", "60 fps", "hevc", "aac", "0:00:07", "3.4 Mbps"]
        );
        assert_eq!(details_badges(&info(30_000.0 / 1001.0, None, None)), ["3840×2160", "29.97 fps", "hevc", "0:00:07"]);
        let mut long = info(24.0, Some("aac"), None);
        long.duration_s = 3725.4;
        assert_eq!(details_badges(&long)[4], "1:02:05");
    }

    #[test]
    fn row_strings_come_from_the_formatters() {
        let e = VideoEntry { path: PathBuf::from("C:/v/a.mp4"), name: "a.mp4".into(), size_bytes: 2048, modified: SystemTime::UNIX_EPOCH };
        assert_eq!(row_strings(&e), ("a.mp4".to_string(), "2.0 KB".to_string(), format_date(SystemTime::UNIX_EPOCH)));
    }

    fn write_png(path: &Path, w: u32, h: u32, color: png::ColorType, depth: png::BitDepth, data: &[u8]) {
        let mut enc = png::Encoder::new(fs::File::create(path).unwrap(), w, h);
        enc.set_color(color);
        enc.set_depth(depth);
        enc.write_header().unwrap().write_image_data(data).unwrap();
    }

    #[test]
    fn scan_kind_per_extension_hides_parts() {
        let tmp = TempDir::new();
        let dir = tmp.path();
        for n in ["a.mp4", "b.png", "C.PNG", "d.m4a", "e.part.png", "f.part.m4a", "g.part.mp4", "h.txt"] {
            write_file(dir, n, 4, None);
        }
        let names = |k| {
            let mut v: Vec<String> = scan_kind(dir, k).into_iter().map(|e| e.name).collect();
            v.sort();
            v
        };
        assert_eq!(names(MediaKind::Video), ["a.mp4"]);
        assert_eq!(names(MediaKind::Image), ["C.PNG", "b.png"]);
        assert_eq!(names(MediaKind::Audio), ["d.m4a"]);
    }

    #[cfg(unix)]
    #[test]
    fn decode_preview_refuses_a_symlink() {
        let tmp = TempDir::new();
        let d = tmp.path();
        write_png(&d.join("real.png"), 1, 1, png::ColorType::Rgba, png::BitDepth::Eight, &[1, 2, 3, 4]);
        std::os::unix::fs::symlink(d.join("real.png"), d.join("link.png")).unwrap();
        assert!(decode_preview(&d.join("real.png"), 480).is_ok());
        assert_eq!(decode_preview(&d.join("link.png"), 480), Err("cannot read the image".to_string()));
    }

    #[test]
    fn decode_preview_caps_and_downscale() {
        use png::{BitDepth::*, ColorType::*};
        let tmp = TempDir::new();
        let d = tmp.path();
        write_png(&d.join("wide.png"), 5000, 10, Grayscale, Eight, &vec![0u8; 50_000]);
        assert_eq!(decode_preview(&d.join("wide.png"), 480), Err("image too large".to_string()));
        write_png(&d.join("big.png"), 960, 540, Rgb, Eight, &vec![7u8; 960 * 540 * 3]);
        let (w, h, px) = decode_preview(&d.join("big.png"), 480).unwrap();
        assert_eq!((w, h, px.len()), (480, 270, 480 * 270 * 4));
        // 4096x4097 of flat colour compresses far below 8 MiB: refused by the dimension cap alone
        write_png(&d.join("tall.png"), 4096, 4097, Grayscale, Eight, &vec![0u8; 4096 * 4097]);
        assert!(fs::metadata(d.join("tall.png")).unwrap().len() < PREVIEW_MAX_BYTES);
        assert_eq!(decode_preview(&d.join("tall.png"), 480), Err("image too large".to_string()));
        // 16-bit RGB keeps the high bytes
        write_png(&d.join("d16.png"), 1, 1, Rgb, Sixteen, &[0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc]);
        assert_eq!(decode_preview(&d.join("d16.png"), 480).unwrap(), (1, 1, vec![0x12, 0x56, 0x9a, 255]));
        write_png(&d.join("g.png"), 1, 1, Grayscale, Eight, &[9]);
        assert_eq!(decode_preview(&d.join("g.png"), 480).unwrap().2, vec![9, 9, 9, 255]);
        write_png(&d.join("ga.png"), 1, 1, GrayscaleAlpha, Eight, &[9, 100]);
        assert_eq!(decode_preview(&d.join("ga.png"), 480).unwrap().2, vec![9, 9, 9, 100]);
        write_png(&d.join("rgba.png"), 1, 1, Rgba, Eight, &[1, 2, 3, 4]);
        assert_eq!(decode_preview(&d.join("rgba.png"), 480).unwrap().2, vec![1, 2, 3, 4]);
    }
}
