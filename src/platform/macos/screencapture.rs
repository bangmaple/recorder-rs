//! macOS screenshots through `/usr/sbin/screencapture`, which also draws the region picker. Portable code, so its
//! rules are tested on Linux.

use crate::capture::screenshot::{ScreenshotPortal, SHOT_CANCELLED, SHOT_NO_IMAGE};
use crate::i18n::tr;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::SystemTime;

const PROGRAM: &str = "/usr/sbin/screencapture";

/// One shot: the main display, or the region the user drags.
pub struct ScreenCapture {
    pub region: bool,
}

/// `-x`: no sound; `-i`: the user picks. No `-c`: the clipboard is filled by the app.
pub fn args(region: bool, out: &Path) -> Vec<OsString> {
    let mut a: Vec<OsString> = vec!["-x".into()];
    if region {
        a.push("-i".into());
    }
    a.push(out.into());
    a
}

/// Runs `program` into a new private folder under `tmp` and answers with the `file://` URI of the image.
fn capture(program: &Path, region: bool, tmp: &Path) -> Result<String, String> {
    let failed = || tr(SHOT_NO_IMAGE).into_owned();
    let out = private_dir(tmp).ok_or_else(failed)?.join("shot.png");
    // the exit status says nothing reliable about Esc: the file does. Only a region shot can be cancelled
    let ran = std::process::Command::new(program).args(args(region, &out)).stdin(std::process::Stdio::null()).status();
    if ran.is_ok() && out.is_file() {
        return Ok(format!("file://{}", out.to_string_lossy().replace('%', "%25")));
    }
    remove(&out);
    Err(if ran.is_ok() && region { tr(SHOT_CANCELLED).into_owned() } else { failed() })
}

/// A new folder only this user can open; `create` fails on an existing one, so nothing planted there is used.
fn private_dir(tmp: &Path) -> Option<PathBuf> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut b = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    for _ in 0..100 {
        let nanos = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        let dir = tmp.join(format!("recorder-rs-shot-{}-{nanos}-{}", std::process::id(), NEXT.fetch_add(1, Relaxed)));
        match b.create(&dir) {
            Ok(()) => return Some(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => break,
        }
    }
    None
}

/// Removes the image `capture` made, and its folder.
fn remove(shot: &Path) {
    let _ = std::fs::remove_file(shot);
    if let Some(dir) = shot.parent() {
        let _ = std::fs::remove_dir(dir);
    }
}

impl ScreenshotPortal for ScreenCapture {
    fn screenshot(&mut self) -> Result<String, String> {
        capture(Path::new(PROGRAM), self.region, &std::env::temp_dir())
    }

    fn discard(&mut self, shot: &Path) {
        remove(shot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_adds_the_interactive_flag() {
        let p = Path::new("/tmp/a b.png");
        assert_eq!(args(false, p), ["-x".into(), p.as_os_str().to_owned()]);
        assert_eq!(args(true, p), ["-x".into(), "-i".into(), p.as_os_str().to_owned()]);
    }

    /// A stand-in for screencapture: a shell script; `$out` is the file it was asked to write.
    #[cfg(target_os = "linux")]
    fn fake(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let f = dir.join("fake.sh");
        std::fs::write(&f, format!("#!/bin/sh\nfor out; do :; done\n{body}\n")).unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
        f
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn no_file_is_a_cancel_and_the_image_is_private_and_removed_after_filing() {
        use crate::capture::screenshot::{take_via_portal, uri_to_path, SHOT_NO_IMAGE};
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("rr-sc-{}", std::process::id()));
        let tmp = dir.join("50% full");
        std::fs::create_dir_all(&tmp).unwrap();
        let entries = || std::fs::read_dir(&tmp).unwrap().count();

        let none = fake(&dir, "exit 1");
        assert_eq!(capture(&none, true, &tmp), Err(tr(SHOT_CANCELLED).into_owned()));
        assert_eq!(entries(), 0, "a cancel leaves nothing behind");
        assert_eq!(capture(&none, false, &tmp), Err(tr(SHOT_NO_IMAGE).into_owned()), "a full shot has nothing to cancel");

        let png = fake(&dir, "printf '\\211PNG\\r\\n\\032\\n' > \"$out\"");
        let uri = capture(&png, false, &tmp).unwrap();
        assert!(uri.starts_with("file://") && uri.contains("50%25 full"), "{uri}");
        let shot = uri_to_path(&uri).unwrap();
        assert_eq!(std::fs::metadata(shot.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        remove(&shot);
        assert_eq!(entries(), 0);

        struct Real<'a>(&'a Path, &'a Path);
        impl ScreenshotPortal for Real<'_> {
            fn screenshot(&mut self) -> Result<String, String> {
                capture(self.0, false, self.1)
            }
            fn discard(&mut self, shot: &Path) {
                remove(shot);
            }
        }
        std::fs::create_dir(dir.join("out")).unwrap();
        let filed = take_via_portal(&mut Real(&png, &tmp), &dir.join("out"), std::time::SystemTime::now()).unwrap();
        assert!(filed.exists());
        assert_eq!(entries(), 0, "the temporary image is gone once filed");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
