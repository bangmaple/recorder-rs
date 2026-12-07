//! Persisted ScreenCast restore token: `<dir>/portal.token`, file 0600, directory 0700, no symlinks, ours only.
use std::path::Path;
use std::fs::{DirBuilder, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};

const FILE: &str = "portal.token";
/// Real tokens are short ASCII words; anything bigger or stranger is not ours.
const MAX_LEN: usize = 256;

fn valid(t: &str) -> bool {
    !t.is_empty() && t.len() <= MAX_LEN && t.bytes().all(|b| b.is_ascii_graphic())
}

fn uid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// The saved token, or `None` when absent, malformed, a symlink, not a regular file or not owned by us.
pub fn load(dir: &Path) -> Option<String> {
    let path = dir.join(FILE);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() || meta.uid() != uid() || meta.len() > MAX_LEN as u64 + 1 {
        return None;
    }
    let text = std::fs::read_to_string(&path).ok()?;
    let t = text.trim_end_matches('\n');
    valid(t).then(|| t.to_string())
}

/// Writes the token through a `create_new` temp file and a rename; creates or tightens the directory to 0700.
pub fn save(dir: &Path, token: &str) -> Result<(), String> {
    if !valid(token) {
        return Err("the portal token has an unexpected shape".to_string());
    }
    match std::fs::symlink_metadata(dir) {
        Ok(m) => {
            if !m.file_type().is_dir() || m.uid() != uid() {
                return Err("the token folder is a link, not a folder, or belongs to another user".to_string());
            }
            if m.mode() & 0o777 != 0o700 {
                std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(|e| e.to_string())?;
            // `recursive` applies the mode to parents too and the umask may have cut it: pin the leaf.
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
        }
        Err(e) => return Err(e.to_string()),
    }
    let path = dir.join(FILE);
    if let Ok(m) = std::fs::symlink_metadata(&path) {
        if !m.file_type().is_file() || m.uid() != uid() {
            return Err("the token file is a link, not a file, or belongs to another user".to_string());
        }
    }
    let tmp = dir.join(format!("{FILE}.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| f.write_all(token.as_bytes()).and_then(|_| f.sync_all()));
    if let Err(e) = written.and_then(|_| std::fs::rename(&tmp, &path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    Ok(())
}

/// Drops the saved token (stale or rejected). Removes a link itself, never what it points to.
pub fn forget(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(FILE));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
    use std::path::PathBuf;

    fn scratch(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("rrs-tok-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        p
    }

    #[test]
    fn token_file_is_0600_and_dir_0700() {
        let d = scratch("modes");
        save(&d, "tok-1").unwrap();
        assert_eq!(std::fs::metadata(&d).unwrap().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(d.join("portal.token")).unwrap().mode() & 0o777, 0o600);
        assert_eq!(load(&d).as_deref(), Some("tok-1"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn existing_loose_dir_is_tightened() {
        let d = scratch("loose");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        save(&d, "tok-2").unwrap();
        assert_eq!(std::fs::metadata(&d).unwrap().mode() & 0o777, 0o700);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn token_symlink_is_refused() {
        let d = scratch("link");
        std::fs::create_dir_all(&d).unwrap();
        let target = d.join("elsewhere");
        std::fs::write(&target, "stolen").unwrap();
        symlink(&target, d.join("portal.token")).unwrap();
        assert_eq!(load(&d), None, "a symlinked token is not read");
        assert!(save(&d, "tok-3").is_err(), "a symlinked token is not overwritten");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "stolen");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn dir_symlink_is_refused() {
        let d = scratch("dirlink");
        let real = scratch("dirlink-real");
        std::fs::create_dir_all(&real).unwrap();
        symlink(&real, &d).unwrap();
        assert!(save(&d, "tok-4").is_err());
        assert!(!real.join("portal.token").exists());
        std::fs::remove_file(&d).unwrap();
        std::fs::remove_dir_all(&real).unwrap();
    }

    #[test]
    fn malformed_token_is_ignored_and_forget_removes() {
        let d = scratch("bad");
        save(&d, "good").unwrap();
        std::fs::write(d.join("portal.token"), "bad token\nwith newline").unwrap();
        assert_eq!(load(&d), None);
        assert!(save(&d, "has space").is_err());
        save(&d, "good2").unwrap();
        forget(&d);
        assert_eq!(load(&d), None);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
