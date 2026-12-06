//! Where the system `curl` lives. Always an absolute path: a `curl` planted in the app or working directory, or earlier
//! on `PATH`, is never picked up.
use std::path::PathBuf;

pub fn curl_program() -> PathBuf {
    imp::curl_program()
}

#[cfg(windows)]
mod imp {
    use std::path::PathBuf;

    pub fn curl_program() -> PathBuf {
        // the System32 copy, so a curl.exe planted in the app or working directory is never picked up
        let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        root.join("System32").join("curl.exe")
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::PathBuf;

    /// Fixed system locations only, never a `PATH` lookup: the first that exists wins (`/usr/bin` on most distributions,
    /// `/bin` where it is not merged, the NixOS system profile); `/usr/bin/curl` when none does, so the failure names it.
    pub fn curl_program() -> PathBuf {
        first_existing(&["/usr/bin/curl", "/bin/curl", "/run/current-system/sw/bin/curl"])
    }

    pub(super) fn first_existing(candidates: &[&str]) -> PathBuf {
        candidates.iter().map(PathBuf::from).find(|p| p.exists()).unwrap_or_else(|| PathBuf::from(candidates[0]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curl_is_an_absolute_system_path_never_a_path_lookup() {
        let p = curl_program();
        assert!(p.is_absolute(), "{p:?}");
        if cfg!(windows) {
            assert!(p.ends_with(r"System32\curl.exe") || p.ends_with("System32/curl.exe"), "{p:?}");
        } else {
            let known = ["/usr/bin/curl", "/bin/curl", "/run/current-system/sw/bin/curl"];
            assert!(known.iter().any(|k| p == std::path::Path::new(k)), "{p:?}");
            // the first existing candidate, else the first one
            let want = known.iter().find(|k| std::path::Path::new(k).exists()).unwrap_or(&known[0]);
            assert_eq!(p, std::path::Path::new(want));
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn the_first_existing_candidate_wins_and_the_first_is_the_fallback() {
        let d = std::env::temp_dir().join(format!("rs-net-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let (a, b, c) = (d.join("a"), d.join("b"), d.join("c"));
        std::fs::write(&b, b"").unwrap();
        std::fs::write(&c, b"").unwrap();
        let s = |p: &std::path::Path| p.to_str().unwrap().to_owned();
        let (a, b, c) = (s(&a), s(&b), s(&c));
        assert_eq!(imp::first_existing(&[&a, &b, &c]), std::path::PathBuf::from(&b));
        assert_eq!(imp::first_existing(&[&a, &c, &b]), std::path::PathBuf::from(&c));
        assert_eq!(imp::first_existing(&[&a, &format!("{a}x")]), std::path::PathBuf::from(&a), "none exists: the first candidate");
        let _ = std::fs::remove_dir_all(d);
    }
}
