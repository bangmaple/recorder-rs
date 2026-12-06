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

    pub fn curl_program() -> PathBuf {
        PathBuf::from("/usr/bin/curl")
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
            assert_eq!(p, std::path::PathBuf::from("/usr/bin/curl"));
        }
    }
}
