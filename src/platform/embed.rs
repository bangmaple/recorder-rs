//! The ffmpeg files carried inside the Windows single exe (feature `embed-ffmpeg`, `packaging/windows`): written to a
//! per-user folder and checked against the SHA-256 recorded at build time before anything runs them.
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

/// One embedded file.
pub struct Payload {
    pub name: &'static str,
    pub bytes: &'static [u8],
    /// lower-case hex
    pub sha256: &'static str,
}

/// Makes `dir` hold exactly `files` and returns one open handle per file. On Windows each handle denies writing,
/// deleting and renaming, so what was verified is what runs for as long as the handles live.
pub fn install(dir: &Path, files: &[Payload]) -> Result<Vec<File>, String> {
    private_dir(dir)?;
    remove_strangers(dir, files)?;
    files.iter().map(|f| place(dir, f).map_err(|e| format!("{}: {e}", f.name))).collect()
}

/// The folder, created for this user only (Windows: `%LOCALAPPDATA%` already grants just the user, SYSTEM and
/// administrators). A link or junction in its place is refused.
fn private_dir(dir: &Path) -> Result<(), String> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let meta = std::fs::symlink_metadata(dir).map_err(|e| e.to_string())?;
    if !meta.is_dir() {
        return Err(format!("{} is not a plain folder", dir.display()));
    }
    #[cfg(unix)]
    std::fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700)).map_err(|e| e.to_string())?;
    Ok(())
}

/// Deletes whatever is not in `files`: a DLL planted beside `ffmpeg.exe` would be loaded by it. `.part` files are
/// another instance's writes in progress (and nothing loads them).
fn remove_strangers(dir: &Path, files: &[Payload]) -> Result<(), String> {
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        if files.iter().any(|f| name == f.name) || Path::new(&name).extension().is_some_and(|e| e == "part") {
            continue;
        }
        std::fs::remove_file(entry.path()).map_err(|e| format!("cannot remove {}: {e}", entry.path().display()))?;
    }
    Ok(())
}

/// The verified handle of `f` in `dir`, writing the file first when it is absent or different.
fn place(dir: &Path, f: &Payload) -> Result<File, String> {
    let path = dir.join(f.name);
    if let Some(h) = verified(&path, f.sha256) {
        return Ok(h);
    }
    let part = dir.join(format!("{}.{}.part", f.name, std::process::id()));
    let _ = std::fs::remove_file(&part);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true); // never through something already there
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o700);
    o.open(&part).and_then(|mut w| w.write_all(f.bytes)).map_err(|e| format!("cannot write: {e}"))?;
    // replaces the name itself, never a link's target; fails when another instance holds the file, which is then verified
    let renamed = std::fs::rename(&part, &path);
    let _ = std::fs::remove_file(&part);
    verified(&path, f.sha256).ok_or_else(|| match renamed {
        Err(e) => format!("cannot put it in place: {e}"),
        Ok(()) => "content does not match the build".to_string(),
    })
}

/// Opens `path` (locked against changes on Windows) and returns it only if it is a plain file with that SHA-256.
/// The lock comes before the read, so nothing can swap the content in between.
fn verified(path: &Path, sha256: &str) -> Option<File> {
    if !std::fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut o, 1); // FILE_SHARE_READ: no write, delete or rename
    let mut h = o.open(path).ok()?;
    let mut bytes = Vec::new();
    h.read_to_end(&mut bytes).ok()?;
    (crate::update::verify::sha256_hex(&bytes).ok()? == sha256).then_some(h)
}

#[cfg(all(windows, feature = "embed-ffmpeg"))]
mod built {
    use super::Payload;
    include!(concat!(env!("OUT_DIR"), "/payload.rs")); // `ID` and `FILES`, written by build.rs
}

/// Where the embedded copy of the helper `name` is, extracting and verifying once; `None` for a program that is not
/// embedded. On failure the answer is a name no file can have, so neither `PATH` nor a planted file is run instead.
#[cfg(all(windows, feature = "embed-ffmpeg"))]
pub(super) fn program(name: &str) -> Option<std::ffi::OsString> {
    use std::sync::Mutex;
    let file = format!("{name}.exe");
    built::FILES.iter().find(|f| f.name == file)?;
    // the handles stay open for the life of the process: the verified files cannot change under us
    static HELD: Mutex<Vec<File>> = Mutex::new(Vec::new());
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join("recorder-rs").join("bin").join(built::ID));
    let done = match &dir {
        Some(_) if !held.is_empty() => Ok(()),
        Some(d) => install(d, built::FILES).map(|h| *held = h),
        None => Err("LOCALAPPDATA is not set".to_string()),
    };
    Some(match done {
        Ok(()) => dir?.join(file).into_os_string(),
        Err(e) => {
            eprintln!("embedded ffmpeg: {e}");
            "?embedded-ffmpeg-unavailable".into()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const FILES: &[Payload] = &[
        Payload { name: "ffmpeg.exe", bytes: b"fake ffmpeg", sha256: "03e8ed15e6d0f4309bc358fd2dfa11b53805746e540860b72c9504e4d988044e" },
        Payload { name: "ffprobe.exe", bytes: b"fake ffprobe", sha256: "27917ed7c8967f7388acf60b09e9cbf5d4543b51bb888b9492ab3eb855de3e89" },
    ];

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rs-embed-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn read(d: &Path, n: &str) -> Vec<u8> {
        std::fs::read(d.join(n)).unwrap()
    }

    #[test]
    fn extracts_every_file_into_a_folder_only_the_user_can_enter() {
        let d = scratch("new").join("a/b");
        assert_eq!(install(&d, FILES).unwrap().len(), 2);
        assert_eq!(read(&d, "ffmpeg.exe"), b"fake ffmpeg");
        assert_eq!(read(&d, "ffprobe.exe"), b"fake ffprobe");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&d).unwrap().permissions().mode() & 0o777, 0o700);
        }
    }

    #[test]
    fn a_planted_or_damaged_file_is_replaced_and_strangers_are_removed() {
        let d = scratch("planted");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("ffmpeg.exe"), b"evil").unwrap();
        std::fs::write(d.join("version.dll"), b"evil").unwrap();
        install(&d, FILES).unwrap();
        assert_eq!(read(&d, "ffmpeg.exe"), b"fake ffmpeg");
        assert!(!d.join("version.dll").exists(), "a stray DLL would be loaded by ffmpeg");
        // and again, once it is already there
        std::fs::write(d.join("ffprobe.exe"), b"evil").unwrap();
        install(&d, FILES).unwrap();
        assert_eq!(read(&d, "ffprobe.exe"), b"fake ffprobe");
    }

    #[test]
    fn content_that_does_not_match_its_recorded_hash_is_refused() {
        let d = scratch("bad");
        let bad = [Payload { name: "ffmpeg.exe", bytes: b"other", sha256: FILES[0].sha256 }];
        let e = install(&d, &bad).unwrap_err();
        assert!(e.contains("ffmpeg.exe"), "{e}");
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_is_a_link_is_refused_and_a_linked_file_is_not_followed() {
        let root = scratch("link");
        let (real, link) = (root.join("real"), root.join("link"));
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(install(&link, FILES).is_err());
        let victim = root.join("victim");
        std::fs::write(&victim, b"fake ffmpeg").unwrap();
        std::os::unix::fs::symlink(&victim, real.join("ffmpeg.exe")).unwrap();
        install(&real, FILES).unwrap();
        assert!(!std::fs::symlink_metadata(real.join("ffmpeg.exe")).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(victim).unwrap(), b"fake ffmpeg");
    }
}
