//! Single-instance locks: whoever holds a name keeps it until the process exits.

/// Takes the process-wide lock `name` for the life of the process; false when another process (a second instance) holds
/// it, or when no safe place for the lock exists (then the guarded work is skipped, never doubled).
pub fn lock(name: &str) -> bool {
    imp::lock(name)
}

/// The one lock taken before sweeping leftover recording parts. Every app shares it, whatever its app name, because
/// they all sweep the same default videos folder. It is the released recorder-rs's name, so old installs still exclude.
pub const PARTS_SWEEP: &str = "Local\\recorder-rs-parts-sweep";

/// The running app `app` listens on one named event per command word: true when one took it. Windows only; Unix has
/// `ui.sock`.
#[cfg(windows)]
pub fn signal(app: &str, word: &str) -> bool {
    use windows::Win32::System::Threading::{OpenEventW, SetEvent, EVENT_MODIFY_STATE};
    // SAFETY: the name outlives the call; the handle is owned here and closed by `Owned`.
    unsafe {
        let Ok(h) = OpenEventW(EVENT_MODIFY_STATE, false, &event_name(app, word)) else { return false };
        let h = windows::core::Owned::new(h);
        SetEvent(*h).is_ok()
    }
}

/// Creates the events of `words` and calls `on` with the index of each one signalled, on its own thread, until `on`
/// returns false.
#[cfg(windows)]
pub fn listen(app: &str, words: &[&str], mut on: impl FnMut(usize) -> bool + Send + 'static) -> Result<(), String> {
    use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{CreateEventW, WaitForMultipleObjects, INFINITE};
    let events = words
        .iter()
        // SAFETY: the name outlives the call. Auto-reset, not signalled; the handles live as long as the process.
        .map(|w| unsafe { CreateEventW(None, false, false, &event_name(app, w)) }.map(|h| h.0 as isize).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    std::thread::spawn(move || {
        let handles: Vec<HANDLE> = events.iter().map(|&h| HANDLE(h as _)).collect();
        loop {
            // SAFETY: every handle is open for the life of the process.
            let i = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) }.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
            if i >= handles.len() || !on(i) {
                return;
            }
        }
    });
    Ok(())
}

#[cfg(windows)]
fn event_name(app: &str, word: &str) -> windows::core::HSTRING {
    windows::core::HSTRING::from(format!("Local\\{app}-cmd-{word}"))
}

#[cfg(windows)]
mod imp {
    /// Takes a named mutex for the life of the process; false when another process (a second instance) holds it.
    pub fn lock(name: &str) -> bool {
        use windows::core::HSTRING;
        use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
        use windows::Win32::System::Threading::CreateMutexW;
        // the handle is never closed: the lock lasts until the process exits
        match unsafe { CreateMutexW(None, false, &HSTRING::from(name)) } {
            Ok(_) => (unsafe { GetLastError() }) != ERROR_ALREADY_EXISTS,
            Err(_) => false,
        }
    }
}

#[cfg(unix)]
mod imp {
    use std::fs::File;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
    use std::path::Path;
    use std::sync::Mutex;

    /// The held lock files: dropping one would release its lock, so they live until the process exits.
    pub(super) static HELD: Mutex<Vec<File>> = Mutex::new(Vec::new());

    pub fn lock(name: &str) -> bool {
        let Some(dir) = crate::platform::paths::lock_dir() else { return false };
        lock_in(&dir, name)
    }

