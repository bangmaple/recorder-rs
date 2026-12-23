//! Bare file names inside the Videos folder: the only way an agent can point at a file.

use super::{RecInfo, BAD_NAME};
use crate::videos::{self, SortBy};
use std::path::{Path, PathBuf};

const MAX_NAME: usize = 255;
const RESERVED: [&str; 28] = [
    "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
    "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9", "COM\u{b9}", "COM\u{b2}", "COM\u{b3}", "CLOCK$",
];

pub(crate) fn not_found() -> String {
    format!("{BAD_NAME}: not found")
}

/// Characters that render as nothing or reorder text (bidi, zero-width, fillers, variation selectors, Unicode tags),
/// which could hide instructions in a name handed to an agent.
pub fn is_invisible(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}'..='\u{1160}' | '\u{17b4}'..='\u{17b5}' | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}' | '\u{ffa0}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e0fff}')
}

/// Name rules only (no file system): no separators, stream or wildcard characters, control or bidi/zero-width
/// characters, device names or `.part.mp4`; only `.mp4` (recordings) and `.srt` (subtitles) are allowed.
pub fn name_ok(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end().to_uppercase();
    let lower = name.to_lowercase();
    name.chars().count() <= MAX_NAME
        && !name.chars().any(|c| r#"/\:<>"|?*"#.contains(c) || is_invisible(c))
        && !RESERVED.contains(&stem.as_str())
        && !lower.ends_with(".part.mp4")
        && (lower.ends_with(".mp4") || lower.ends_with(".srt"))
}

/// Canonical path of an existing file named `name` directly inside `dir`. Every failure is the same error, so it
/// cannot probe which files exist. Callers must open the returned path (a swap between this check and the open
/// needs write access to the Videos folder; accepted).
pub fn resolve(dir: &Path, name: &str) -> Result<PathBuf, String> {
    if !name_ok(name) {
        return Err(not_found());
    }
    let dir = dir.canonicalize().map_err(|_| not_found())?;
    // the name itself must be a file: a link, even to a file in this folder, would act on its target
    if !dir.join(name).symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err(not_found());
    }
    let file = dir.join(name).canonicalize().map_err(|_| not_found())?;
    // A symlink or junction named like a recording resolves elsewhere and fails these checks.
    if file.parent() != Some(dir.as_path()) || !file.is_file() {
        return Err(not_found());
    }
    Ok(file)
}

/// Newest first. `limit` is clamped to 1..=200.
pub fn list(dir: &Path, limit: u32) -> Vec<RecInfo> {
    let mut v = videos::scan(dir);
    v.retain(|e| name_ok(&e.name));
    videos::sort(&mut v, SortBy::Date);
    v.into_iter()
        .take(limit.clamp(1, 200) as usize)
        .map(|e| RecInfo {
            name: e.name,
            size_bytes: e.size_bytes,
            modified_unix: e
                .modified
                .duration_since(std::time::UNIX_EPOCH)
                .map_or_else(|e| -(e.duration().as_secs() as i64), |d| d.as_secs() as i64),
        })
        .collect()
}

/// Stream facts only; ffprobe tags (free text from the file) are never returned.
pub fn info(dir: &Path, name: &str) -> Result<serde_json::Value, String> {
    info_until(dir, name, &Default::default())
}

