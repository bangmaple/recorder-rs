//! Which file a helper program (`ffmpeg`, `ffprobe`, `parec`, `pactl`) is started from, so a packaged app needs
//! nothing installed: the copy embedded in the Windows single exe, else a copy beside this executable (AppImage
//! `usr/bin`, `.app/Contents/MacOS`, the folder of a `.exe`), else the bare name for a `PATH` lookup.
use std::ffi::OsString;
use std::path::Path;

/// What to hand to `Command::new` for the helper `name`. Every `ffmpeg`, `ffprobe`, `parec` and `pactl` spawn asks here.
pub fn program(name: &str) -> OsString {
    #[cfg(all(windows, feature = "embed-ffmpeg"))]
    if let Some(p) = super::embed::program(name) {
        return p;
    }
    let exe = std::env::current_exe().ok();
    beside(exe.as_deref().and_then(Path::parent), name)
}

/// The file `name` inside `dir` when it is there, else `name` unchanged. A path is never rewritten.
fn beside(dir: Option<&Path>, name: &str) -> OsString {
    let bare = !name.contains(['/', '\\']);
    match dir.filter(|_| bare).map(|d| d.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))) {
        Some(p) if p.is_file() => p.into_os_string(),
        _ => name.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_beside_the_executable_wins_over_path_and_nothing_else_changes() {
        let d = std::env::temp_dir().join(format!("rs-tools-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("ffprobe")).unwrap(); // a folder of that name is not a program
        let ffmpeg = d.join(format!("ffmpeg{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&ffmpeg, b"x").unwrap();
        assert_eq!(beside(Some(&d), "ffmpeg"), ffmpeg.as_os_str());
        assert_eq!(beside(Some(&d), "ffprobe"), "ffprobe");
        assert_eq!(beside(Some(&d), "parec"), "parec");
        assert_eq!(beside(None, "ffmpeg"), "ffmpeg");
        let abs = ffmpeg.to_str().unwrap();
        assert_eq!(beside(Some(&d), abs), abs);
        let _ = std::fs::remove_dir_all(d);
    }
}
