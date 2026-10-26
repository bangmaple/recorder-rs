//! Read-only view of the machine (files, directories, registry strings, environment) behind one trait, so discovery
//! is tested against `FakeSys` and never touches the real Steam or Epic data.
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hive {
    CurrentUser,
    LocalMachine,
}

pub const MAX_LIST: usize = 4096;
pub const MAX_REG: usize = 32 * 1024;

pub trait Sys {
    /// None when the file is missing, unreadable or larger than `max` bytes.
    fn read(&self, path: &Path, max: u64) -> Option<Vec<u8>>;
    /// `(name, is_dir)`, at most `MAX_LIST` entries. Reparse points (junctions, symlinks) are reported as files, so
    /// a walk never follows them.
    fn list(&self, dir: &Path) -> Vec<(String, bool)>;
    fn reg(&self, hive: Hive, key: &str, value: &str) -> Option<String>;
    fn env(&self, name: &str) -> Option<String>;
}

pub struct RealSys;

impl Sys for RealSys {
    fn read(&self, path: &Path, max: u64) -> Option<Vec<u8>> {
        use std::io::Read;
        let f = std::fs::File::open(path).ok()?;
        if f.metadata().ok()?.len() > max {
            return None;
        }
        // the file may grow after the metadata check: read one byte past the cap and refuse
        let mut buf = Vec::new();
        f.take(max.saturating_add(1)).read_to_end(&mut buf).ok()?;
        (buf.len() as u64 <= max).then_some(buf)
    }

    fn list(&self, dir: &Path) -> Vec<(String, bool)> {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
        rd.flatten()
            .take(MAX_LIST)
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let m = std::fs::symlink_metadata(e.path()).ok()?;
                let is_dir = m.is_dir() && m.file_attributes() & REPARSE_POINT == 0;
                Some((name, is_dir))
            })
            .collect()
    }

    fn reg(&self, hive: Hive, key: &str, value: &str) -> Option<String> {
        use windows::core::PCWSTR;
        use windows::Win32::System::Registry::{RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
        let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let root: HKEY = match hive {
            Hive::CurrentUser => HKEY_CURRENT_USER,
            Hive::LocalMachine => HKEY_LOCAL_MACHINE,
        };
        let (k, v) = (wide(key), wide(value));
        let mut buf = vec![0u16; MAX_REG / 2];
        let mut size = MAX_REG as u32;
        let r = unsafe {
            RegGetValueW(root, PCWSTR(k.as_ptr()), PCWSTR(v.as_ptr()), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut size))
        };
        if r.is_err() {
            return None;
        }
        let n = (size as usize / 2).min(buf.len());
        let s = String::from_utf16_lossy(&buf[..n]);
        Some(s.trim_end_matches('\0').to_string())
    }

    fn env(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }
}

/// In-memory machine. Paths are compared case-insensitively with `/` equal to `\`; directories exist when a file is under them.
#[derive(Default)]
pub struct FakeSys {
    files: BTreeMap<String, (String, Vec<u8>)>,
    regs: BTreeMap<(u8, String, String), String>,
    env: BTreeMap<String, String>,
}

fn key(p: &str) -> String {
    p.replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

impl FakeSys {
    pub fn new() -> FakeSys {
        FakeSys::default()
    }
    pub fn file(mut self, path: &str, bytes: &[u8]) -> Self {
        self.files.insert(key(path), (path.replace('/', "\\"), bytes.to_vec()));
        self
    }
    pub fn reg(mut self, hive: Hive, key_: &str, value: &str, data: &str) -> Self {
        self.regs.insert((hive as u8, key(key_), value.to_lowercase()), data.to_string());
        self
    }
    pub fn env(mut self, k: &str, v: &str) -> Self {
        self.env.insert(k.to_uppercase(), v.to_string());
        self
    }
}

impl Sys for FakeSys {
    fn read(&self, path: &Path, max: u64) -> Option<Vec<u8>> {
        let (_, b) = self.files.get(&key(&path.to_string_lossy()))?;
        (b.len() as u64 <= max).then(|| b.clone())
    }

    fn list(&self, dir: &Path) -> Vec<(String, bool)> {
        let prefix = format!("{}\\", key(&dir.to_string_lossy()));
        let mut out: BTreeMap<String, (String, bool)> = BTreeMap::new();
        for (k, (orig, _)) in &self.files {
            let Some(rest) = k.strip_prefix(&prefix) else { continue };
            let orig_rest = &orig[orig.len() - rest.len()..];
            let (name, is_dir) = match orig_rest.split_once('\\') {
                Some((first, _)) => (first, true),
                None => (orig_rest, false),
            };
            let e = out.entry(name.to_lowercase()).or_insert((name.to_string(), is_dir));
            e.1 |= is_dir;
        }
        out.into_values().take(MAX_LIST).collect()
    }

    fn reg(&self, hive: Hive, key_: &str, value: &str) -> Option<String> {
        self.regs.get(&(hive as u8, key(key_), value.to_lowercase())).cloned()
    }

    fn env(&self, name: &str) -> Option<String> {
        self.env.get(&name.to_uppercase()).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_sys_lists_implied_dirs_and_files_case_insensitively() {
        let s = FakeSys::new().file("C:/Steam/steamapps/appmanifest_1.acf", b"x").file("C:\\Steam\\steamapps\\common\\G\\g.exe", b"y");
        let mut l = s.list(Path::new("c:\\steam\\SteamApps"));
        l.sort();
        assert_eq!(l, vec![("appmanifest_1.acf".to_string(), false), ("common".to_string(), true)]);
        assert_eq!(s.read(Path::new("C:\\STEAM\\steamapps\\appmanifest_1.acf"), 10), Some(b"x".to_vec()));
        assert_eq!(s.read(Path::new("C:\\Steam\\steamapps\\appmanifest_1.acf"), 0), None);
        assert!(s.list(Path::new("C:\\nope")).is_empty());
    }

    #[test]
    fn real_sys_read_refuses_over_cap_and_list_marks_dirs() {
        let d = std::env::temp_dir().join(format!("recorder-test-{}-sys", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("a.txt"), b"12345").unwrap();
        assert_eq!(RealSys.read(&d.join("a.txt"), 5), Some(b"12345".to_vec()));
        assert_eq!(RealSys.read(&d.join("a.txt"), 4), None);
        assert_eq!(RealSys.read(&d.join("missing"), 4), None);
        let mut l = RealSys.list(&d);
        l.sort();
        assert_eq!(l, vec![("a.txt".to_string(), false), ("sub".to_string(), true)]);
        let _ = std::fs::remove_dir_all(&d);
    }
}
