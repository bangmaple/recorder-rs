use super::{UpdateError, MAX_EXE};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub trait Installer: Send + Sync {
    fn install(&self, new_exe: &Path) -> Result<(), UpdateError>;
}

pub trait Relauncher: Send + Sync {
    fn relaunch(&self, exe: &Path) -> Result<(), UpdateError>;
}

pub const DETACHED_PROCESS: u32 = 0x0000_0008;
pub const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
pub const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

const OLD_SLOTS: u32 = 9;
const RETRIES: u32 = 3;
const RETRY_WAIT: Duration = Duration::from_millis(200);

fn with_suffix(exe: &Path, suffix: &str) -> PathBuf {
    let mut s = exe.as_os_str().to_owned();
    s.push(suffix);
    s.into()
}

pub fn new_path(exe: &Path) -> PathBuf {
    with_suffix(exe, ".new")
}

pub fn part_path(exe: &Path) -> PathBuf {
    with_suffix(exe, ".new.part")
}

fn old_path(exe: &Path, n: u32) -> PathBuf {
    if n == 0 {
        with_suffix(exe, ".old")
    } else {
        with_suffix(exe, &format!(".old.{n}"))
    }
}

/// Best effort: removes `<exe>.old`, `<exe>.old.1..=9`, `.new`, `.new.part`. Never the exe, never a directory.
pub fn cleanup_stale(exe: &Path) {
    for p in [part_path(exe), new_path(exe)].into_iter().chain((0..=OLD_SLOTS).map(|n| old_path(exe, n))) {
        let _ = std::fs::remove_file(p);
    }
}

fn check_exe(path: &Path) -> Result<(), UpdateError> {
    let bad = |m: &str| UpdateError::Install(m.to_string());
    let md = std::fs::symlink_metadata(path).map_err(|e| UpdateError::Install(format!("update file missing: {e}")))?;
    if !md.file_type().is_file() {
        return Err(bad("update file is not a regular file"));
    }
    let mut f = std::fs::File::open(path).map_err(|e| UpdateError::Install(format!("update file missing: {e}")))?;
    let len = f.metadata().map_err(|e| UpdateError::Install(e.to_string()))?.len();
    if len > MAX_EXE {
        return Err(bad("update file has a bad size"));
    }
    let mut mz = [0u8; 2];
    if f.read_exact(&mut mz).is_err() || &mz != b"MZ" {
        return Err(bad("update file is not a Windows program"));
    }
    Ok(())
}

// AV scanners briefly hold fresh files: sharing violation (32), lock violation (33), access denied (5).
fn retry(op: &mut dyn FnMut() -> io::Result<()>, sleep: &mut dyn FnMut(Duration)) -> io::Result<()> {
    let mut n = 0;
    loop {
        match op() {
            Err(e) if n < RETRIES && matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                n += 1;
                sleep(RETRY_WAIT);
            }
            r => return r,
        }
    }
}

pub struct FileInstaller {
    pub exe: PathBuf,
}

impl FileInstaller {
    pub fn install_with(
        &self,
        new: &Path,
        rename: &mut dyn FnMut(&Path, &Path) -> io::Result<()>,
        sleep: &mut dyn FnMut(Duration),
    ) -> Result<(), UpdateError> {
        let exe = &self.exe;
        if new != new_path(exe) {
            return Err(UpdateError::Install("update file is not next to the app".into()));
        }
        check_exe(new)?;
        let dir = exe.parent().unwrap_or(Path::new("."));
        let old = (0..=OLD_SLOTS)
            .map(|n| old_path(exe, n))
            .find(|p| {
                let _ = std::fs::remove_file(p);
                std::fs::symlink_metadata(p).is_err()
            })
            .ok_or_else(|| UpdateError::Install(format!("cannot clear old copies in {}", dir.display())))?;
        if let Err(e) = retry(&mut || rename(exe, &old), sleep) {
            return Err(if e.kind() == io::ErrorKind::PermissionDenied {
                UpdateError::NoWriteAccess(dir.display().to_string())
            } else {
                UpdateError::Install(format!("cannot move the running app aside: {e}"))
            });
        }
        if let Err(e) = retry(&mut || rename(new, exe), sleep) {
            return Err(match retry(&mut || rename(&old, exe), sleep) {
                Ok(()) => UpdateError::Install(format!("cannot place the new version: {e}")),
                Err(r) => UpdateError::RestoreFailed(format!("cannot place the new version: {e}; restore failed: {r}; rename {} to {}", old.display(), exe.display())),
            });
        }
        Ok(())
    }
}


pub fn relaunch_flags(breakaway: bool) -> u32 {
    DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | if breakaway { CREATE_BREAKAWAY_FROM_JOB } else { 0 }
}

