//! Single-instance locks: whoever holds a name keeps it until the process exits.

/// Takes the process-wide lock `name` for the life of the process; false when another process (a second instance) holds
/// it, or when no safe place for the lock exists (then the guarded work is skipped, never doubled).
pub fn lock(name: &str) -> bool {
    imp::lock(name)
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
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    use std::path::Path;
    use std::sync::Mutex;

    /// The held lock files: dropping one would release its lock, so they live until the process exits.
    static HELD: Mutex<Vec<File>> = Mutex::new(Vec::new());

    pub fn lock(name: &str) -> bool {
        // the runtime dir is per login session and private; the state dir is the fallback for a missing one
        let Some(dir) = crate::platform::paths::runtime_dir().or_else(crate::platform::paths::state_dir) else { return false };
        lock_in(&dir, name)
    }

    /// `flock` on `<dir>/<name>.lock` (dir created 0700, file 0600). The kernel drops the lock when the process dies,
    /// so a crash never leaves a stale lock. The name is reduced to `[A-Za-z0-9_-]` so it cannot leave `dir`.
    pub(super) fn lock_in(dir: &Path, name: &str) -> bool {
        let file_name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
        if std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).is_err() {
            return false;
        }
        let Ok(f) = File::options().read(true).write(true).create(true).truncate(false).mode(0o600).open(dir.join(format!("{file_name}.lock"))) else {
            return false;
        };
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
}
