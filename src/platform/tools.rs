//! Which file a helper program (`ffmpeg`, `ffprobe`, `parec`, `pactl`) is started from, so a packaged app needs
//! nothing installed: the build the user downloaded (`ffmpeg_builds`), else
//! the copy embedded in the Windows single exe, else a copy beside this executable (AppImage
//! `usr/bin`, `.app/Contents/MacOS`, the folder of a `.exe`), else the bare name for a `PATH` lookup.
use std::ffi::OsString;
use std::path::Path;

/// What to hand to `Command::new` for the helper `name`. Every `ffmpeg`, `ffprobe`, `parec` and `pactl` spawn asks here.
pub fn program(name: &str) -> OsString {
    if let Some(p) = super::ffmpeg_builds::program(name) {
        return p;
    }
    #[cfg(all(windows, feature = "embed-ffmpeg"))]
    if let Some(p) = super::embed::program(name) {
        return p;
    }
    let exe = std::env::current_exe().ok();
    beside(exe.as_deref().and_then(Path::parent), name)
}

/// Whether a sibling may be run: a program (Unix: executable, owned by this user or root) in a folder that not
/// everybody can write to.
fn trusted(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (Ok(file), Some(Ok(dir))) = (p.metadata(), p.parent().map(Path::metadata)) else { return false };
        let ours = file.uid() == 0 || file.uid() == nix::unistd::getuid().as_raw();
        file.is_file() && file.mode() & 0o111 != 0 && ours && dir.mode() & 0o002 == 0
    }
    #[cfg(not(unix))]
    p.is_file()
}

/// The file `name` inside `dir` when it is there, else `name` unchanged. A path is never rewritten.
fn beside(dir: Option<&Path>, name: &str) -> OsString {
    let bare = !name.contains(['/', '\\']);
    match dir.filter(|_| bare).map(|d| d.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))) {
        Some(p) if trusted(&p) => p.into_os_string(),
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
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path, m| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
            mode(&d, 0o755);
            assert_eq!(beside(Some(&d), "ffmpeg"), "ffmpeg", "not executable");
            mode(&ffmpeg, 0o755);
            mode(&d, 0o777);
            assert_eq!(beside(Some(&d), "ffmpeg"), "ffmpeg", "anyone could have put it there");
            mode(&d, 0o755);
        }
        assert_eq!(beside(Some(&d), "ffmpeg"), ffmpeg.as_os_str());
        assert_eq!(beside(Some(&d), "ffprobe"), "ffprobe");
        assert_eq!(beside(Some(&d), "parec"), "parec");
        assert_eq!(beside(None, "ffmpeg"), "ffmpeg");
        let abs = ffmpeg.to_str().unwrap();
        assert_eq!(beside(Some(&d), abs), abs);
        let _ = std::fs::remove_dir_all(d);
    }
}
