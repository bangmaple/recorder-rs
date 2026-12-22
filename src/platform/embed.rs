//! The ffmpeg files carried inside the Windows single exe (feature `embed-ffmpeg`, `packaging/windows`): written to a
//! per-user folder and checked against the SHA-256 recorded at build time before anything runs them. The files are
//! held open against writing, renaming and deleting; the folder cannot be locked against new files, so it is scanned
//! again before every spawn. That does not stop a process of the same user that adds a DLL between the scan and
//! ffmpeg loading it.
use std::fs::{File, Metadata};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// A `.part` file older than this was left by an instance that died while writing.
const STALE_PART: Duration = Duration::from_secs(600);

/// One embedded file.
pub struct Payload {
    pub name: &'static str,
    pub bytes: &'static [u8],
    /// lower-case hex
    pub sha256: &'static str,
}

/// Makes `base/rel` hold exactly `files` and returns one open handle per file, in order. On Windows each handle denies
/// writing, deleting and renaming, so what was verified is what runs for as long as the handles live.
pub fn install(base: &Path, rel: &Path, files: &[Payload]) -> Result<Vec<File>, String> {
    let dir = private_dir(base, rel)?;
    remove_strangers(&dir, files)?;
    files.iter().map(|f| place(&dir, f).map_err(|e| format!("{}: {e}", f.name))).collect()
}

/// What has to happen before each spawn: the first time `install` (into `held`), afterwards the folder is checked
/// and cleared of strangers again.
pub fn ensure(base: &Path, rel: &Path, files: &[Payload], held: &mut Vec<File>) -> Result<(), String> {
    if held.is_empty() {
        *held = install(base, rel, files)?;
        return Ok(());
    }
    remove_strangers(&private_dir(base, rel)?, files)
}

/// A symlink, or on Windows any reparse point (junctions included).
pub(super) fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    if std::os::windows::fs::MetadataExt::file_attributes(meta) & 0x400 != 0 {
        return true; // FILE_ATTRIBUTE_REPARSE_POINT
    }
    meta.file_type().is_symlink()
}

/// `base/rel`, created for this user only (Windows: `%LOCALAPPDATA%` already grants just the user, SYSTEM and
/// administrators). A link or junction anywhere below `base` is refused before anything is made behind it.
pub(super) fn private_dir(base: &Path, rel: &Path) -> Result<PathBuf, String> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut b = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    std::fs::create_dir_all(base).map_err(|e| format!("cannot create {}: {e}", base.display()))?;
    let mut dir = base.to_path_buf();
    for part in rel.components() {
        if !matches!(part, Component::Normal(_)) {
            return Err(format!("{} is not a plain relative path", rel.display()));
        }
        dir.push(part);
        match b.create(&dir) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(format!("cannot create {}: {e}", dir.display())),
            _ => {}
        }
        let meta = std::fs::symlink_metadata(&dir).map_err(|e| format!("cannot inspect {}: {e}", dir.display()))?;
        if is_link(&meta) || !meta.is_dir() {
            return Err(format!("{} is a link or not a folder", dir.display()));
        }
    }
    #[cfg(unix)]
    std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .map_err(|e| format!("cannot restrict {}: {e}", dir.display()))?;
    Ok(dir)
}

/// Deletes whatever is not one of `files`, folders included (`ffmpeg.exe.local` redirects DLL loading): a DLL planted
/// beside `ffmpeg.exe` would be loaded by it. A recent `.part` file is another instance writing (nothing loads it).
pub(super) fn remove_strangers(dir: &Path, files: &[Payload]) -> Result<(), String> {
    let list = |e| format!("cannot list {}: {e}", dir.display());
    for entry in std::fs::read_dir(dir).map_err(list)? {
        let entry = entry.map_err(list)?;
        let (name, path) = (entry.file_name(), entry.path());
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue }; // gone meanwhile
        let plain = meta.is_file() && !is_link(&meta);
        if plain && files.iter().any(|f| name == f.name) {
            continue;
        }
        let part = plain && Path::new(&name).extension().is_some_and(|e| e == "part");
        if part && !meta.modified().ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > STALE_PART) {
            continue;
        }
        let gone = if is_link(&meta) {
            std::fs::remove_file(&path).or_else(|_| std::fs::remove_dir(&path)) // the link, never its target
        } else if meta.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        match gone {
            Err(e) if !part && e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("cannot remove {}: {e}", path.display()))
            }
            _ => {}
        }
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

