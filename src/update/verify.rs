use super::UpdateError;
use std::io::Read;
use std::path::Path;
use windows::Win32::Foundation::NTSTATUS;
use windows::Win32::Security::Cryptography::{
    BCryptCloseAlgorithmProvider, BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash,
    BCryptHash, BCryptHashData, BCryptOpenAlgorithmProvider, BCRYPT_ALG_HANDLE,
    BCRYPT_HASH_HANDLE, BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS, BCRYPT_SHA256_ALGORITHM,
    BCRYPT_SHA256_ALG_HANDLE,
};

pub const DOWNLOAD_HOSTS: &[&str] = &[
    "github.com",
    "release-assets.githubusercontent.com",
    "objects.githubusercontent.com",
];
pub const API_HOSTS: &[&str] = &["api.github.com"];

const CHUNK: usize = 64 * 1024;

fn ok(s: NTSTATUS) -> Result<(), UpdateError> {
    if s.0 >= 0 {
        Ok(())
    } else {
        Err(UpdateError::Install(format!("sha256 failed: NTSTATUS {:#x}", s.0)))
    }
}

fn hex(d: &[u8; 32]) -> String {
    d.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut out = [0u8; 32];
    // SAFETY: the SHA256 pseudo-handle needs no open/close; slices are valid for their lengths.
    ok(unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, bytes, &mut out) })
        .expect("BCryptHash(SHA256) cannot fail on valid buffers");
    hex(&out)
}

struct Hasher {
    alg: BCRYPT_ALG_HANDLE,
    hash: BCRYPT_HASH_HANDLE,
}

impl Hasher {
    fn new() -> Result<Self, UpdateError> {
        let mut h = Hasher { alg: BCRYPT_ALG_HANDLE::default(), hash: BCRYPT_HASH_HANDLE::default() };
        // SAFETY: out-pointers are valid; Drop closes whatever was opened, on every path.
        unsafe {
            ok(BCryptOpenAlgorithmProvider(
                &mut h.alg,
                BCRYPT_SHA256_ALGORITHM,
                None,
                BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0),
            ))?;
            ok(BCryptCreateHash(h.alg, &mut h.hash, None, None, 0))?;
        }
        Ok(h)
    }

    fn update(&mut self, data: &[u8]) -> Result<(), UpdateError> {
        // SAFETY: self.hash is a live hash handle.
        ok(unsafe { BCryptHashData(self.hash, data, 0) })
    }

    fn finish(&mut self) -> Result<String, UpdateError> {
        let mut out = [0u8; 32];
        // SAFETY: self.hash is a live hash handle.
        ok(unsafe { BCryptFinishHash(self.hash, &mut out, 0) })?;
        Ok(hex(&out))
    }
}

impl Drop for Hasher {
    fn drop(&mut self) {
        // SAFETY: each handle is released once, only if it was opened.
        unsafe {
            if !self.hash.is_invalid() {
                let _ = BCryptDestroyHash(self.hash);
            }
            if !self.alg.is_invalid() {
                let _ = BCryptCloseAlgorithmProvider(self.alg, 0);
            }
        }
    }
}

pub fn sha256_file(path: &Path) -> Result<String, UpdateError> {
    let io = |e: std::io::Error| UpdateError::Install(format!("read {}: {e}", path.display()));
    let mut f = std::fs::File::open(path).map_err(io)?;
    let mut h = Hasher::new()?;
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = f.read(&mut buf).map_err(io)?;
        if n == 0 {
            return h.finish();
        }
        h.update(&buf[..n])?;
    }
}

pub fn hex_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().all(|c| c.is_ascii_hexdigit()) && a.eq_ignore_ascii_case(b)
}

fn expected_hex(digest: &str) -> Result<&str, UpdateError> {
    match digest.strip_prefix("sha256:") {
        Some(h) if h.len() == 64 && h.bytes().all(|c| c.is_ascii_hexdigit()) => Ok(h),
        _ => Err(UpdateError::Malformed(format!("unsupported digest {digest:?}"))),
    }
}

pub fn verify_sha256(bytes: &[u8], digest: &str) -> Result<(), UpdateError> {
    let want = expected_hex(digest)?;
    if hex_eq(&sha256_hex(bytes), want) { Ok(()) } else { Err(UpdateError::BadDigest) }
}

pub fn verify_sha256_file(path: &Path, digest: &str) -> Result<(), UpdateError> {
    let want = expected_hex(digest)?;
    if hex_eq(&sha256_file(path)?, want) { Ok(()) } else { Err(UpdateError::BadDigest) }
}

