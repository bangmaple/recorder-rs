//! Questions about the volume a file lives on, asked before an agent deletes or exports there.

use std::path::{Path, PathBuf};
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW};
use windows::Win32::UI::Shell::{SHQueryRecycleBinW, SHQUERYRBINFO};

const DRIVE_FIXED: u32 = 3;

/// `C:\` for `C:\x\a.mp4` (also for `\?\C:\...`); `None` for a path with no drive letter (a network share).
fn drive_root(p: &Path) -> Option<PathBuf> {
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
pub fn has_recycle_bin(p: &Path) -> bool {
    let Some(root) = drive_root(p) else { return false };
    let w = wide(&root);
    // SAFETY: `w` is a NUL-terminated wide string that outlives both calls; `info` is a valid out struct.
    unsafe {
        if GetDriveTypeW(PCWSTR(w.as_ptr())) != DRIVE_FIXED {
            return false;
        }
        let mut info = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
        SHQueryRecycleBinW(PCWSTR(w.as_ptr()), &mut info).is_ok()
    }
}

/// Bytes free to this user on the volume holding `dir`; `None` when it cannot be read.
pub fn free_bytes(dir: &Path) -> Option<u64> {
    let w = wide(dir);
    let mut free = 0u64;
    // SAFETY: `w` is NUL-terminated and outlives the call; `free` is a valid out pointer.
    unsafe { GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), Some(&mut free), None, None).ok()? };
    Some(free)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roots() {
        assert_eq!(drive_root(Path::new(r"C:\v\a.mp4")), Some(PathBuf::from(r"C:\")));
        assert_eq!(drive_root(Path::new(r"\?\d:\v\a.mp4")), Some(PathBuf::from(r"d:\")));
        assert_eq!(drive_root(Path::new(r"\srv\share\a.mp4")), None);
        assert_eq!(drive_root(Path::new(r"\?\UNC\srv\share\a.mp4")), None);
        assert_eq!(drive_root(Path::new("a.mp4")), None);
    }

    #[test]
    fn network_paths_never_have_a_bin_and_the_temp_volume_reports_free_space() {
        assert!(!has_recycle_bin(Path::new(r"\srv\share\a.mp4")));
        assert!(free_bytes(&std::env::temp_dir()).is_some_and(|b| b > 0));
        assert_eq!(free_bytes(Path::new(r"Z:\definitely\not\here")), None);
    }
}
