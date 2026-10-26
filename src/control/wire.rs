//! Line framing, the per-launch token and its file. Std-only apart from the OS RNG.
//! Read timeouts are the caller's job: `read_frame` blocks on the stream it is given.

use super::Request;
use serde::{Deserialize, Serialize};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};

pub const MAX_FRAME: usize = 64 * 1024;

/// Nested, not `#[serde(flatten)]`: flatten buffers through `Content` and silently ignores unknown top-level fields.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub token: String,
    pub request: Request,
}

impl std::fmt::Debug for Envelope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Envelope").field("token", &"<redacted>").field("request", &self.request).finish()
    }
}

/// `Ok(None)` = clean EOF. At most `MAX_FRAME + 1` bytes are ever buffered.
pub fn read_frame(r: &mut impl BufRead) -> Result<Option<String>, String> {
    let mut buf = Vec::new();
    let n = Read::by_ref(r).take(MAX_FRAME as u64 + 1).read_until(b'\n', &mut buf).map_err(|e| e.to_string())?;
    if n == 0 {
        return Ok(None);
    }
    if buf.last() != Some(&b'\n') {
        return Err(if buf.len() > MAX_FRAME { "frame too large" } else { "truncated frame" }.into());
    }
    buf.pop();
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    if buf.is_empty() {
        return Err("empty frame".into());
    }
    String::from_utf8(buf).map(Some).map_err(|_| "frame is not UTF-8".into())
}

pub fn write_frame(w: &mut impl Write, json: &str) -> std::io::Result<()> {
    if json.len() > MAX_FRAME || json.contains('\n') {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "frame too large or multi-line"));
    }
    w.write_all(json.as_bytes())?;
    w.write_all(b"\n")?;
    w.flush()
}

/// Length is public (tokens are fixed-length); content comparison does not short-circuit.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && std::hint::black_box(a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y))) == 0
}

pub fn token_eq(a: &str, b: &str) -> bool {
    !a.is_empty() && ct_eq(a.as_bytes(), b.as_bytes())
}

const TOKEN_LEN: usize = 64;