pub fn host_allowed(final_url: &str, allowed: &[&str]) -> bool {
    if !final_url.bytes().all(|b| b.is_ascii_graphic() && b != b'\\') {
        return false;
    }
    let rest = match final_url.get(..8) {
        Some(s) if s.eq_ignore_ascii_case("https://") => &final_url[8..],
        _ => return false,
    };
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    if auth.contains('@') {
        return false;
    }
    let host = match auth.split_once(':') {
        None => auth,
        Some((h, "443")) => h,
        Some(_) => return false,
    };
    allowed.contains(&host.to_ascii_lowercase().as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("recorder-test-{}-{name}", std::process::id()));
        std::fs::write(&d, b"").unwrap();
        d
    }

    #[test]
    fn sha256_known_answers() {
        assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let m = vec![b'a'; 1_000_000];
        assert_eq!(sha256_hex(&m), "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
    }

    #[test]
    fn file_hash_matches_across_chunk_boundary() {
        let p = tmp("sha-file");
        assert_eq!(sha256_file(&p).unwrap(), sha256_hex(b""), "0-byte file");
        std::fs::write(&p, vec![b'a'; 1_000_000]).unwrap();
        assert_eq!(
            sha256_file(&p).unwrap(),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
        for len in [CHUNK - 1, CHUNK, CHUNK + 1, 2 * CHUNK, 2 * CHUNK + 7] {
            let data: Vec<u8> = (0..len).map(|i| (i * 31 % 251) as u8).collect();
            std::fs::write(&p, &data).unwrap();
            assert_eq!(sha256_file(&p).unwrap(), sha256_hex(&data), "len {len}");
        }
        assert!(matches!(verify_sha256_file(&p, "sha256:00"), Err(UpdateError::Malformed(_))));
        let good = format!("sha256:{}", sha256_file(&p).unwrap());
        assert_eq!(verify_sha256_file(&p, &good), Ok(()));
        let bad = format!("sha256:{}", "0".repeat(64));
        assert_eq!(verify_sha256_file(&p, &bad), Err(UpdateError::BadDigest));
        let _ = std::fs::remove_file(&p);
        assert!(sha256_file(&p).is_err(), "missing file is an error");
    }

    #[test]
    fn no_handle_leak_over_many_hashes() {
        let p = tmp("sha-leak");
        std::fs::write(&p, b"abc").unwrap();
        for _ in 0..2000 {
            sha256_file(&p).unwrap();
        }
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn hex_eq_rules() {
        assert!(hex_eq("abCD01", "ABcd01"));
        assert!(!hex_eq("abcd", "abcde"));
        assert!(!hex_eq("abcd", "abce"));
        assert!(!hex_eq("zz", "zz"), "non-hex rejected even when equal");
        assert!(!hex_eq("", "x"));
    }

    #[test]
    fn digest_check() {
        let d = "sha256:BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD";
        assert_eq!(verify_sha256(b"abc", d), Ok(()));
        assert_eq!(verify_sha256(b"abd", d), Err(UpdateError::BadDigest));
        for bad in [
            "md5:00",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            "SHA256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            "sha256:ba78",
            "sha256:zz7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            "sha256:",
            "",
        ] {
            assert!(matches!(verify_sha256(b"abc", bad), Err(UpdateError::Malformed(_))), "{bad}");
        }
    }

    #[test]
    fn hosts() {
        let ok = "https://release-assets.githubusercontent.com/github-production-release-asset/1/x?sig=y";
        assert!(host_allowed(ok, DOWNLOAD_HOSTS));
        assert!(host_allowed("https://GitHub.com/o/r/releases/download/v1.0.0/recorder-rs.exe", DOWNLOAD_HOSTS));
        assert!(host_allowed("HTTPS://objects.githubusercontent.com", DOWNLOAD_HOSTS));
        assert!(host_allowed("https://github.com:443/x", DOWNLOAD_HOSTS));
        assert!(host_allowed("https://github.com?x=1", DOWNLOAD_HOSTS));
        assert!(host_allowed("https://github.com#f", DOWNLOAD_HOSTS));
        assert!(host_allowed("https://api.github.com/repos/o/r/releases/latest", API_HOSTS));
        for bad in [
            "", "http://github.com/x", "github.com/x", "ftp://github.com/x", "//github.com/x",
            "https://", "https:///x", "http:///github.com/x", "ftp://xxgithub.com/x",
            "https://evil.example/x", "https://github.com.evil.example/x", "https://evilgithub.com/x",
            "https://github.com@evil.example/x", "https://user:pw@github.com/x", "https://@github.com/x",
            "https://evil.example/github.com", "https://evil.example?github.com",
            "https://github.com:444/x", "https://github.com:8443", "https://github.com:/x", "https://github.com:0443/x",
            "https://api.github.com/x", "https://github.com./x", "https://sub.github.com/x",
            "https://140.82.112.3/x", "https://[::1]/x", "https://[::ffff:140.82.112.3]:443/x",
            "https://xn--githb-5na.com/x", "https://g\u{456}thub.com/x", "https://github.com\\@evil.example/x",
            "https://github.com\\x", "https://github.com/x\\y", "https://github.com/x y", " https://github.com/x",
            "https://github.com/x\n", "https://github.com/\u{0}", "https://github.com/\u{e9}", "https://github.com /x",
            "https://github.com\t/x",
        ] {
            assert!(!host_allowed(bad, DOWNLOAD_HOSTS), "{bad:?}");
        }
        assert!(!host_allowed("https://github.com/x", API_HOSTS));
    }
}
