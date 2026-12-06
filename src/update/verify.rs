use super::UpdateError;
use std::io::Read;
use std::path::Path;

pub const DOWNLOAD_HOSTS: &[&str] = &[
    "github.com",
    "release-assets.githubusercontent.com",
    "objects.githubusercontent.com",
];
pub const API_HOSTS: &[&str] = &["api.github.com"];

const CHUNK: usize = 64 * 1024;

fn hex(d: &[u8; 32]) -> String {
    d.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn sha256_hex(bytes: &[u8]) -> Result<String, UpdateError> {
    Ok(hex(&sha256(bytes)?))
}

#[cfg(windows)]
mod real {
    use super::{hex, UpdateError};
    use windows::Win32::Foundation::NTSTATUS;
    use windows::Win32::Security::Cryptography::{
        BCryptCloseAlgorithmProvider, BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash,
        BCryptHash, BCryptHashData, BCryptOpenAlgorithmProvider, BCRYPT_ALG_HANDLE,
        BCRYPT_HASH_HANDLE, BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS, BCRYPT_SHA256_ALGORITHM,
        BCRYPT_SHA256_ALG_HANDLE,
    };

    fn ok(s: NTSTATUS) -> Result<(), UpdateError> {
        if s.0 >= 0 {
            Ok(())
        } else {
            Err(UpdateError::Install(format!("sha256 failed: NTSTATUS {:#x}", s.0)))
        }
    }

    pub(super) fn sha256(bytes: &[u8]) -> Result<[u8; 32], UpdateError> {
        let mut out = [0u8; 32];
        // SAFETY: the SHA256 pseudo-handle needs no open/close; slices are valid for their lengths.
        ok(unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, bytes, &mut out) })?;
        Ok(out)
    }

    #[cfg(test)]
    thread_local! { pub(super) static LIVE: std::cell::Cell<i32> = const { std::cell::Cell::new(0) }; }

    pub(super) struct Hasher {
        alg: BCRYPT_ALG_HANDLE,
        hash: BCRYPT_HASH_HANDLE,
    }

    impl Hasher {
        pub(super) fn new() -> Result<Self, UpdateError> {
            let mut h = Hasher { alg: BCRYPT_ALG_HANDLE::default(), hash: BCRYPT_HASH_HANDLE::default() };
            // SAFETY: out-pointers are valid; Drop closes whatever was opened, on every path.
            unsafe {
                ok(BCryptOpenAlgorithmProvider(
                    &mut h.alg,
                    BCRYPT_SHA256_ALGORITHM,
                    None,
                    BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0),
                ))?;
                #[cfg(test)]
                LIVE.with(|c| c.set(c.get() + 1));
                ok(BCryptCreateHash(h.alg, &mut h.hash, None, None, 0))?;
                #[cfg(test)]
                LIVE.with(|c| c.set(c.get() + 1));
            }
            Ok(h)
        }

        pub(super) fn update(&mut self, data: &[u8]) -> Result<(), UpdateError> {
            // SAFETY: self.hash is a live hash handle.
            ok(unsafe { BCryptHashData(self.hash, data, 0) })
        }

        pub(super) fn finish(&mut self) -> Result<String, UpdateError> {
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
                    #[cfg(test)]
                    LIVE.with(|c| c.set(c.get() - 1));
                }
                if !self.alg.is_invalid() {
                    let _ = BCryptCloseAlgorithmProvider(self.alg, 0);
                    #[cfg(test)]
                    LIVE.with(|c| c.set(c.get() - 1));
                }
            }
        }
    }
}

#[cfg(not(windows))]
mod real {
    use super::{hex, UpdateError};
    use sha2::{Digest, Sha256};

    pub(super) fn sha256(bytes: &[u8]) -> Result<[u8; 32], UpdateError> {
        Ok(Sha256::digest(bytes).into())
    }

    pub(super) struct Hasher(Sha256);

    impl Hasher {
        pub(super) fn new() -> Result<Self, UpdateError> {
            Ok(Hasher(Sha256::new()))
        }

        pub(super) fn update(&mut self, data: &[u8]) -> Result<(), UpdateError> {
            self.0.update(data);
            Ok(())
        }

        pub(super) fn finish(&mut self) -> Result<String, UpdateError> {
            Ok(hex(&self.0.finalize_reset().into()))
        }
    }
}

use real::*;

pub fn sha256_file(path: &Path) -> Result<String, UpdateError> {
    let f = std::fs::File::open(path)
        .map_err(|e| UpdateError::Install(format!("read {}: {e}", path.display())))?;
    sha256_reader(f)
}

