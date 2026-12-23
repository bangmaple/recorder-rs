//! Questions about the volume a file lives on, asked before an agent deletes or exports there.
use std::path::Path;

/// True only when the file's volume has a trash the delete can use: anywhere else the trash call may delete for good
/// or ask a question nobody sees. (Windows: a fixed drive with a Recycle Bin.)
pub fn has_trash(p: &Path) -> bool {
    imp::has_trash(p)
}

/// Bytes free to this user on the volume holding `dir`; `None` when it cannot be read (including a missing path).
pub fn free_bytes(dir: &Path) -> Option<u64> {
    imp::free_bytes(dir)
}

/// Whether the Recycle Bin keeps a file of `size` bytes, from its settings: the per-volume "don't move files to the
/// Recycle Bin", the policy that turns it off, and its capacity in MiB. Otherwise the shell deletes for good, silently.
#[cfg_attr(not(windows), allow(dead_code))]
fn bin_takes(size: u64, nuke_on_delete: Option<u32>, policy_off: Option<u32>, max_mb: Option<u32>) -> bool {
    nuke_on_delete.unwrap_or(0) == 0 && policy_off.unwrap_or(0) == 0 && max_mb.is_none_or(|mb| size <= u64::from(mb) << 20)
}

#[cfg(test)]
mod bin_tests {
    use super::bin_takes;

    #[test]
    fn a_disabled_or_too_small_recycle_bin_takes_nothing() {
        let mb = 1024 * 1024;
        assert!(bin_takes(10 * mb, None, None, None), "nothing recorded: the bin is on");
        assert!(bin_takes(10 * mb, Some(0), Some(0), Some(10)));
        assert!(!bin_takes(10 * mb + 1, Some(0), Some(0), Some(10)), "larger than the bin");
        assert!(!bin_takes(1, Some(1), None, None), "\"don't move files to the Recycle Bin\"");
        assert!(!bin_takes(1, None, Some(1), None), "switched off by policy");
    }
}

#[cfg(windows)]
mod imp {
    use std::path::{Path, PathBuf};
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeNameForVolumeMountPointW};
    use windows::Win32::System::Registry::{RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD};
    use windows::Win32::UI::Shell::{SHQueryRecycleBinW, SHQUERYRBINFO};

    const DRIVE_FIXED: u32 = 3;

    /// `C:\` for `C:\x\a.mp4` (also for `\?\C:\...`); `None` for a path with no drive letter (a network share).
    pub(super) fn drive_root(p: &Path) -> Option<PathBuf> {
        let s = p.to_str()?;
        let s = s.strip_prefix(r"\?\").unwrap_or(s);
        let b = s.as_bytes();
        (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':').then(|| PathBuf::from(format!("{}:\\", &s[..1])))
    }

    fn wide(p: &Path) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        p.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    /// True only when the file's volume is a fixed drive that has a Recycle Bin: anywhere else the trash call may delete
    /// for good or ask a question nobody sees.
    pub fn has_trash(p: &Path) -> bool {
        let Some(root) = drive_root(p) else { return false };
        let w = wide(&root);
        // SAFETY: `w` is a NUL-terminated wide string that outlives both calls; `info` is a valid out struct.
        unsafe {
            if GetDriveTypeW(PCWSTR(w.as_ptr())) != DRIVE_FIXED {
                return false;
            }
            let mut info = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
            if SHQueryRecycleBinW(PCWSTR(w.as_ptr()), &mut info).is_err() {
                return false;
            }
        }
        let size = std::fs::metadata(p).map_or(0, |m| m.len());
        bin_settings_take(&root, size)
    }

    /// Reads the settings `bin_takes` judges.
    fn bin_settings_take(root: &Path, size: u64) -> bool {
        const EXPLORER: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume";
        const POLICY: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
        let policy = dword(HKEY_CURRENT_USER, POLICY, "NoRecycleFiles")
            .filter(|v| *v != 0)
            .or_else(|| dword(HKEY_LOCAL_MACHINE, POLICY, "NoRecycleFiles"));
        let mut name = [0u16; 64];
        let w = wide(root);
        // SAFETY: `w` is NUL-terminated and outlives the call; `name` is a writable buffer of the stated length.
        let volume = unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(w.as_ptr()), &mut name) }.ok().and_then(|()| {
            let s = String::from_utf16_lossy(&name);
            // `\\?\Volume{guid}\`
            Some(s[s.find('{')?..=s.find('}')?].to_string())
        });
        let key = volume.map(|guid| format!(r"{EXPLORER}\{guid}"));
        let of = |value| key.as_deref().and_then(|k| dword(HKEY_CURRENT_USER, k, value));
        super::bin_takes(size, of("NukeOnDelete"), policy, of("MaxCapacity"))
    }

    fn dword(hive: HKEY, key: &str, value: &str) -> Option<u32> {
        let (key, value) = (HSTRING::from(key), HSTRING::from(value));
        let (mut out, mut len) = (0u32, 4u32);
        // SAFETY: the strings are NUL-terminated and live through the call; `out` holds the 4 bytes `len` states.
        let done = unsafe {
            RegGetValueW(hive, &key, &value, RRF_RT_REG_DWORD, None, Some((&mut out as *mut u32).cast()), Some(&mut len))
        };
        done.is_ok().then_some(out)
    }

    /// Bytes free to this user on the volume holding `dir`; `None` when it cannot be read.
    pub fn free_bytes(dir: &Path) -> Option<u64> {
        let w = wide(dir);
        let mut free = 0u64;
        // SAFETY: `w` is NUL-terminated and outlives the call; `free` is a valid out pointer.
        unsafe { GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), Some(&mut free), None, None).ok()? };
        Some(free)
    }
}