    /// `flock` on `<dir>/<name>.lock` (dir created 0700, file 0600; both must belong to this user, carry no group/other bits and not be symlinks, else no lock). The kernel drops the lock when the process dies,
    /// so a crash never leaves a stale lock. The name is reduced to `[A-Za-z0-9_-]` so it cannot leave `dir`.
    pub(super) fn lock_in(dir: &Path, name: &str) -> bool {
        let file_name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
        if std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).is_err() {
            return false;
        }
        // SAFETY: geteuid has no arguments and no failure mode.
        let euid = unsafe { libc::geteuid() };
        // a real directory (not a symlink to somewhere else) that only this user can enter
        let private = |m: &std::fs::Metadata| m.uid() == euid && m.mode() & 0o077 == 0;
        match std::fs::symlink_metadata(dir) {
            Ok(m) if m.is_dir() && private(&m) => {}
            _ => return false,
        }
        // O_NOFOLLOW: a symlink planted at the lock path is an error (ELOOP), not a file elsewhere to lock
        let Ok(f) = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(dir.join(format!("{file_name}.lock")))
        else {
            return false;
        };
        // checked on the open descriptor, so the file cannot be swapped between check and use
        if !f.metadata().is_ok_and(|m| m.is_file() && private(&m)) {
            return false;
        }
        // SAFETY: `f` owns a valid open descriptor for the duration of the call.
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return false;
        }
        HELD.lock().unwrap_or_else(|e| e.into_inner()).push(f);
        true
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_parts_sweep_lock_is_the_released_one_on_every_os() {
        use crate::platform::paths::{lock_dir_on, Os};
        // what the released recorder-rs takes: changing either half lets an old install and a new app both sweep
        assert_eq!(super::PARTS_SWEEP, "Local\\recorder-rs-parts-sweep");
        let env = |k: &str| match k {
            "XDG_RUNTIME_DIR" => Some("/run/user/1000".to_string()),
            "TMPDIR" => Some("/var/T".to_string()),
            "HOME" => Some("/home/u".to_string()),
            _ => None,
        };
        assert_eq!(lock_dir_on(Os::Linux, &env), Some("/run/user/1000/recorder-rs".into()));
        assert_eq!(lock_dir_on(Os::Macos, &env), Some("/var/T/rs".into()));
        let home = |k: &str| (k == "HOME").then(|| "/home/u".to_string());
        assert_eq!(lock_dir_on(Os::Linux, &home), Some("/home/u/.local/state/recorder-rs".into()));
    }

    use super::*;

    #[cfg(windows)]
    #[test]
    fn second_lock_of_the_same_name_fails() {
        let name = format!("Local\\recorder-rs-test-{}", std::process::id());
        assert!(lock(&name), "first owner");
        assert!(!lock(&name), "a second instance must not sweep");
    }

    #[cfg(unix)]
    fn scratch(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("rs-lock-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[cfg(unix)]
    #[test]
    fn second_lock_of_the_same_name_fails() {
        let d = scratch("same");
        assert!(imp::lock_in(&d, "parts-sweep"), "first owner");
        assert!(!imp::lock_in(&d, "parts-sweep"), "a second instance must not sweep");
        assert!(imp::lock_in(&d, "other-name"), "names are independent");
        let _ = std::fs::remove_dir_all(d);
    }

    #[cfg(unix)]
    #[test]
    fn the_lock_dir_is_private_and_names_cannot_escape_it() {
        use std::os::unix::fs::PermissionsExt;
        let d = scratch("private").join("nested");
        assert!(imp::lock_in(&d, "Local\\../evil/name"));
        assert_eq!(std::fs::metadata(&d).unwrap().permissions().mode() & 0o777, 0o700);
        let names: Vec<_> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names.len(), 1, "{names:?}");
        assert!(names[0].ends_with(".lock") && !names[0].contains(['/', '\\']), "{names:?}");
        let mode = std::fs::metadata(d.join(&names[0])).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = std::fs::remove_dir_all(d.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn an_unwritable_dir_means_no_lock() {
        // a regular file where the directory should be
        let d = scratch("blocked");
        std::fs::create_dir_all(&d).unwrap();
        let file = d.join("file");
        std::fs::write(&file, b"x").unwrap();
        assert!(!imp::lock_in(&file.join("sub"), "x"));
        let _ = std::fs::remove_dir_all(d);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_lock_file_is_refused() {
        use std::os::unix::fs::symlink;
        let d = scratch("symfile");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::set_permissions(&d, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        let target = d.join("target");
        std::fs::write(&target, b"x").unwrap();
        symlink(&target, d.join("evil.lock")).unwrap();
        assert!(!imp::lock_in(&d, "evil"), "a planted symlink must not be followed");
        let _ = std::fs::remove_dir_all(d);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_lock_dir_is_refused() {
        let d = scratch("symdir");
        let real = d.join("real");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::set_permissions(&real, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink(&real, d.join("link")).unwrap();
        assert!(!imp::lock_in(&d.join("link"), "x"), "the lock dir itself must not be a symlink");
        assert!(imp::lock_in(&real, "x"), "control: the real directory works");
        let _ = std::fs::remove_dir_all(d);
    }

    #[cfg(unix)]
    #[test]
    fn a_dir_or_file_that_others_can_use_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let d = scratch("loose");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!imp::lock_in(&d, "x"), "0755 dir");
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(d.join("y.lock"), b"").unwrap();
        std::fs::set_permissions(d.join("y.lock"), std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!imp::lock_in(&d, "y"), "0644 lock file");
        assert!(imp::lock_in(&d, "z"), "control: private dir and file");
        // a directory owned by another user cannot be made in a test without privileges: the uid check is
        // `st_uid == geteuid()` on the same metadata
        let _ = std::fs::remove_dir_all(d);
    }

    #[cfg(unix)]
    #[test]
    fn the_lock_fd_is_close_on_exec() {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::MetadataExt;
        let d = scratch("cloexec");
        assert!(imp::lock_in(&d, "c"));
        let ino = std::fs::metadata(d.join("c.lock")).unwrap().ino();
        let held = imp::HELD.lock().unwrap_or_else(|e| e.into_inner());
        let f = held.iter().find(|f| f.metadata().map(|m| m.ino()).ok() == Some(ino)).expect("the lock file is held");
        // SAFETY: fcntl(F_GETFD) on a descriptor `f` owns
        let flags = unsafe { libc::fcntl(f.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0 && flags & libc::FD_CLOEXEC != 0, "a child process must not inherit (and so keep) the lock: {flags}");
        drop(held);
        let _ = std::fs::remove_dir_all(d);
    }
}
