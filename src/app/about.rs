//! About page facts.
use std::path::{Path, PathBuf};

/// First line of `ffmpeg -version`; blank output counts as not found.
pub fn version_line(stdout: &str) -> String {
    stdout.lines().next().map(str::trim).filter(|l| !l.is_empty()).unwrap_or(&crate::i18n::tr("ffmpeg not found")).to_string()
}

/// `ffmpeg -version`, first line. Blocking.
pub fn ffmpeg_version() -> String {
    let mut cmd = std::process::Command::new(crate::platform::tools::program("ffmpeg"));
    cmd.arg("-version");
    let out = crate::platform::process::no_window(&mut cmd).output();
    match out {
        Ok(o) if o.status.success() => version_line(&String::from_utf8_lossy(&o.stdout)),
        _ => crate::i18n::tr("ffmpeg not found").into_owned(),
    }
}

/// File name of the licence notices (`packaging/notices.py`).
pub const NOTICES_NAME: &str = "THIRD-PARTY-NOTICES.txt";

/// The file About opens: the AppImage's own (`<exe dir>/../share/recorder-rs/`, which also lists its libraries),
/// else the text compiled into the program, written to `data_dir`. `None` when this build has neither.
pub fn notices_file(exe_dir: Option<&Path>, embedded: &str, data_dir: Option<&Path>) -> Option<PathBuf> {
    let shipped = exe_dir.map(|d| d.join("../share/recorder-rs").join(NOTICES_NAME)).filter(|p| p.is_file());
    if shipped.is_some() || embedded.is_empty() {
        return shipped;
    }
    let dir = data_dir?;
    let file = dir.join(NOTICES_NAME);
    std::fs::create_dir_all(dir).and_then(|()| std::fs::write(&file, embedded)).ok()?;
    Some(file)
}

/// What `RECORDER_NOTICES` named when the program was built; empty in a developer build.
const EMBEDDED_NOTICES: &str = include_str!(concat!(env!("OUT_DIR"), "/notices.txt"));

fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
}

/// Whether About has licence notices to show.
pub fn has_notices() -> bool {
    !EMBEDDED_NOTICES.is_empty() || notices_file(exe_dir().as_deref(), "", None).is_some()
}

/// Opens the licence notices in the desktop's default app. `Err` is a message for the status line.
pub fn open_notices() -> Result<(), String> {
    let file = notices_file(exe_dir().as_deref(), EMBEDDED_NOTICES, crate::platform::paths::data_dir().as_deref())
        .ok_or_else(|| crate::i18n::tr("cannot write the licence file").into_owned())?; // tr
    crate::platform::open::open_path(&file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_line_takes_first_line_or_reports_missing() {
        assert_eq!(version_line("ffmpeg version 7.1 Copyright\nbuilt with gcc\n"), "ffmpeg version 7.1 Copyright");
        assert_eq!(version_line(""), "ffmpeg not found");
        assert_eq!(version_line("\n\nx"), "ffmpeg not found");
    }

    #[test]
    fn licence_notices_come_from_beside_the_program_or_from_inside_it() {
        let t = std::env::temp_dir().join(format!("rs-notices-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        let (bin, data) = (t.join("usr/bin"), t.join("data"));
        std::fs::create_dir_all(&bin).unwrap();
        assert_eq!(notices_file(Some(&bin), "", Some(&data)), None, "a plain build has none");
        let written = notices_file(Some(&bin), "compiled in", Some(&data)).unwrap();
        assert_eq!(std::fs::read_to_string(&written).unwrap(), "compiled in");
        assert_eq!(written, data.join(NOTICES_NAME));
        // the AppImage's own file also lists its libraries: it wins
        let shipped = t.join("usr/share/recorder-rs");
        std::fs::create_dir_all(&shipped).unwrap();
        std::fs::write(shipped.join(NOTICES_NAME), "shipped").unwrap();
        let found = notices_file(Some(&bin), "compiled in", Some(&data)).unwrap();
        assert_eq!(std::fs::read_to_string(found).unwrap(), "shipped");
        let _ = std::fs::remove_dir_all(t);
    }
}
