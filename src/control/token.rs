//! Token primitives: the OS random generator, the hex token format and where the token file lives. Std plus the
//! platform path facade only (no crate-internal types), so every OS's rules run in unit tests on every OS.

use crate::platform::paths::{state_dir, Os, NO_STATE_DIR};
use std::path::PathBuf;

pub(super) const TOKEN_LEN: usize = 64;

/// Fixed-length lower-case hex, nothing else.
pub(super) fn token_ok(t: &str) -> bool {
    t.len() == TOKEN_LEN && t.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

/// Fills `buf` from the OS CSPRNG (BCrypt on Windows, `getrandom(2)` elsewhere). Failure is an error, never weak bytes.
#[cfg(windows)]
pub fn fill_random(buf: &mut [u8]) -> Result<(), String> {
    use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPTGENRANDOM_FLAGS, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
    let st = unsafe { BCryptGenRandom(None, buf, BCRYPTGENRANDOM_FLAGS(BCRYPT_USE_SYSTEM_PREFERRED_RNG.0)) };
    if st.is_ok() { Ok(()) } else { Err("OS random generator failed".into()) }
}

#[cfg(not(windows))]
pub fn fill_random(buf: &mut [u8]) -> Result<(), String> {
    getrandom::fill(buf).map_err(|_| "OS random generator failed".to_string())
}

/// A temp file suffix no other write of this or a running process uses.
#[cfg(feature = "remote")]
pub(super) fn temp_suffix() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    format!(".{}.{}.tmp", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

pub(super) fn token_from(fill: impl FnOnce(&mut [u8]) -> Result<(), String>) -> Result<String, String> {
    let mut b = [0u8; TOKEN_LEN / 2];
    fill(&mut b)?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// 256 bits from the OS CSPRNG; an RNG failure is an error, never a weak token.
pub fn new_token() -> Result<String, String> {
    token_from(fill_random)
}

/// `<state dir>/mcp.token` (`platform::paths::state_dir`). No usable base directory is an error: a relative fallback would
/// put the secret in whatever folder the process happens to run from.
pub fn token_path() -> Result<PathBuf, String> {
    token_file(Os::HOST, state_dir())
}

#[cfg(test)]
fn token_path_for(os: Os, env: &dyn Fn(&str) -> Option<String>) -> Result<PathBuf, String> {
    token_file(os, crate::platform::paths::resolve(os, env, crate::platform::paths::Dir::State))
}

fn token_file(os: Os, state: Option<PathBuf>) -> Result<PathBuf, String> {
    match state {
        // the path facade accepts a relative `LOCALAPPDATA` (the old token code never did), so the check stays here; the
        // Linux and macOS rules already refuse a relative base
        Some(d) if os != Os::Windows || d.is_absolute() => Ok(d.join("mcp.token")),
        _ => Err(format!("{NO_STATE_DIR}, so there is no safe place for the token file")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::paths::{resolve, Dir, Os};
    use std::path::Path;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn new_token_is_64_hex_chars_and_not_repeated() {
        let (a, b) = (new_token().unwrap(), new_token().unwrap());
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)));
        assert!(token_ok(&a));
        assert_ne!(a, b);
    }

    #[test]
    fn fill_random_fills_and_differs_between_calls() {
        let (mut a, mut b) = ([0u8; 32], [0u8; 32]);
        fill_random(&mut a).unwrap();
        fill_random(&mut b).unwrap();
        assert_ne!(a, [0u8; 32]);
        assert_ne!(a, b);
        assert!(fill_random(&mut []).is_ok());
    }

    #[test]
    fn rng_failure_is_an_error_and_fill_bytes_become_hex() {
        assert_eq!(token_from(|_| Err("x".into())), Err("x".into()));
        assert_eq!(token_from(|b| { b.fill(0xab); Ok(()) }).unwrap(), "ab".repeat(32));
        assert_eq!(token_from(|b| { b.fill(0x05); Ok(()) }).unwrap(), "05".repeat(32));
    }

    #[test]
    fn token_path_uses_state_dir() {
        let e = env(&[("XDG_STATE_HOME", "/s"), ("HOME", "/h")]);
        assert_eq!(token_path_for(Os::Linux, &e).unwrap(), Path::new("/s/recorder-rs/mcp.token"));
        let e = env(&[("HOME", "/h")]);
        assert_eq!(token_path_for(Os::Linux, &e).unwrap(), Path::new("/h/.local/state/recorder-rs/mcp.token"));
        assert_eq!(resolve(Os::Linux, &e, Dir::State).map(|d| d.join("mcp.token")), token_path_for(Os::Linux, &e).ok());
        let e = env(&[("HOME", "/h")]);
        assert_eq!(token_path_for(Os::Macos, &e).unwrap(), Path::new("/h/Library/Application Support/recorder-rs/mcp.token"));
        // the real facade agrees with the injected one on the real environment
        if let (Some(d), Ok(p)) = (state_dir(), token_path()) {
            assert_eq!(p, d.join("mcp.token"));
        }
    }

    #[cfg(windows)]
    #[test]
    fn token_path_on_windows_is_under_local_app_data() {
        let e = env(&[("LOCALAPPDATA", r"C:\Users\x\AppData\Local")]);
        assert_eq!(token_path_for(Os::Windows, &e).unwrap(), std::path::PathBuf::from(r"C:\Users\x\AppData\Local\recorder-rs\mcp.token"));
    }

    #[test]
    fn token_path_refuses_a_missing_empty_or_relative_base() {
        let none: [(&str, &str); 0] = [];
        let rel = [("XDG_STATE_HOME", "rel/dir"), ("HOME", "also/rel")];
        for pairs in [&none[..], &[("HOME", "")][..], &rel[..], &[("XDG_STATE_HOME", ""), ("HOME", "")][..]] {
            let e = env(pairs);
            let err = token_path_for(Os::Linux, &e).unwrap_err();
            assert!(err.starts_with(NO_STATE_DIR), "{err}");
        }
        let e = env(&[("LOCALAPPDATA", r"relative\dir")]);
        assert!(token_path_for(Os::Windows, &e).is_err());
        let e = env(&[("LOCALAPPDATA", "")]);
        assert!(token_path_for(Os::Windows, &e).is_err());
    }
}