/// Tries breakaway first; a parent job that forbids breakaway answers access denied (5), then retries without.
pub fn spawn_with_fallback(spawn: &mut dyn FnMut(u32) -> io::Result<()>) -> Result<(), UpdateError> {
    match spawn(relaunch_flags(true)) {
        Err(e) if e.raw_os_error() == Some(5) => spawn(relaunch_flags(false)),
        r => r,
    }
    .map_err(|e| UpdateError::Install(format!("restart failed: {e}")))
}

/// Never assigned to `kill_on_close_job`: the relaunched app must outlive this process.
pub struct DetachedRelauncher;


/// What an install or restart answers where the app does not update itself.
pub const SELF_UPDATE_UNAVAILABLE: &str = "Updates come from your package manager"; // tr

#[cfg(windows)]
mod real {
    use super::*;

    impl Installer for FileInstaller {
        fn install(&self, new_exe: &Path) -> Result<(), UpdateError> {
            self.install_with(new_exe, &mut |a, b| std::fs::rename(a, b), &mut std::thread::sleep)
        }
    }

    impl Relauncher for DetachedRelauncher {
        fn relaunch(&self, exe: &Path) -> Result<(), UpdateError> {
            use std::os::windows::process::CommandExt;
            use std::process::{Command, Stdio};
            spawn_with_fallback(&mut |flags| {
                let mut c = Command::new(exe);
                if let Some(dir) = exe.parent() {
                    c.current_dir(dir);
                }
                c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(flags).spawn().map(drop)
            })
        }
    }
}

#[cfg(not(windows))]
mod real {
    use super::*;

    impl Installer for FileInstaller {
        fn install(&self, _new_exe: &Path) -> Result<(), UpdateError> {
            Err(UpdateError::Install(SELF_UPDATE_UNAVAILABLE.into()))
        }
    }