/// Opens `path` itself, never a link's target (locked against changes on Windows), and returns it only if the opened
/// file is a plain one with that SHA-256. The lock comes before the read, so nothing can swap the content in between.
fn verified(path: &Path, sha256: &str) -> Option<File> {
    let mut h = open_plain(path)?;
    let mut bytes = Vec::new();
    h.read_to_end(&mut bytes).ok()?;
    (crate::update::verify::sha256_hex(&bytes).ok()? == sha256).then_some(h)
}

/// `path` itself opened for reading (never a link's target, locked against changes on Windows), if it is a plain file.
pub(super) fn open_plain(path: &Path) -> Option<File> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.share_mode(1); // FILE_SHARE_READ: no write, delete or rename
        o.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut o, libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let h = o.open(path).ok()?;
    let meta = h.metadata().ok()?;
    (meta.is_file() && !is_link(&meta)).then_some(h)
}

/// `\\?\C:\x` as `C:\x` and `\\?\UNC\server\x` as `\\server\x`, the forms every program understands.
#[cfg(any(test, all(windows, feature = "embed-ffmpeg")))]
fn unverbatim(path: &str) -> String {
    match path.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest.to_string(),
        Some(rest) => rest.strip_prefix(r"UNC\").map_or_else(|| path.to_string(), |share| format!(r"\\{share}")),
        None => path.to_string(),
    }
}

#[cfg(all(windows, feature = "embed-ffmpeg"))]
mod built {
    use super::Payload;
    include!(concat!(env!("OUT_DIR"), "/payload.rs")); // `ID` and `FILES`, written by build.rs
}

/// `%LOCALAPPDATA%` as the shell knows it, not as the environment says.
#[cfg(windows)]
pub(super) fn local_app_data() -> Result<PathBuf, String> {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    let p = unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, None) }
        .map_err(|e| format!("cannot find the local application data folder: {e}"))?;
    let path = PathBuf::from(std::ffi::OsString::from_wide(unsafe { p.as_wide() }));
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    Ok(path)
}

/// Where the open file really is, whatever links its name went through.
#[cfg(all(windows, feature = "embed-ffmpeg"))]
fn final_path(file: &File) -> Result<PathBuf, String> {
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{GetFinalPathNameByHandleW, FILE_NAME_NORMALIZED};
    let mut buf = vec![0u16; 32768];
    let n = unsafe { GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()), &mut buf, FILE_NAME_NORMALIZED) } as usize;
    if n == 0 || n >= buf.len() {
        return Err(format!("cannot resolve the extracted file: {}", std::io::Error::last_os_error()));
    }
    let path = std::ffi::OsString::from_wide(&buf[..n]);
    Ok(path.to_str().map_or_else(|| PathBuf::from(&path), |s| PathBuf::from(unverbatim(s))))
}

