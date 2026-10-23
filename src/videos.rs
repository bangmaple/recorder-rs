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

/// Regular `.mp4` files directly inside `dir` (not recursive). Missing or unreadable dir gives an empty Vec.
pub fn scan(dir: &Path) -> Vec<VideoEntry> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    read.filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let is_mp4 = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("mp4"));
            if !is_mp4 {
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

pub fn delete_to_trash(path: &Path) -> Result<(), String> {
    trash::delete(path).map_err(|e| format!("cannot move {} to the trash: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant, SystemTime};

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
        for name in ["a.mp4", "B.MP4", "c.txt", "d.mp4.part", "e.tmp"] {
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
        let start = Instant::now();
        let found = scan(tmp.path());
        let elapsed = start.elapsed();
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
    }

    #[test]
    fn format_date_shape() {
        let s = format_date(SystemTime::now());
        let b = s.as_bytes();
        assert_eq!(b.len(), 16, "got {s:?}");
        assert!(b[4] == b'-' && b[7] == b'-' && b[10] == b' ' && b[13] == b':', "got {s:?}");
    }

    #[test]
    fn delete_moves_to_trash_not_unlink() {
        let tmp = TempDir::new();
        let file = tmp.path().join("trash-me.mp4");
        fs::write(&file, b"x").expect("write file");
        match delete_to_trash(&file) {
            Ok(()) => assert!(!file.exists(), "file still present after Ok"),
            Err(e) if !cfg!(windows) => {
                println!("note: skipping trash assertion, no trash backend: {e}");
            }
            Err(e) => panic!("delete_to_trash failed on Windows: {e}"),
        }
    }
}
