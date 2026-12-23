//! Token file rules on unix. Every check is made on an open file descriptor (`fstat`), never on a path that could
//! be swapped between the check and the use, and no path component after the folder is ever followed as a link:
//! the folder is opened with `O_NOFOLLOW|O_DIRECTORY`, the file is created and renamed relative to that descriptor.

use super::token::{token_ok, TOKEN_LEN};
use nix::fcntl::{open, openat, renameat, OFlag};
use nix::sys::stat::{fchmod, fstat, Mode};
use nix::unistd::{geteuid, unlinkat, UnlinkatFlags};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::path::Path;

/// A token file: a regular file of ours that nobody else can use (mode `0600` or tighter, no setuid/sticky bits).
pub(super) fn file_ok(mode: u32, is_file: bool, uid: u32, euid: u32) -> bool {
    is_file && uid == euid && mode & 0o7777 & !0o600 == 0
}

/// The token folder: a real directory of ours that no group or other can enter.
pub(super) fn dir_ok(mode: u32, is_dir: bool, uid: u32, euid: u32) -> bool {
    is_dir && uid == euid && mode & 0o077 == 0
}

fn euid() -> u32 {
    geteuid().as_raw()
}

/// An error mapper that keeps the operation and the path in the message.
fn io<'a>(op: &'static str, path: &'a Path) -> impl Fn(nix::errno::Errno) -> String + 'a {
    move |e| format!("{op} {}: {}", path.display(), std::io::Error::from_raw_os_error(e as i32))
}

const FOLDER: &str = "the token folder must be a real folder owned by you with mode 0700";

/// Opens `dir` without following a link; creates it `0700` (parents with the default mode) when it is missing.
/// An existing folder with another owner or a wider mode is refused, never "fixed".
#[allow(clippy::unnecessary_cast, reason = "mode_t and nlink_t widths differ per unix; the cast is needed off Linux")]
fn open_private_dir(dir: &Path, create: bool) -> Result<OwnedFd, String> {
    let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let mut created = false;
    if create {
        use std::os::unix::fs::DirBuilderExt;
        if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        match std::fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => created = true,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {e}", dir.display())),
        }
    }
    let fd = open(dir, flags, Mode::empty()).map_err(|e| format!("{} ({FOLDER})", io("open", dir)(e)))?;
    if created {
        // the mode given to `mkdir` is cut by the umask
        fchmod(&fd, Mode::from_bits_truncate(0o700)).map_err(io("chmod", dir))?;
    }
    let st = fstat(&fd).map_err(io("stat", dir))?;
    if !dir_ok(st.st_mode as u32, st.st_mode as u32 & libc::S_IFMT as u32 == libc::S_IFDIR as u32, st.st_uid, euid()) {
        return Err(format!("{}: {FOLDER}", dir.display()));
    }
    Ok(fd)
}

/// Narrows this app's own token folder to `0700`; only a real folder of ours, through its descriptor (never a link's
/// target). Anything else is left for `write` to refuse.
#[allow(clippy::unnecessary_cast, reason = "mode_t widths differ per unix")]
pub(crate) fn tighten_own_dir(dir: &Path) {
    let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let Ok(fd) = open(dir, flags, Mode::empty()) else { return };
    if fstat(&fd).is_ok_and(|st| st.st_uid == euid() && st.st_mode as u32 & 0o077 != 0) {
        let _ = fchmod(&fd, Mode::from_bits_truncate(0o700));
    }
}

pub(super) fn write(path: &Path, token: &str) -> Result<(), String> {
    if !token_ok(token) {
        return Err("malformed token".into());
    }
    write_via(path, token.as_bytes(), ".tmp")
}

/// Like the token write, with a temp name of its own, so two writers never take each other's file.
#[cfg(feature = "remote")]
pub(super) fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    write_via(path, bytes, &super::token::temp_suffix())
}

/// Temp file (`create_new`, `0600`, no link followed) in the verified folder, then a rename over `path`.
#[allow(clippy::unnecessary_cast, reason = "mode_t and nlink_t widths differ per unix; the cast is needed off Linux")]
fn write_via(path: &Path, bytes: &[u8], suffix: &str) -> Result<(), String> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = path.file_name().ok_or("token path has no file name")?;
    let mut tmp_name = name.to_owned();
    tmp_name.push(suffix);
    let tmp_path = path.with_file_name(&tmp_name);
    let tmp = tmp_name.as_os_str();
    let dfd = open_private_dir(dir, true)?;
    // a stale temp file (crash) is removed first; `O_EXCL` below proves the file we write is a fresh one of ours
    match unlinkat(&dfd, tmp, UnlinkatFlags::NoRemoveDir) {
        Ok(()) | Err(nix::errno::Errno::ENOENT) => {}
        Err(e) => return Err(io("remove", &tmp_path)(e)),
    }
    let run = || -> Result<(), String> {
        let fd = openat(&dfd, tmp, OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC, Mode::from_bits_truncate(0o600)).map_err(io("create", &tmp_path))?;
        fchmod(&fd, Mode::from_bits_truncate(0o600)).map_err(io("chmod", path))?;
        let st = fstat(&fd).map_err(io("stat", path))?;
        if !file_ok(st.st_mode as u32, st.st_mode as u32 & libc::S_IFMT as u32 == libc::S_IFREG as u32, st.st_uid, euid()) || st.st_mode as u32 & 0o777 != 0o600 {
            return Err("the token file was not created with mode 0600 for this user".into());
        }
        let mut f = File::from(fd);
        f.write_all(bytes).and_then(|_| f.sync_all()).map_err(|e| e.to_string())?;
        drop(f);
        renameat(&dfd, tmp, &dfd, name).map_err(io("rename to", path))
    };
    let r = run();
    if r.is_err() {
        let _ = unlinkat(&dfd, tmp, UnlinkatFlags::NoRemoveDir);
    }
    r
}

/// Refuses a symlink, a non-regular file (a FIFO is never opened for reading), another owner and a mode wider than `0600`.
#[allow(clippy::unnecessary_cast, reason = "mode_t and nlink_t widths differ per unix; the cast is needed off Linux")]
pub(super) fn read(path: &Path) -> Result<String, String> {
    let s = read_private(path, TOKEN_LEN as u64 + 8)?;
    let t = s.trim_end_matches(['\r', '\n']);
    if token_ok(t) { Ok(t.to_string()) } else { Err("malformed token file".into()) }
}

/// The text of a file that passes the rules of `read`, at most `max` bytes.
#[allow(clippy::unnecessary_cast, reason = "mode_t and nlink_t widths differ per unix; the cast is needed off Linux")]
pub(super) fn read_private(path: &Path, max: u64) -> Result<String, String> {
    let fd = open(path, OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC, Mode::empty()).map_err(io("open", path))?;
    let st = fstat(&fd).map_err(io("stat", path))?;
    if !file_ok(st.st_mode as u32, st.st_mode as u32 & libc::S_IFMT as u32 == libc::S_IFREG as u32, st.st_uid, euid()) || st.st_nlink != 1 {
        return Err("the token file is not a regular file of yours with mode 0600 and a single link".into());
    }
    let mut s = String::new();
    File::from(fd).take(max).read_to_string(&mut s).map_err(|e| e.to_string())?;
    Ok(s)
}