#[cfg(unix)]
mod imp {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};

    /// The directory whose volume hosts the user's own trash (`$XDG_DATA_HOME/Trash`, macOS `~/.Trash`).
    fn home_anchor() -> Option<PathBuf> {
        if cfg!(target_os = "macos") {
            dirs::home_dir()
        } else {
            dirs::data_dir()
        }
    }

    pub fn has_trash(p: &Path) -> bool {
        // SAFETY: getuid has no failure mode and no arguments.
        has_trash_with(p, home_anchor().as_deref(), unsafe { libc::getuid() })
    }

    /// The device of `p` or, when `p` does not exist yet, of its nearest existing ancestor.
    fn device_of_nearest(p: &Path) -> Option<u64> {
        p.ancestors().find_map(|a| std::fs::metadata(a).ok()).map(|m| m.dev())
    }

    /// `home_anchor` is the user's data dir: a file on its volume uses the home trash (the `trash` crate creates it on
    /// demand). Any other volume needs a per-volume trash that already exists at its mount point (`.Trash-<uid>` or
    /// the sticky `.Trash/<uid>`): this never guesses that one could be created.
    pub(super) fn has_trash_with(p: &Path, home_anchor: Option<&Path>, uid: u32) -> bool {
        // resolve the directory but not the last component: trashing a symlink moves the link itself, so it is the link's
        // own volume that counts, not its target's
        let (Some(parent), Some(name)) = (p.parent(), p.file_name()) else { return false };
        let parent = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
        let Ok(parent) = std::fs::canonicalize(parent) else { return false };
        let real = parent.join(name);
        let Ok(md) = std::fs::symlink_metadata(&real) else { return false };
        if home_anchor.and_then(device_of_nearest) == Some(md.dev()) {
            return true;
        }
        // the mount point: the highest ancestor still on the same device
        let mut top = real.parent().unwrap_or(&real).to_path_buf();
        while let Some(up) = top.parent() {
            if std::fs::metadata(up).map(|m| m.dev()).ok() != Some(md.dev()) {
                break;
            }
            top = up.to_path_buf();
        }
        topdir_trash_exists(&top, uid, uid)
    }

    /// Freedesktop trash spec, "trash directories" on a non-home volume. A trash directory that `owner` does not own
    /// could have been planted by another user on a shared volume: it does not count.
    pub(super) fn topdir_trash_exists(top: &Path, uid: u32, owner: u32) -> bool {
        let is_real_dir = |p: PathBuf| std::fs::symlink_metadata(p).map(|m| m.is_dir() && m.uid() == owner).unwrap_or(false);
        if is_real_dir(top.join(format!(".Trash-{uid}"))) {
            return true;
        }
        let shared = top.join(".Trash");
        let sticky = std::fs::symlink_metadata(&shared).map(|m| m.is_dir() && m.mode() & 0o1000 != 0).unwrap_or(false);
        sticky && is_real_dir(shared.join(uid.to_string()))
    }

    pub fn free_bytes(dir: &Path) -> Option<u64> {
        let c = CString::new(dir.as_os_str().as_bytes()).ok()?;
        // SAFETY: `c` is NUL-terminated and outlives the call; an all-zero `statvfs` is a valid out buffer.
        let s = unsafe {
            let mut s: libc::statvfs = std::mem::zeroed();
            if libc::statvfs(c.as_ptr(), &mut s) != 0 {
                return None;
            }
            s
        };
        // `f_bavail` is what an unprivileged user may still use (`f_bfree` includes the root reserve)
        Some((s.f_bavail as u64).saturating_mul(s.f_frsize as u64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    #[cfg(windows)]
    #[test]
    fn roots() {
        assert_eq!(imp::drive_root(Path::new(r"C:\v\a.mp4")), Some(PathBuf::from(r"C:\")));
        assert_eq!(imp::drive_root(Path::new(r"\?\d:\v\a.mp4")), Some(PathBuf::from(r"d:\")));
        assert_eq!(imp::drive_root(Path::new(r"\srv\share\a.mp4")), None);
        assert_eq!(imp::drive_root(Path::new(r"\?\UNC\srv\share\a.mp4")), None);
        assert_eq!(imp::drive_root(Path::new("a.mp4")), None);
    }

    #[cfg(windows)]
    #[test]
    fn network_paths_never_have_a_bin_and_the_temp_volume_reports_free_space() {
        assert!(!has_trash(Path::new(r"\srv\share\a.mp4")));
        assert!(free_bytes(&std::env::temp_dir()).is_some_and(|b| b > 0));
        assert_eq!(free_bytes(Path::new(r"Z:\definitely\not\here")), None);
    }

    #[cfg(unix)]
    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rs-volume-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[cfg(unix)]
    #[test]
    fn temp_volume_reports_free_space_and_missing_paths_report_none() {
        assert!(free_bytes(&std::env::temp_dir()).is_some_and(|b| b > 0));
        assert_eq!(free_bytes(Path::new("/definitely/not/here")), None);
        assert_eq!(free_bytes(Path::new("")), None);
        assert_eq!(free_bytes(Path::new("a\0b")), None);
    }

    #[cfg(unix)]
    #[test]
    fn free_bytes_matches_statvfs_for_tempdir() {
        // independent oracle: coreutils `stat -f` (available blocks x fragment size); a concurrent test may change the
        // number slightly, so allow 64 MiB of drift
        let out = std::process::Command::new("stat").args(["-f", "-c", "%a %S"]).arg(std::env::temp_dir()).output();
        let Ok(out) = out else { return };
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let mut it = text.split_whitespace().filter_map(|x| x.parse::<u64>().ok());
        let (Some(blocks), Some(size)) = (it.next(), it.next()) else { return };
        let got = free_bytes(&std::env::temp_dir()).expect("temp dir has a readable volume");
        assert!(got.abs_diff(blocks * size) < 64 << 20, "got {got}, stat says {}", blocks * size);
    }

    #[cfg(unix)]
    #[test]
    fn free_bytes_of_missing_dir_is_none() {
        let missing = std::env::temp_dir().join(format!("rs-volume-missing-{}", std::process::id())).join("a").join("b");
        assert_eq!(free_bytes(&missing), None);
    }

    #[cfg(unix)]
    #[test]
    fn has_trash_true_on_home_volume() {
        let d = scratch("homevol");
        let f = d.join("a.mp4");
        std::fs::write(&f, b"x").unwrap();
        assert!(imp::has_trash_with(&f, Some(&d), 0));
        let _ = std::fs::remove_dir_all(d);
    }

    #[cfg(unix)]
    #[test]
    fn a_file_on_the_home_data_volume_has_trash() {
        let d = scratch("home");
        std::fs::write(d.join("a.mp4"), b"x").unwrap();
        // the "home data dir" is the same directory: same device, so the home trash serves the file
        assert!(imp::has_trash_with(&d.join("a.mp4"), Some(&d), 0));
        // a path that does not exist, or no known home volume and no per-volume trash: no
        assert!(!imp::has_trash_with(&d.join("missing.mp4"), Some(&d), 0));
        assert!(!imp::has_trash_with(&d.join("a.mp4"), None, u32::MAX));
        let _ = std::fs::remove_dir_all(d);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn another_volume_needs_its_own_trash_dir() {
        let d = scratch("other");
        // /proc is a different device from the temp dir and never has a .Trash-<uid>
        assert!(!imp::has_trash_with(Path::new("/proc/self/status"), Some(&d), 0));
        let _ = std::fs::remove_dir_all(d);
    }

    #[cfg(unix)]
    #[test]
    fn per_volume_trash_dir_is_recognised() {
        use std::os::unix::fs::MetadataExt;
        let top = scratch("top");
        let me = std::fs::metadata(&top).unwrap().uid();
        assert!(!imp::topdir_trash_exists(&top, 4242, me));
        std::fs::create_dir(top.join(".Trash-4242")).unwrap();
        assert!(imp::topdir_trash_exists(&top, 4242, me));
        assert!(!imp::topdir_trash_exists(&top, 4243, me));
        // a trash dir someone else owns could be a plant: refused
        assert!(!imp::topdir_trash_exists(&top, 4242, me.wrapping_add(1)));
        // a plain (non-sticky) shared `.Trash` is refused by the spec
        std::fs::create_dir_all(top.join(".Trash").join("7")).unwrap();
        assert!(!imp::topdir_trash_exists(&top, 7, me));
        let _ = std::fs::remove_dir_all(top);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_is_judged_by_where_it_lives_not_by_where_it_points() {
        let d = scratch("link");
        // trashing a symlink moves the link itself: its target's volume (here /proc) does not matter
        std::os::unix::fs::symlink("/proc/self/status", d.join("l.mp4")).unwrap();
        assert!(imp::has_trash_with(&d.join("l.mp4"), Some(&d), 0), "link in the home volume -> home trash");
        // and a link pointing INTO the home volume from another one gets no trash from the target
        #[cfg(target_os = "linux")]
        {
            let home = scratch("linkhome");
            let elsewhere = Path::new("/dev/shm");
            if std::fs::metadata(elsewhere).map(|m| std::os::unix::fs::MetadataExt::dev(&m)).ok() != std::fs::metadata(&home).map(|m| std::os::unix::fs::MetadataExt::dev(&m)).ok() {
                let l = elsewhere.join(format!("rs-volume-link-{}", std::process::id()));
                let _ = std::fs::remove_file(&l);
                std::os::unix::fs::symlink(home.join("t"), &l).unwrap();
                assert!(!imp::has_trash_with(&l, Some(&home), u32::MAX), "the link lives on another volume");
                let _ = std::fs::remove_file(&l);
            }
            let _ = std::fs::remove_dir_all(home);
        }
        let _ = std::fs::remove_dir_all(d);
    }
}