    impl Relauncher for DetachedRelauncher {
        fn relaunch(&self, _exe: &Path) -> Result<(), UpdateError> {
            Err(UpdateError::Install(SELF_UPDATE_UNAVAILABLE.into()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const OLD: &[u8] = b"MZold";
    const NEW: &[u8] = b"MZnew";

    fn setup(name: &str) -> (PathBuf, PathBuf) {
        let d = std::env::temp_dir().join(format!("recorder-test-{}-install-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let exe = d.join("recorder-rs.exe");
        fs::write(&exe, OLD).unwrap();
        fs::write(new_path(&exe), NEW).unwrap();
        (d, exe)
    }

    fn real(a: &Path, b: &Path) -> io::Result<()> {
        fs::rename(a, b)
    }

    fn inst(exe: &Path) -> FileInstaller {
        FileInstaller { exe: exe.to_path_buf() }
    }

    fn no_sleep(_: Duration) {}

    #[cfg(windows)]
    #[test]
    fn install_swaps_and_keeps_old() {
        let (d, exe) = setup("swap");
        inst(&exe).install(&new_path(&exe)).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), NEW);
        assert_eq!(fs::read(old_path(&exe, 0)).unwrap(), OLD);
        assert!(!new_path(&exe).exists());
        cleanup_stale(&exe);
        assert!(!old_path(&exe, 0).exists());
        assert_eq!(fs::read(&exe).unwrap(), NEW);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn install_rolls_back_when_second_rename_fails() {
        let (d, exe) = setup("rollback");
        let mut calls = 0;
        let r = inst(&exe).install_with(
            &new_path(&exe),
            &mut |a, b| {
                calls += 1;
                if calls == 2 {
                    Err(io::Error::from(io::ErrorKind::Other))
                } else {
                    real(a, b)
                }
            },
            &mut no_sleep,
        );
        assert!(matches!(r, Err(UpdateError::Install(_))), "{r:?}");
        assert_eq!(fs::read(&exe).unwrap(), OLD);
        assert_eq!(fs::read(new_path(&exe)).unwrap(), NEW);
        assert!(!old_path(&exe, 0).exists());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn failed_rollback_names_both_files() {
        let (d, exe) = setup("rollback-fails");
        let mut calls = 0;
        let r = inst(&exe).install_with(
            &new_path(&exe),
            &mut |a, b| {
                calls += 1;
                if calls == 1 {
                    real(a, b)
                } else {
                    Err(io::Error::from(io::ErrorKind::Other))
                }
            },
            &mut no_sleep,
        );
        let Err(UpdateError::RestoreFailed(m)) = r else { panic!("{r:?}") };
        assert!(m.contains(&old_path(&exe, 0).display().to_string()), "{m}");
        fs::remove_dir_all(d).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn install_uses_numbered_old_when_old_locked() {
        let (d, exe) = setup("numbered");
        fs::create_dir(old_path(&exe, 0)).unwrap();
        fs::write(old_path(&exe, 0).join("keep"), b"x").unwrap();
        inst(&exe).install(&new_path(&exe)).unwrap();
        assert_eq!(fs::read(old_path(&exe, 1)).unwrap(), OLD);
        assert_eq!(fs::read(&exe).unwrap(), NEW);
        assert!(old_path(&exe, 0).join("keep").exists());
        fs::remove_dir_all(d).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn stale_old_file_is_replaced() {
        let (d, exe) = setup("stale-old");
        fs::write(old_path(&exe, 0), b"MZstale").unwrap();
        inst(&exe).install(&new_path(&exe)).unwrap();
        assert_eq!(fs::read(old_path(&exe, 0)).unwrap(), OLD);
        assert!(!old_path(&exe, 1).exists());
        fs::remove_dir_all(d).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn all_old_slots_blocked_fails_before_touching_exe() {
        let (d, exe) = setup("slots");
        for n in 0..=OLD_SLOTS {
            fs::create_dir_all(old_path(&exe, n).join("keep")).unwrap();
        }
        let r = inst(&exe).install(&new_path(&exe));
        assert!(matches!(r, Err(UpdateError::Install(ref m)) if m.contains("old copies")), "{r:?}");
        assert_eq!(fs::read(&exe).unwrap(), OLD);
        fs::remove_dir_all(d).unwrap();
    }

    /// ERROR_ACCESS_DENIED on Windows, EACCES elsewhere.
    const DENIED: i32 = if cfg!(windows) { 5 } else { 13 };

    #[test]
    fn install_into_readonly_dir_reports_manual_download() {
        let (d, exe) = setup("readonly");
        let mut sleeps = 0;
        let r = inst(&exe).install_with(
            &new_path(&exe),
            &mut |_, _| Err(io::Error::from_raw_os_error(DENIED)),
            &mut |_| sleeps += 1,
        );
        let Err(UpdateError::NoWriteAccess(m)) = r else { panic!("{r:?}") };
        assert!(m.contains(&d.display().to_string()), "{m}");
        // Windows retries "access denied" (an AV scanner may hold the file); EACCES on unix is final
        assert_eq!(sleeps, if cfg!(windows) { RETRIES } else { 0 });
        assert_eq!(fs::read(&exe).unwrap(), OLD);
        assert_eq!(fs::read(new_path(&exe)).unwrap(), NEW);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn transient_lock_is_retried() {
        let (d, exe) = setup("av-lock");
        let mut fails = 2;
        let mut waited = Duration::ZERO;
        inst(&exe)
            .install_with(
                &new_path(&exe),
                &mut |a, b| {
                    if b == exe.as_path() && fails > 0 {
                        fails -= 1;
                        Err(io::Error::from_raw_os_error(32))
                    } else {
                        real(a, b)
                    }
                },
                &mut |t| waited += t,
            )
            .unwrap();
        assert_eq!(waited, RETRY_WAIT * 2);
        assert_eq!(fs::read(&exe).unwrap(), NEW);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn non_transient_error_is_not_retried() {
        let (d, exe) = setup("no-retry");
        let mut sleeps = 0;
        let r = inst(&exe).install_with(&new_path(&exe), &mut |_, _| Err(io::Error::from_raw_os_error(2)), &mut |_| sleeps += 1);
        assert!(r.is_err());
        assert_eq!(sleeps, 0);
        fs::remove_dir_all(d).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn rejects_empty_non_mz_and_oversize() {
        let (d, exe) = setup("sanity");
        let new = new_path(&exe);
        for bytes in [&b""[..], b"M", b"PK\x03\x04", b"ZM"] {
            fs::write(&new, bytes).unwrap();
            assert!(inst(&exe).install(&new).is_err(), "{bytes:?}");
        }
        fs::write(&new, b"MZ").unwrap();
        fs::File::options().write(true).open(&new).unwrap().set_len(MAX_EXE + 1).unwrap();
        assert!(inst(&exe).install(&new).is_err());
        assert_eq!(fs::read(&exe).unwrap(), OLD);
        assert!(!old_path(&exe, 0).exists());
        fs::remove_dir_all(d).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn rejects_symlink_and_directory_as_new_file() {
        let (d, exe) = setup("symlink");
        let new = new_path(&exe);
        let target = d.join("target.exe");
        fs::write(&target, NEW).unwrap();
        fs::remove_file(&new).unwrap();
        match std::os::windows::fs::symlink_file(&target, &new) {
            Ok(()) => {
                assert!(matches!(inst(&exe).install(&new), Err(UpdateError::Install(ref m)) if m.contains("regular file")));
                assert_eq!(fs::read(&exe).unwrap(), OLD);
                fs::remove_file(&new).unwrap();
            }
            Err(e) => {
                assert!(std::env::var_os("REQUIRE_SYMLINK").is_none_or(|v| v != "1"), "symlink not creatable ({e}) and REQUIRE_SYMLINK=1");
                eprintln!("symlink not creatable here ({e}); symlink case skipped")
            }
        }
        fs::create_dir(&new).unwrap();
        assert!(inst(&exe).install(&new).is_err());
        assert_eq!(fs::read(&exe).unwrap(), OLD);
        fs::remove_dir_all(d).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn rejects_file_not_next_to_exe() {
        let (d, exe) = setup("elsewhere");
        let other = d.join("other.exe");
        fs::write(&other, NEW).unwrap();
        assert!(inst(&exe).install(&other).is_err());
        assert!(inst(&exe).install(&exe).is_err());
        assert_eq!(fs::read(&exe).unwrap(), OLD);
        assert_eq!(fs::read(&other).unwrap(), NEW);
        fs::remove_dir_all(d).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn second_install_fails_cleanly() {
        let (d, exe) = setup("twice");
        inst(&exe).install(&new_path(&exe)).unwrap();
        assert!(inst(&exe).install(&new_path(&exe)).is_err());
        assert_eq!(fs::read(&exe).unwrap(), NEW);
        assert_eq!(fs::read(old_path(&exe, 0)).unwrap(), OLD);
        fs::remove_dir_all(d).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn odd_and_verbatim_paths() {
        let (d, _) = setup("odd");
        let dir = d.join("dir with spaces o'k ünï 日本");
        fs::create_dir(&dir).unwrap();
        let exe = fs::canonicalize(&dir).unwrap().join("recorder-rs.exe");
        assert!(exe.as_os_str().to_string_lossy().starts_with(r"\\?\"));
        fs::write(&exe, OLD).unwrap();
        fs::write(new_path(&exe), NEW).unwrap();
        inst(&exe).install(&new_path(&exe)).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), NEW);
        cleanup_stale(&exe);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn cleanup_removes_part_new_and_old_but_not_exe() {
        let (d, exe) = setup("cleanup");
        fs::write(part_path(&exe), b"p").unwrap();
        for n in 0..=OLD_SLOTS {
            fs::write(old_path(&exe, n), b"o").unwrap();
        }
        let decoys = ["recorder-rs.exe.old.txt", "recorder-rs.old", "recorder-rs.exe.old.10", "other.exe", "other.exe.old", "recorder-rs.exe.new.bak"];
        for n in decoys {
            fs::write(d.join(n), b"d").unwrap();
        }
        cleanup_stale(&exe);
        let mut left: Vec<String> = fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        let mut want: Vec<String> = decoys.iter().map(|s| s.to_string()).chain(["recorder-rs.exe".to_string()]).collect();
        want.sort();
        assert_eq!(left, want);
        assert_eq!(fs::read(&exe).unwrap(), OLD);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn running_exe_can_be_renamed() {
        let me = std::env::current_exe().unwrap();
        let aside = with_suffix(&me, &format!(".{}.old", std::process::id()));
        fs::rename(&me, &aside).unwrap();
        fs::rename(&aside, &me).unwrap();
    }

    #[test]
    fn relaunch_flag_values() {
        assert_eq!(relaunch_flags(true), 0x0100_0208);
        assert_eq!(relaunch_flags(false), 0x208);
    }

    #[test]
    fn fallback_retries_without_breakaway_on_access_denied() {
        let mut seen = vec![];
        spawn_with_fallback(&mut |f| {
            seen.push(f);
            if seen.len() == 1 {
                Err(io::Error::from_raw_os_error(5))
            } else {
                Ok(())
            }
        })
        .unwrap();
        assert_eq!(seen, [0x0100_0208, 0x208]);

        let mut seen = vec![];
        let r = spawn_with_fallback(&mut |f| {
            seen.push(f);
            Err(io::Error::from_raw_os_error(2))
        });
        assert!(matches!(r, Err(UpdateError::Install(_))));
        assert_eq!(seen, [0x0100_0208]);
    }

    #[cfg(not(windows))]
    #[test]
    fn self_update_is_unavailable_off_windows() {
        let (d, exe) = setup("unavailable");
        assert_eq!(inst(&exe).install(&new_path(&exe)), Err(UpdateError::Install(SELF_UPDATE_UNAVAILABLE.into())));
        assert_eq!(DetachedRelauncher.relaunch(&exe), Err(UpdateError::Install(SELF_UPDATE_UNAVAILABLE.into())));
        assert_eq!(fs::read(&exe).unwrap(), OLD, "nothing was touched");
        fs::remove_dir_all(d).unwrap();
    }
}