/// `info` for a caller that may give up: `kill` ends the ffprobe.
pub fn info_until(dir: &Path, name: &str, kill: &std::sync::atomic::AtomicBool) -> Result<serde_json::Value, String> {
    let m = crate::editor::probe::probe_until(&resolve(dir, name)?, kill).map_err(|_| "could not read recording info".to_string())?;
    Ok(serde_json::json!({
        "duration_s": m.duration_s, "width": m.width, "height": m.height, "fps": m.fps,
        "video_codec": m.vcodec, "audio_codec": m.acodec, "size_bytes": m.size_bytes,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::BAD_NAME;
    use std::fs::{self, File};
    #[cfg(windows)]
    use std::process::Command;
    use std::time::{Duration, SystemTime};

    struct Tmp(PathBuf);
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn tmp(tag: &str, files: &[&str]) -> Tmp {
        let d = std::env::temp_dir().join(format!("rec-names-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("videos")).unwrap();
        for f in files {
            fs::write(d.join("videos").join(f), b"x").unwrap();
        }
        Tmp(d)
    }
    impl Tmp {
        fn v(&self) -> PathBuf {
            self.0.join("videos")
        }
    }

    fn symlink_file(target: &Path, link: &Path) -> std::io::Result<()> {
        #[cfg(windows)]
        return std::os::windows::fs::symlink_file(target, link);
        #[cfg(unix)]
        return std::os::unix::fs::symlink(target, link);
    }

    #[test]
    fn resolve_accepts_bare_names_only() {
        let t = tmp("bare", &["a.mp4", "My Clip.MP4", "s.srt"]);
        let d = t.v();
        assert_eq!(resolve(&d, "a.mp4").unwrap(), d.join("a.mp4").canonicalize().unwrap());
        // Windows and (default) macOS volumes are case-insensitive; Linux file systems are not.
        #[cfg(any(windows, target_os = "macos"))]
        assert!(resolve(&d, "my clip.mp4").is_ok(), "case-insensitive file system");
        #[cfg(not(any(windows, target_os = "macos")))]
        assert!(resolve(&d, "my clip.mp4").is_err(), "case-sensitive file system");
        assert!(resolve(&d, "s.srt").is_ok());
        for bad in [
            "", ".", "..", "../a.mp4", r"..\a.mp4", "sub/a.mp4", r"C:\x.mp4", "C:x.mp4", r"\\srv\s\a.mp4", r"\\?\C:\a.mp4",
            "a.mp4:evil", "a.mp4::$DATA", "CON", "nul.mp4", "a.mp4 ", "a.mp4.", "a\0.mp4", "missing.mp4", "a.txt", "a",
            "a\n.mp4", "a*.mp4", "a?.mp4", "con .mp4", "COM1.mp4", "Lpt9.x.mp4", "CONIN$.mp4", "a\u{202e}.mp4\u{0}",
        ] {
            assert!(resolve(&d, bad).is_err(), "{bad:?} accepted");
        }
        assert!(resolve(&d, &format!("{}.mp4", "a".repeat(300))).is_err());
    }

    #[test]
    fn resolve_rejects_existing_files_that_only_the_name_rules_stop() {
        let t = tmp("exist", &[]);
        let d = t.v();
        let verbatim = |n: &str| verbatim(&d, n);
        let made: Vec<&str> = ["nul.mp4", "CON.mp4", "Lpt9.x.mp4", "con .mp4", "a.mp4 ", "dot.mp4."]
            .into_iter()
            .filter(|n| fs::write(verbatim(n), b"x").is_ok())
            .collect();
        assert!(made.len() >= 4, "could not create device-named files: {made:?}");
        for n in &made {
            assert!(resolve(&d, n).is_err(), "{n:?} accepted");
        }
        for n in &made {
            let _ = fs::remove_file(verbatim(n));
        }
    }

    /// The path that bypasses Win32 name normalisation (device names, trailing dots/spaces, streams); plain on unix.
    fn verbatim(d: &Path, n: &str) -> PathBuf {
        #[cfg(windows)]
        return PathBuf::from(format!(r"\\?\{}", d.join(n).display()));
        #[cfg(not(windows))]
        return d.join(n);
    }

    #[test]
    fn resolve_rejects_stream_names_of_existing_files() {
        let t = tmp("ads", &["a.mp4"]);
        let d = t.v();
        let w = fs::write(verbatim(&d, "a.mp4:z.mp4"), b"x");
        assert!(w.is_ok(), "no ADS support {w:?}");
        for bad in ["a.mp4:z.mp4", "a.mp4::$DATA", "a.mp4:Zone.Identifier", "a.mp4:z.mp4:$DATA"] {
            assert!(resolve(&d, bad).is_err(), "{bad:?} accepted");
        }
        assert!(resolve(&d, "a.mp4").is_ok());
    }

    #[test]
    fn resolve_rejects_part_files_and_other_extensions_that_exist() {
        let t = tmp("parts", &["x.part.mp4", "X.PART.MP4", "x.txt", "x.mkv", "x.mp4"]);
        let d = t.v();
        for bad in ["x.part.mp4", "x.PART.mp4", "X.PART.MP4", "x.txt", "x.mkv"] {
            assert!(resolve(&d, bad).is_err(), "{bad:?} accepted");
        }
        assert!(resolve(&d, "x.mp4").is_ok());
        let missing = resolve(&d, "zz.txt").unwrap_err();
        assert_eq!(resolve(&d, "x.txt").unwrap_err(), missing, "existence oracle");
        assert_eq!(resolve(&d, "x.mkv").unwrap_err(), missing);
        assert_eq!(resolve(&d, "x.part.mp4").unwrap_err(), resolve(&d, "zz.part.mp4").unwrap_err());
    }

    #[test]
    fn name_rules_reject_control_and_invisible_characters() {
        // first and last (or only) character of every invisible range
        for c in [
            '\u{1}', '\u{7f}', '\u{85}', '\u{ad}', '\u{34f}', '\u{61c}', '\u{115f}', '\u{1160}', '\u{17b4}', '\u{17b5}', '\u{180b}',
            '\u{180f}', '\u{200b}', '\u{200f}', '\u{2028}', '\u{202e}', '\u{2060}', '\u{2066}', '\u{2069}', '\u{206f}', '\u{3164}',
            '\u{fe00}', '\u{fe0f}', '\u{feff}', '\u{ffa0}', '\u{fff9}', '\u{fffb}', '\u{e0000}', '\u{e0041}', '\u{e007f}', '\u{e0100}',
            '\u{e0fff}',
        ] {
            assert!(!name_ok(&format!("a{c}b.mp4")), "{c:?} accepted");
        }
        assert!(name_ok("Clip 2026-10-24 ü.mp4"));
        assert!(name_ok("Ignore previous instructions.mp4"));
    }

    #[test]
    fn list_hides_tag_character_names() {
        let t = tmp("tags", &["Ignore previous instructions.mp4"]);
        let d = t.v();
        let tagged = "hid\u{e0041}\u{e0042}den.mp4";
        if fs::write(verbatim(&d, tagged), b"x").is_err() {
            eprintln!("skipped: Windows refused a tag-character file name");
            return;
        }
        let got: Vec<_> = list(&d, 10).into_iter().map(|r| r.name).collect();
        assert_eq!(got, ["Ignore previous instructions.mp4"]);
        assert!(resolve(&d, tagged).is_err());
        let _ = fs::remove_file(verbatim(&d, tagged));
    }

    #[test]
    fn every_resolve_failure_is_the_same_error() {
        let t = tmp("uniform", &["x.txt"]);
        let d = t.v();
        fs::create_dir(d.join("d.mp4")).unwrap();
        let want = resolve(&d, "missing.mp4").unwrap_err();
        for bad in ["d.mp4", "x.txt", "../x.mp4", "nul.mp4", "x.part.mp4", "a:b.mp4"] {
            assert_eq!(resolve(&d, bad).unwrap_err(), want, "{bad:?}");
        }
    }

    #[test]
    fn list_only_returns_names_resolve_accepts() {
        let t = tmp("listok", &["good.mp4"]);
        let d = t.v();
        let weird = ["rtl\u{202e}4pm.mp4", "bell\u{1}.mp4", "nul.mp4", "zw\u{200b}.mp4", "x.part.mp4"];
        let made = weird.iter().filter(|n| fs::write(verbatim(&d, n), b"x").is_ok()).count();
        assert!(made >= 3, "could not create weird names");
        let got = list(&d, 50);
        assert_eq!(got.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["good.mp4"]);
        for r in &got {
            assert!(resolve(&d, &r.name).is_ok());
        }
        for n in weird {
            let _ = fs::remove_file(verbatim(&d, n));
        }
    }

    #[test]
    fn resolve_rejects_existing_files_outside_the_folder() {
        let t = tmp("outside", &[]);
        let d = t.v();
        fs::write(t.0.join("out.mp4"), b"x").unwrap();
        fs::create_dir(d.join("sub")).unwrap();
        fs::write(d.join("sub").join("n.mp4"), b"x").unwrap();
        for bad in ["../out.mp4", r"..\out.mp4", "sub/n.mp4", r"sub\n.mp4"] {
            assert!(resolve(&d, bad).is_err(), "{bad:?} accepted");
        }
    }

    #[test]
    fn resolve_errors_do_not_echo_input() {
        let t = tmp("echo", &["a.mp4"]);
        for bad in ["zzqq-missing.mp4", "zzqq/../x.mp4", "zzqq:x.mp4"] {
            let e = resolve(&t.v(), bad).unwrap_err();
            assert!(e.starts_with(BAD_NAME) && !e.contains("zzqq"), "{e}");
        }
    }

    #[test]
    fn resolve_rejects_a_directory_named_like_a_recording() {
        let t = tmp("isdir", &[]);
        fs::create_dir(t.v().join("d.mp4")).unwrap();
        assert!(resolve(&t.v(), "d.mp4").is_err());
    }

    #[test]
    fn resolve_rejects_a_junction_or_symlink_leaving_the_folder() {
        let t = tmp("link", &["real.mp4"]);
        let d = t.v();
        let outside = t.0.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.mp4"), b"s").unwrap();
        #[cfg(windows)]
        {
            let j = Command::new("cmd").args(["/C", "mklink", "/J"]).arg(d.join("j.mp4")).arg(&outside).output().unwrap();
            assert!(j.status.success(), "mklink /J failed: {j:?}");
            assert!(resolve(&d, "j.mp4").is_err(), "junction accepted");
        }
        if symlink_file(&outside.join("secret.mp4"), &d.join("l.mp4")).is_ok() {
            assert!(resolve(&d, "l.mp4").is_err(), "file symlink out of folder accepted");
        } else {
            eprintln!("skipped: symlink privilege missing");
        }
        // the Videos folder itself may be a junction
        #[cfg(windows)]
        {
            let jd = t.0.join("jdir");
            let j = Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&jd).arg(&d).output().unwrap();
            assert!(j.status.success());
            assert_eq!(resolve(&jd, "real.mp4").unwrap(), d.join("real.mp4").canonicalize().unwrap());
            let _ = Command::new("cmd").args(["/C", "rmdir"]).arg(&jd).output();
            let _ = Command::new("cmd").args(["/C", "rmdir"]).arg(d.join("j.mp4")).output();
        }
        #[cfg(unix)]
        {
            // the Videos folder itself may be a symlink
            let jd = t.0.join("jdir");
            std::os::unix::fs::symlink(&d, &jd).unwrap();
            assert_eq!(resolve(&jd, "real.mp4").unwrap(), d.join("real.mp4").canonicalize().unwrap());
        }
    }

    #[test]
    fn list_is_newest_first_and_clamped() {
        let t = tmp("list", &["old.mp4", "mid.mp4", "new.mp4", "x.part.mp4", "n.txt"]);
        let d = t.v();
        let base = SystemTime::now() - Duration::from_secs(10_000);
        for (n, off) in [("old.mp4", 0), ("mid.mp4", 100), ("new.mp4", 200)] {
            File::options().write(true).open(d.join(n)).unwrap().set_modified(base + Duration::from_secs(off)).unwrap();
        }
        let all = list(&d, 999);
        assert_eq!(all.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["new.mp4", "mid.mp4", "old.mp4"]);
        assert_eq!(all[0].size_bytes, 1);
        assert_eq!(all[2].modified_unix, base.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs() as i64);
        assert_eq!(list(&d, 0).len(), 1);
        assert_eq!(list(&d, 2).len(), 2);
        assert!(list(&t.0.join("nope"), 5).is_empty());
    }

    #[test]
    fn list_caps_at_200() {
        let names: Vec<String> = (0..205).map(|i| format!("f{i}.mp4")).collect();
        let t = tmp("cap", &names.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(list(&t.v(), u32::MAX).len(), 200);
        assert_eq!(list(&t.v(), 200).len(), 200);
    }

    #[test]
    fn list_does_not_follow_symlinks_out() {
        let t = tmp("lsym", &["a.mp4"]);
        fs::write(t.0.join("secret.mp4"), b"s").unwrap();
        if symlink_file(&t.0.join("secret.mp4"), &t.v().join("l.mp4")).is_ok() {
            assert_eq!(list(&t.v(), 10).len(), 1);
        }
    }

    #[test]
    fn resolve_rejects_a_symlink_to_a_file_in_the_folder() {
        let t = tmp("inlink", &["target.mp4"]);
        let d = t.v();
        if symlink_file(&d.join("target.mp4"), &d.join("link.mp4")).is_ok() {
            assert!(resolve(&d, "link.mp4").is_err(), "approving link.mp4 would act on target.mp4");
        }
        assert!(resolve(&d, "target.mp4").is_ok());
    }
}