pub fn sha256_reader<R: Read>(mut r: R) -> Result<String, UpdateError> {
    let mut h = Hasher::new()?;
    let mut buf = vec![0u8; CHUNK];
    loop {
        match r.read(&mut buf) {
            Ok(0) => return h.finish(),
            Ok(n) => h.update(&buf[..n])?,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(UpdateError::Install(format!("read failed: {e}"))),
        }
    }
}

pub fn hex_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().all(|c| c.is_ascii_hexdigit()) && a.eq_ignore_ascii_case(b)
}

pub(crate) fn expected_hex(digest: &str) -> Result<&str, UpdateError> {
    match digest.strip_prefix("sha256:") {
        Some(h) if h.len() == 64 && h.bytes().all(|c| c.is_ascii_hexdigit()) => Ok(h),
        _ => Err(UpdateError::Malformed(format!("unsupported digest {digest:?}"))),
    }
}

pub fn verify_sha256(bytes: &[u8], digest: &str) -> Result<(), UpdateError> {
    let want = expected_hex(digest)?;
    if hex_eq(&sha256_hex(bytes)?, want) { Ok(()) } else { Err(UpdateError::BadDigest) }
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

pub fn verify_signature_reader<R: Read>(
    mut r: R,
    sig: &str,
    pubkey_b64: &str,
    expect_version: &str,
) -> Result<(), UpdateError> {
    let pk = minisign_verify::PublicKey::from_base64(pubkey_b64)
        .map_err(|_| UpdateError::Malformed("update key".into()))?;
    let sig = minisign_verify::Signature::decode(sig).map_err(|_| UpdateError::BadSignature)?;
    // verify_stream rejects legacy (non-prehashed) signatures.
    let mut v = pk.verify_stream(&sig).map_err(|_| UpdateError::BadSignature)?;
    let mut buf = vec![0u8; CHUNK];
    loop {
        match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => v.update(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(UpdateError::Install(format!("read failed: {e}"))),
        }
    }
    v.finalize().map_err(|_| UpdateError::BadSignature)?;
    if sig.trusted_comment() != format!("recorder-rs {expect_version}") {
        return Err(UpdateError::BadSignature);
    }
    Ok(())
}

pub fn verify_signature(
    bytes: &[u8],
    sig: &str,
    pubkey_b64: &str,
    expect_version: &str,
) -> Result<(), UpdateError> {
    verify_signature_reader(bytes, sig, pubkey_b64, expect_version)
}

pub trait Verifier: Send + Sync {
    fn verify(&self, bytes: &[u8], sig: &str, version: &str) -> Result<(), UpdateError>;
    /// Streams the exact file that will be installed; no second copy in memory.
    fn verify_read(&self, r: &mut dyn Read, sig: &str, version: &str) -> Result<(), UpdateError>;
}

pub struct MinisignVerifier {
    pub pubkey: &'static str,
}

impl Verifier for MinisignVerifier {
    fn verify(&self, bytes: &[u8], sig: &str, version: &str) -> Result<(), UpdateError> {
        verify_signature(bytes, sig, self.pubkey, version)
    }
    fn verify_read(&self, r: &mut dyn Read, sig: &str, version: &str) -> Result<(), UpdateError> {
        verify_signature_reader(r, sig, self.pubkey, version)
    }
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
    fn sha256_known_vectors() {
        let hexed = |d: [u8; 32]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(hexed(sha256(b"").unwrap()), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(hexed(sha256(b"abc").unwrap()), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        // the streaming hasher agrees with the one-shot call
        let mut h = Hasher::new().unwrap();
        h.update(b"a").unwrap();
        h.update(b"bc").unwrap();
        assert_eq!(h.finish().unwrap(), sha256_hex(b"abc").unwrap());
    }

    #[test]
    fn sha256_known_answers() {
        assert_eq!(sha256_hex(b"").unwrap(), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256_hex(b"abc").unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let m = vec![b'a'; 1_000_000];
        assert_eq!(sha256_hex(&m).unwrap(), "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
    }

    #[test]
    fn file_hash_matches_across_chunk_boundary() {
        let p = tmp("sha-file");
        assert_eq!(sha256_file(&p).unwrap(), sha256_hex(b"").unwrap(), "0-byte file");
        std::fs::write(&p, vec![b'a'; 1_000_000]).unwrap();
        assert_eq!(
            sha256_file(&p).unwrap(),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
        for len in [CHUNK - 1, CHUNK, CHUNK + 1, 2 * CHUNK, 2 * CHUNK + 7] {
            let data: Vec<u8> = (0..len).map(|i| (i * 31 % 251) as u8).collect();
            std::fs::write(&p, &data).unwrap();
            assert_eq!(sha256_file(&p).unwrap(), sha256_hex(&data).unwrap(), "len {len}");
        }
        assert!(matches!(verify_sha256_file(&p, "sha256:00"), Err(UpdateError::Malformed(_))));
        let good = format!("sha256:{}", sha256_file(&p).unwrap());
        assert_eq!(verify_sha256_file(&p, &good), Ok(()));
        let bad = format!("sha256:{}", "0".repeat(64));
        assert_eq!(verify_sha256_file(&p, &bad), Err(UpdateError::BadDigest));
        let _ = std::fs::remove_file(&p);
        assert!(sha256_file(&p).is_err(), "missing file is an error");
    }

    #[cfg(windows)]
    #[test]
    fn cng_handles_released_on_every_path() {
        let live = || LIVE.with(|c| c.get());
        assert_eq!(live(), 0);
        let p = tmp("sha-leak");
        std::fs::write(&p, b"abc").unwrap();
        sha256_file(&p).unwrap();
        assert_eq!(live(), 0, "success path");
        struct E;
        impl Read for E {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
        }
        assert!(sha256_reader(E).is_err());
        assert_eq!(live(), 0, "read-error path");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn sha256_reader_retries_interrupted() {
        struct R(u8, &'static [u8]);
        impl Read for R {
            fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
                if self.0 < 2 {
                    self.0 += 1;
                    return Err(std::io::ErrorKind::Interrupted.into());
                }
                let n = self.1.len().min(b.len());
                b[..n].copy_from_slice(&self.1[..n]);
                self.1 = &self.1[n..];
                Ok(n)
            }
        }
        assert_eq!(sha256_reader(R(0, b"abc")).unwrap(), sha256_hex(b"abc").unwrap());
        struct E;
        impl Read for E {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
        }
        assert!(matches!(sha256_reader(E), Err(UpdateError::Install(_))));
    }

    #[test]
    fn no_panic_paths_in_production_code() {
        let src = include_str!("verify.rs");
        let prod = src.split_once("#[cfg(test)]").unwrap().0;
        for bad in ["expect(", "unwrap(", "panic!", "unreachable!", "todo!"] {
            assert!(!prod.contains(bad), "production code contains {bad}");
        }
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

#[cfg(test)]
mod sig_tests {
    use super::*;
    use std::io::{self, Read};

    const BLOB: &[u8] = include_bytes!("../../tests/fixtures/update/blob.bin");
    const OTHER: &[u8] = include_bytes!("../../tests/fixtures/update/other.bin");
    const GOOD: &str = include_str!("../../tests/fixtures/update/blob.bin.minisig");
    const WRONG_COMMENT: &str = include_str!("../../tests/fixtures/update/blob.bin.wrongcomment.minisig");
    const LEGACY: &str = include_str!("../../tests/fixtures/update/blob.bin.legacy.minisig");
    const OTHER_KEY_SIG: &str = include_str!("../../tests/fixtures/update/blob.bin.otherkey.minisig");
    const OTHER_SIG: &str = include_str!("../../tests/fixtures/update/other.bin.minisig");
    const EMPTY_SIG: &str = include_str!("../../tests/fixtures/update/empty.bin.minisig");
    const PUB: &str = include_str!("../../tests/fixtures/update/test.pub");
    const OTHER_PUB: &str = include_str!("../../tests/fixtures/update/other.pub");
    const PK: &str = "RWSKlYSb9x8sTg1Pa/QGcunB8qrpNDg4EDrfulKuhz/cXkJexq+b8x6s";

    fn key_line(p: &str) -> &str {
        p.lines().nth(1).unwrap().trim()
    }

    #[test]
    fn fixture_key_matches_const() {
        assert_eq!(key_line(PUB), PK);
    }

    #[test]
    fn good_signature_verifies() {
        assert_eq!(verify_signature(BLOB, GOOD, PK, "0.2.0"), Ok(()));
    }

    #[test]
    fn tampered_blob_rejected() {
        let mut b = BLOB.to_vec();
        b[0] ^= 1;
        assert_eq!(verify_signature(&b, GOOD, PK, "0.2.0"), Err(UpdateError::BadSignature));
    }

    #[test]
    fn wrong_trusted_comment_rejected() {
        assert_eq!(verify_signature(BLOB, WRONG_COMMENT, PK, "0.2.0"), Err(UpdateError::BadSignature));
        assert_eq!(verify_signature(BLOB, GOOD, PK, "0.2.1"), Err(UpdateError::BadSignature));
        assert_eq!(verify_signature(BLOB, WRONG_COMMENT, PK, "0.1.5"), Ok(()));
    }

    #[test]
    fn tampered_trusted_comment_rejected() {
        let t = GOOD.replace("recorder-rs 0.2.0", "recorder-rs 0.2.1");
        assert_ne!(t, GOOD);
        assert_eq!(verify_signature(BLOB, &t, PK, "0.2.1"), Err(UpdateError::BadSignature));
    }

    #[test]
    fn other_key_rejected() {
        assert_eq!(verify_signature(BLOB, OTHER_KEY_SIG, PK, "0.2.0"), Err(UpdateError::BadSignature));
        assert_eq!(verify_signature(BLOB, GOOD, key_line(OTHER_PUB), "0.2.0"), Err(UpdateError::BadSignature));
        assert_eq!(verify_signature(BLOB, OTHER_KEY_SIG, key_line(OTHER_PUB), "0.2.0"), Ok(()));
        let mut k = PK.as_bytes().to_vec();
        k[20] = if k[20] == b'A' { b'B' } else { b'A' };
        let k = String::from_utf8(k).unwrap();
        assert!(matches!(
            verify_signature(BLOB, GOOD, &k, "0.2.0"),
            Err(UpdateError::BadSignature | UpdateError::Malformed(_))
        ));
    }

    #[test]
    fn garbage_inputs() {
        assert_eq!(verify_signature(BLOB, "nonsense", PK, "0.2.0"), Err(UpdateError::BadSignature));
        assert_eq!(verify_signature(BLOB, "", PK, "0.2.0"), Err(UpdateError::BadSignature));
        assert!(matches!(verify_signature(BLOB, GOOD, "", "0.2.0"), Err(UpdateError::Malformed(_))));
        assert!(matches!(verify_signature(BLOB, GOOD, "RWnotakey", "0.2.0"), Err(UpdateError::Malformed(_))));
    }

    #[test]
    fn truncated_signature_rejected() {
        for cut in [GOOD.len() - 10, GOOD.len() / 2, 60, 1] {
            assert_eq!(verify_signature(BLOB, &GOOD[..cut], PK, "0.2.0"), Err(UpdateError::BadSignature), "cut {cut}");
        }
    }

    #[test]
    fn empty_payload() {
        assert_eq!(verify_signature(b"", EMPTY_SIG, PK, "0.2.0"), Ok(()));
        assert_eq!(verify_signature(BLOB, EMPTY_SIG, PK, "0.2.0"), Err(UpdateError::BadSignature));
        assert_eq!(verify_signature(b"", GOOD, PK, "0.2.0"), Err(UpdateError::BadSignature));
    }

    #[test]
    fn signature_for_other_file_rejected() {
        assert_eq!(verify_signature(OTHER, OTHER_SIG, PK, "0.2.0"), Ok(()));
        assert_eq!(verify_signature(BLOB, OTHER_SIG, PK, "0.2.0"), Err(UpdateError::BadSignature));
    }

    #[test]
    fn legacy_signature_rejected() {
        assert_eq!(verify_signature(BLOB, LEGACY, PK, "0.2.0"), Err(UpdateError::BadSignature));
    }

    struct Trickle<'a>(&'a [u8]);
    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.0.len().min(1).min(buf.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    struct Boom;
    impl Read for Boom {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("boom"))
        }
    }

    #[test]
    fn reader_streams_in_pieces_and_reports_io_errors() {
        assert_eq!(verify_signature_reader(Trickle(BLOB), GOOD, PK, "0.2.0"), Ok(()));
        assert_eq!(verify_signature_reader(Trickle(&BLOB[1..]), GOOD, PK, "0.2.0"), Err(UpdateError::BadSignature));
        assert!(matches!(verify_signature_reader(Boom, GOOD, PK, "0.2.0"), Err(UpdateError::Install(_))));
    }

    #[test]
    fn minisign_verifier_binds_version() {
        let v = MinisignVerifier { pubkey: PK };
        assert_eq!(v.verify(BLOB, GOOD, "0.2.0"), Ok(()));
        assert_eq!(v.verify(BLOB, GOOD, "0.1.5"), Err(UpdateError::BadSignature));
        let dynv: &dyn Verifier = &v;
        assert_eq!(dynv.verify(BLOB, "x", "0.2.0"), Err(UpdateError::BadSignature));
    }
}
