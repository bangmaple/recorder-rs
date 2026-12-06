//! Questions about the volume a file lives on, asked before an agent deletes or exports there. The platform answers
//! live in `platform::volume`; these are the names the control layer has always used.

use std::path::Path;

/// True only when the file's volume has a trash the delete can use: anywhere else the trash call may delete for good
/// or ask a question nobody sees. (Windows: a fixed drive that has a Recycle Bin.)
pub fn has_recycle_bin(p: &Path) -> bool {
    crate::platform::volume::has_trash(p)
}

/// Bytes free to this user on the volume holding `dir`; `None` when it cannot be read (including a missing path).
pub fn free_bytes(dir: &Path) -> Option<u64> {
    crate::platform::volume::free_bytes(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_bytes_of_a_missing_dir_is_none() {
        let missing = std::env::temp_dir().join(format!("rs-no-such-dir-{}", std::process::id())).join("not").join("here");
        assert_eq!(free_bytes(&missing), None);
        assert!(free_bytes(&std::env::temp_dir()).is_some_and(|b| b > 0));
    }

    #[cfg(windows)]
    #[test]
    fn network_paths_never_have_a_bin() {
        assert!(!has_recycle_bin(Path::new(r"\srv\share\a.mp4")));
    }
}