fn token_ok(t: &str) -> bool {
    t.len() == TOKEN_LEN && t.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn os_fill(b: &mut [u8]) -> Result<(), String> {
    use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPTGENRANDOM_FLAGS, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
    let st = unsafe { BCryptGenRandom(None, b, BCRYPTGENRANDOM_FLAGS(BCRYPT_USE_SYSTEM_PREFERRED_RNG.0)) };
    if st.is_ok() { Ok(()) } else { Err("OS random generator failed".into()) }
}

fn token_from(fill: impl FnOnce(&mut [u8]) -> Result<(), String>) -> Result<String, String> {
    let mut b = [0u8; TOKEN_LEN / 2];
    fill(&mut b)?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// 256 bits from the OS CSPRNG; an RNG failure is an error, never a weak token.
pub fn new_token() -> Result<String, String> {
    token_from(os_fill)
}

/// `%LOCALAPPDATA%\recorder-rs\mcp.token`. No usable `LOCALAPPDATA` is an error: a relative fallback would put the secret in
/// whatever folder the process happens to run from.
pub fn token_path() -> Result<PathBuf, String> {
    token_path_in(std::env::var_os("LOCALAPPDATA"))
}

fn token_path_in(local_app_data: Option<std::ffi::OsString>) -> Result<PathBuf, String> {
    match local_app_data.map(PathBuf::from) {
        Some(d) if d.is_absolute() => Ok(d.join("recorder-rs").join("mcp.token")),
        _ => Err("LOCALAPPDATA is not set, so there is no safe place for the token file".into()),
    }
}

/// The temp file is created with a protected current-user-only DACL and renamed over the old token, so no other account can read the secret, not even for a moment.
pub fn write_token(path: &Path, token: &str) -> Result<(), String> {
    if !token_ok(token) {
        return Err("malformed token".into());
    }
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("token.tmp");
    let _ = std::fs::remove_file(&tmp); // CREATE_NEW applies the DACL only to a file that did not exist
    let write = || -> Result<(), String> {
        let mut f = super::pipe::create_private_file(&tmp)?;
        f.write_all(token.as_bytes()).and_then(|_| f.sync_all()).map_err(|e| e.to_string())?;
        drop(f);
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    };
    let r = write();
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

pub fn read_token(path: &Path) -> Result<String, String> {
    let mut s = String::new();
    std::fs::File::open(path).map_err(|e| e.to_string())?.take(TOKEN_LEN as u64 + 8).read_to_string(&mut s).map_err(|e| e.to_string())?;
    let t = s.trim_end_matches(['\r', '\n']);
    if token_ok(t) { Ok(t.to_string()) } else { Err("malformed token file".into()) }
}

/// New token to the file first, then in memory: a failed write keeps the old token valid.
pub fn regenerate_token(path: &Path, current: &std::sync::Mutex<String>) -> Result<(), String> {
    let t = new_token()?;
    write_token(path, &t)?;
    *current.lock().unwrap_or_else(|e| e.into_inner()) = t;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn rd(b: &[u8]) -> Result<Option<String>, String> {
        read_frame(&mut Cursor::new(b.to_vec()))
    }

    #[test]
    fn frames_round_trip_and_eof() {
        let mut r = Cursor::new(b"{\"a\":1}\n{\"b\":2}\n".to_vec());
        assert_eq!(read_frame(&mut r).unwrap().as_deref(), Some("{\"a\":1}"));
        assert_eq!(read_frame(&mut r).unwrap().as_deref(), Some("{\"b\":2}"));
        assert_eq!(read_frame(&mut r).unwrap(), None);
    }

    #[test]
    fn crlf_is_trimmed_once() {
        assert_eq!(rd(b"x\r\n").unwrap().as_deref(), Some("x"));
        assert_eq!(rd(b"x\r\r\n").unwrap().as_deref(), Some("x\r"));
    }

    #[test]
    fn oversized_frame_is_an_error_without_buffering_it_all() {
        assert_eq!(rd(&vec![b'x'; MAX_FRAME + 10]), Err("frame too large".to_string()));
        let mut with_nl = vec![b'x'; MAX_FRAME + 1];
        with_nl.push(b'\n');
        assert!(rd(&with_nl).is_err());
    }

    #[test]
    fn frame_of_exactly_max_is_accepted_and_one_more_is_not() {
        let mut ok = vec![b'x'; MAX_FRAME];
        ok.push(b'\n');
        assert_eq!(rd(&ok).unwrap().unwrap().len(), MAX_FRAME);
        let mut crlf = vec![b'x'; MAX_FRAME];
        crlf.extend_from_slice(b"\r\n");
        assert!(rd(&crlf).is_err());
    }

    struct Endless {
        served: usize,
    }
    impl Read for Endless {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.served += buf.len();
            assert!(self.served < 10 * MAX_FRAME, "read far past the limit");
            buf.fill(b'x');
            Ok(buf.len())
        }
    }

    #[test]
    fn endless_stream_stops_at_the_limit() {
        let mut r = std::io::BufReader::new(Endless { served: 0 });
        assert!(read_frame(&mut r).is_err());
    }

    #[test]
    fn partial_zero_and_garbage_frames_are_errors() {
        assert!(rd(b"{\"a\":1").is_err());
        assert!(rd(b"\n").is_err());
        assert!(rd(b"\r\n").is_err());
        let mut r = Cursor::new(b"{\"a\":1}\ngarbage".to_vec());
        assert!(read_frame(&mut r).unwrap().is_some());
        assert!(read_frame(&mut r).is_err());
        assert!(rd(b"\xff\xfe\n").is_err());
    }

    #[test]
    fn read_error_is_an_error() {
        struct Bad;
        impl Read for Bad {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("boom"))
            }
        }
        assert!(read_frame(&mut std::io::BufReader::new(Bad)).is_err());
    }

    #[test]
    fn write_frame_appends_newline_and_refuses_embedded_or_oversized() {
        let mut out = Vec::new();
        write_frame(&mut out, "{\"a\":1}").unwrap();
        assert_eq!(out, b"{\"a\":1}\n");
        assert!(write_frame(&mut Vec::new(), "a\nb").is_err());
        assert!(write_frame(&mut Vec::new(), &"x".repeat(MAX_FRAME + 1)).is_err());
        assert!(write_frame(&mut Vec::new(), &"x".repeat(MAX_FRAME)).is_ok());
    }

    #[test]
    fn token_is_64_lower_hex_and_unique() {
        let (a, b) = (new_token().unwrap(), new_token().unwrap());
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)));
        assert_ne!(a, b);
    }

    #[test]
    fn rng_failure_is_an_error_and_fill_bytes_become_hex() {
        assert_eq!(token_from(|_| Err("x".into())), Err("x".into()));
        assert_eq!(token_from(|b| { b.fill(0xab); Ok(()) }).unwrap(), "ab".repeat(32));
    }

    #[test]
    fn ct_eq_cases() {
        assert!(ct_eq(b"", b""));
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"xbc"));
        assert!(!ct_eq(b"abc", b"abx"));
        assert!(!ct_eq(b"abc", b"ab"));
        assert!(!ct_eq(b"ab", b"abc"));
        assert!(!ct_eq(&[0], &[0, 0]));
        assert!(!ct_eq(&[1], &[3]));
    }

    #[test]
    fn token_eq_cases() {
        assert!(token_eq("ab", "ab"));
        assert!(!token_eq("ab", "ac"));
        assert!(!token_eq("ab", "abc"));
        assert!(!token_eq("", ""));
        assert!(!token_eq("", "a"));
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rec-wire-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn token_file_round_trip() {
        let d = tmp("rt");
        let p = d.join("sub").join("mcp.token");
        assert!(read_token(&p).is_err());
        let t = new_token().unwrap();
        write_token(&p, &t).unwrap();
        assert_eq!(read_token(&p).unwrap(), t);
        let t2 = new_token().unwrap();
        write_token(&p, &t2).unwrap();
        assert_eq!(read_token(&p).unwrap(), t2);
        assert!(!p.with_extension("token.tmp").exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn write_token_refuses_a_malformed_token() {
        let d = tmp("wbad");
        let p = d.join("t");
        assert!(write_token(&p, "short").is_err());
        assert!(!p.exists());
    }

    #[test]
    fn read_token_rejects_malformed_or_oversized_files() {
        let d = tmp("bad");
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("t");
        for bad in ["", "abc", &"g".repeat(64), &"a".repeat(65)] {
            std::fs::write(&p, bad).unwrap();
            assert!(read_token(&p).is_err(), "{bad:?}");
        }
        std::fs::write(&p, vec![b'a'; 10_000_000]).unwrap();
        assert!(read_token(&p).is_err());
        std::fs::write(&p, format!("{}\r\n", "a".repeat(64))).unwrap();
        assert_eq!(read_token(&p).unwrap(), "a".repeat(64));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn regenerate_changes_memory_and_file_together_and_keeps_old_on_failure() {
        let d = tmp("regen");
        let p = d.join("mcp.token");
        let old = new_token().unwrap();
        write_token(&p, &old).unwrap();
        let cur = std::sync::Mutex::new(old.clone());
        regenerate_token(&p, &cur).unwrap();
        let now = cur.lock().unwrap().clone();
        assert_ne!(now, old);
        assert_eq!(read_token(&p).unwrap(), now);
        let bad = d.join("mcp.token").join("nested").join("t");
        assert!(regenerate_token(&bad, &cur).is_err());
        assert_eq!(*cur.lock().unwrap(), now);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn token_path_is_under_recorder_rs() {
        assert!(token_path().unwrap().ends_with(Path::new("recorder-rs").join("mcp.token")));
        assert_eq!(token_path_in(Some(r"C:\Users\x\AppData\Local".into())).unwrap(), Path::new(r"C:\Users\x\AppData\Local\recorder-rs\mcp.token"));
    }

    #[test]
    fn token_path_refuses_a_missing_or_relative_local_app_data() {
        for bad in [None, Some("".into()), Some(r"relative\dir".into())] {
            assert!(token_path_in(bad).is_err());
        }
    }

    #[test]
    fn debug_never_prints_the_token() {
        let t = new_token().unwrap();
        let e = Envelope { token: t.clone(), request: Request::Status };
        assert!(!format!("{e:?}").contains(&t));
        assert!(!format!("{e:#?}").contains(&t));
    }

    fn env(j: &str) -> Result<Envelope, serde_json::Error> {
        serde_json::from_str(j)
    }

    #[test]
    fn envelope_accepts_valid_and_round_trips() {
        let e = env(r#"{"token":"t","request":{"op":"start_recording","args":{"audio":"mic","max_seconds":60}}}"#).unwrap();
        assert_eq!(e.token, "t");
        assert_eq!(e.request, Request::StartRecording { audio: Some(super::super::AudioArg::Mic), max_seconds: Some(60) });
        assert_eq!(env(r#"{"token":"t","request":{"op":"status"}}"#).unwrap().request, Request::Status);
        let j = serde_json::to_string(&e).unwrap();
        assert_eq!(env(&j).unwrap().request, e.request);
    }

    #[test]
    fn envelope_rejects_malformed() {
        let bad = [
            r#"{"request":{"op":"status"}}"#,
            r#"{"token":"t"}"#,
            r#"{"token":"t","request":{"op":"status"},"extra":1}"#,
            r#"{"token":"t","request":{"op":"status","extra":1}}"#,
            r#"{"token":"t","op":"status"}"#,
            r#"{"token":"t","token":"u","request":{"op":"status"}}"#,
            r#"{"token":null,"request":{"op":"status"}}"#,
            r#"{"token":5,"request":{"op":"status"}}"#,
            r#"{"token":"t","request":{"op":"rm_rf","args":{}}}"#,
            r#"{"token":"t","request":{"op":"start_recording","args":{"max_seconds":-1}}}"#,
            r#"{"token":"t","request":{"op":"list_recordings","args":{"limit":1.5}}}"#,
            r#"{"token":"t","request":{"op":"list_recordings","args":{"limit":4294967296}}}"#,
            r#"{"token":"t","request":{"op":"job_status","args":{"id":18446744073709551616}}}"#,
            r#"{"token":"t","request":{"op":"job_status","args":{"id":1e30}}}"#,
            r#"{"token":"t","request":{"op":"job_status","args":{"id":-1}}}"#,
            r#"{"token":"t","request":{"op":"job_status","args":null}}"#,
            r#"{"token":"t","request":{"op":"get_recording_info","args":null}}"#,
            r#"{"token":"t","request":{"op":"get_recording_info","args":{"name":"a","x":1}}}"#,
            r#"{"token":"t","token":"u","request":{"op":"status"}}"#,
            r#"[]"#,
            r#"null"#,
        ];
        for b in bad {
            assert!(env(b).is_err(), "accepted: {b}");
        }
    }
}