/// Where the embedded copy of the helper `name` is, extracting and verifying once and rescanning on every call (every
/// spawn asks); `None` for a program that is not embedded. On failure the answer is a name no file can have, so
/// neither `PATH` nor a planted file is run instead.
#[cfg(all(windows, feature = "embed-ffmpeg"))]
pub(super) fn program(name: &str) -> Option<std::ffi::OsString> {
    use std::sync::Mutex;
    let file = format!("{name}.exe");
    let index = built::FILES.iter().position(|f| f.name == file)?;
    // the handles stay open for the life of the process: the verified files cannot change under us
    static HELD: Mutex<Vec<File>> = Mutex::new(Vec::new());
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    let done = local_app_data().and_then(|base| {
        let rel = Path::new("recorder-rs").join("bin").join(built::ID);
        ensure(&base, &rel, built::FILES, &mut held)?;
        let path = final_path(&held[index])?;
        remove_strangers(path.parent().ok_or("the extracted file has no folder")?, built::FILES)?;
        Ok(path.into_os_string())
    });
    Some(done.unwrap_or_else(|e| {
        eprintln!("embedded ffmpeg is not usable, {name} was not started: {e}");
        "?embedded-ffmpeg-unavailable".into()
    }))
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

    fn put(d: &Path) -> Result<Vec<File>, String> {
        install(d.parent().unwrap(), Path::new(d.file_name().unwrap()), FILES)
    }

    fn read(d: &Path, n: &str) -> Vec<u8> {
        std::fs::read(d.join(n)).unwrap()
    }

    #[test]
    fn extracts_every_file_into_a_folder_only_the_user_can_enter() {
        let d = scratch("new").join("a/b");
        assert_eq!(install(d.parent().unwrap().parent().unwrap(), Path::new("a/b"), FILES).unwrap().len(), 2);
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
        put(&d).unwrap();
        assert_eq!(read(&d, "ffmpeg.exe"), b"fake ffmpeg");
        assert!(!d.join("version.dll").exists(), "a stray DLL would be loaded by ffmpeg");
        // and again, once it is already there
        std::fs::write(d.join("ffprobe.exe"), b"evil").unwrap();
        put(&d).unwrap();
        assert_eq!(read(&d, "ffprobe.exe"), b"fake ffprobe");
    }

    #[test]
    fn content_that_does_not_match_its_recorded_hash_is_refused() {
        let d = scratch("bad");
        let bad = [Payload { name: "ffmpeg.exe", bytes: b"other", sha256: FILES[0].sha256 }];
        let e = install(&d, Path::new("x"), &bad).unwrap_err();
        assert!(e.contains("ffmpeg.exe"), "{e}");
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_is_a_link_is_refused_and_a_linked_file_is_not_followed() {
        let root = scratch("link");
        let (real, link) = (root.join("real"), root.join("link"));
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(put(&link).is_err());
        let victim = root.join("victim");
        std::fs::write(&victim, b"fake ffmpeg").unwrap();
        std::os::unix::fs::symlink(&victim, real.join("ffmpeg.exe")).unwrap();
        put(&real).unwrap();
        assert!(!std::fs::symlink_metadata(real.join("ffmpeg.exe")).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(victim).unwrap(), b"fake ffmpeg");
    }

    #[test]
    fn what_is_planted_after_the_first_extraction_is_gone_before_the_next_spawn() {
        let base = scratch("again");
        let d = base.join("bin");
        let mut held = Vec::new();
        ensure(&base, Path::new("bin"), FILES, &mut held).unwrap();
        std::fs::write(d.join("version.dll"), b"evil").unwrap();
        std::fs::create_dir_all(d.join("ffmpeg.exe.local/sub")).unwrap();
        ensure(&base, Path::new("bin"), FILES, &mut held).unwrap();
        assert!(!d.join("version.dll").exists());
        assert!(!d.join("ffmpeg.exe.local").exists());
        assert_eq!(held.len(), 2);
    }

    #[test]
    fn a_planted_folder_under_a_file_name_is_replaced_and_only_stale_part_files_go() {
        let d = scratch("parts");
        std::fs::create_dir_all(d.join("ffmpeg.exe/x")).unwrap();
        std::fs::write(d.join("old.1.part"), b"x").unwrap();
        std::fs::write(d.join("new.2.part"), b"x").unwrap();
        let old = std::time::SystemTime::now() - 2 * STALE_PART;
        File::options().write(true).open(d.join("old.1.part")).unwrap().set_modified(old).unwrap();
        put(&d).unwrap();
        assert_eq!(read(&d, "ffmpeg.exe"), b"fake ffmpeg");
        assert!(!d.join("old.1.part").exists());
        assert!(d.join("new.2.part").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_on_any_folder_below_the_base_is_refused_and_nothing_is_made_behind_it() {
        let base = scratch("ancestor");
        let elsewhere = base.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, base.join("recorder-rs")).unwrap();
        let e = install(&base, Path::new("recorder-rs/bin/id"), FILES).unwrap_err();
        assert!(e.contains("recorder-rs"), "{e}");
        assert!(!elsewhere.join("bin").exists());
    }

    #[test]
    fn verbatim_prefixes_are_removed() {
        assert_eq!(unverbatim(r"\\?\C:\a\f.exe"), r"C:\a\f.exe");
        assert_eq!(unverbatim(r"\\?\UNC\srv\s\f.exe"), r"\\srv\s\f.exe");
        assert_eq!(unverbatim(r"C:\f.exe"), r"C:\f.exe");
    }
}
