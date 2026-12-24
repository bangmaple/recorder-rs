use super::release::{parse_release, MAX_JSON};
use crate::platform::process::SpawnTied;
use super::verify::{host_allowed, API_HOSTS, DOWNLOAD_HOSTS};
use super::{Downloader, Release, ReleaseSource, UpdateError, MAX_EXE};
use crate::editor::cmd::export_command;
#[cfg(any(test, feature = "update-mock"))]
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// Notes for the Task 10 caller (no behaviour here):
// - A `RateLimited` reset of 0 (no header) should be treated as "now + 1 h" and any reset beyond now + 24 h clamped
//   to now + 24 h, so a hostile or odd header cannot park the auto-check for years.
// - `GithubSource::tmp` must be unique per process (like `recorder-test-<pid>-...`); this module deletes the two files
//   it creates there, but two processes sharing one directory would overwrite each other's header dump.
// - Run one updater (check or download) at a time: the part and header files are keyed by the destination path.

const POLL: Duration = Duration::from_millis(50);
const MAX_LINE: usize = 8192;
const MAX_HEADERS: u64 = 64 * 1024;
const MAX_HOPS: usize = 3;
const REDIRECTS: [u16; 5] = [301, 302, 303, 307, 308];
const CURL_MISSING: &str = if cfg!(windows) { "curl.exe not found" } else { "curl not found" };
const CURLE_FILESIZE_EXCEEDED: i32 = 63;

fn os<const N: usize>(a: [&str; N]) -> Vec<OsString> {
    a.into_iter().map(OsString::from).collect()
}

fn user_agent() -> String {
    format!("User-Agent: recorder-rs/{}", env!("CARGO_PKG_VERSION"))
}

pub fn api_url(repo: &str) -> String {
    format!("https://api.github.com/repos/{repo}/releases/latest")
}

/// `owner/name`, ASCII letters, digits, `-`, `_`, `.` only: nothing that could change the host, path depth or query.
fn valid_repo(repo: &str) -> bool {
    let ok = |s: &str| !s.is_empty() && s != "." && s != ".." && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    repo.split_once('/').is_some_and(|(o, n)| ok(o) && ok(n))
}

/// One request, no redirect following (`--max-redirs 0`, no `-L`): `follow` validates every hop before the next
/// request, so curl never contacts an unvetted host. `-q` first so a user `.curlrc` cannot undo any of this.
pub fn api_curl_args(url: &str, hdr: &Path, body: &Path) -> Vec<OsString> {
    let mut a = os(["-q", "-sS", "--proto", "=https", "--proto-redir", "=https", "--max-redirs", "0", "--tlsv1.2", "--connect-timeout", "15", "--max-time", "30"]);
    a.extend(os(["-H", &user_agent(), "-H", "Accept: application/vnd.github+json", "-H", "X-GitHub-Api-Version: 2022-11-28", "-D"]));
    a.extend([hdr.into(), "-o".into(), body.into(), "-w".into(), "%{url_effective}".into(), url.into()]);
    a
}

/// Download hops carry only the `User-Agent`: the API headers are not sent to the signed asset hosts. A stalled
/// transfer ends through the speed limit; the total cap only stops a trickle (512 MiB at 37 KiB/s still fits).
pub fn download_curl_args(url: &str, max: u64, dest: &Path, hdr: &Path) -> Vec<OsString> {
    let mut a = os(["-q", "--fail", "--silent", "--show-error", "--proto", "=https", "--proto-redir", "=https", "--max-redirs", "0", "--tlsv1.2"]);
    a.extend(["--max-filesize".into(), max.to_string().into()]);
    a.extend(os(["--speed-limit", "1024", "--speed-time", "30", "--connect-timeout", "15", "--max-time", "14400", "-H", &user_agent(), "-D"]));
    a.extend([hdr.into(), "-w".into(), "%{url_effective}".into(), "-o".into(), dest.into(), url.into()]);
    a
}

#[derive(Debug, Clone, PartialEq)]
pub struct Head {
    pub status: u16,
    pub remaining: Option<u64>,
    pub reset: Option<u64>,
    pub retry_after: Option<u64>,
    /// `location` of the block; two different values become `""` (rejected later)
    pub location: Option<String>,
}

/// Last final (non-1xx) response block of a curl `-D` dump, i.e. the one after all redirects. Header names are
/// case-insensitive, CRLF and LF both work, folded and over-long lines are ignored, and when a header repeats the
/// strictest value wins (lowest remaining, latest reset and retry-after).
pub fn parse_last_head(dump: &str) -> Option<Head> {
    let text = dump.replace("\r\n", "\n");
    let mut last = None;
    for block in text.split("\n\n") {
        let mut lines = block.lines().skip_while(|l| l.is_empty());
        let Some(first) = lines.next() else { continue };
        let mut parts = first.split_whitespace();
        if !parts.next().is_some_and(|p| p.len() >= 5 && p[..5].eq_ignore_ascii_case("HTTP/")) {
            continue;
        }
        let Some(status) = parts.next().and_then(|s| s.parse::<u16>().ok()).filter(|s| (200..=599).contains(s)) else { continue };
        let mut h = Head { status, remaining: None, reset: None, retry_after: None, location: None };
        for line in lines.filter(|l| l.len() <= MAX_LINE) {
            let Some((name, value)) = line.split_once(':') else { continue };
            let name = name.to_ascii_lowercase();
            if name == "location" {
                let v = value.trim();
                h.location = Some(match &h.location {
                    Some(p) if p != v => String::new(),
                    _ => v.to_string(),
                });
                continue;
            }
            let Ok(v) = value.trim().parse::<u64>() else { continue };
            let pick = |cur: Option<u64>, f: fn(u64, u64) -> u64| Some(cur.map_or(v, |c| f(c, v)));
            match name.as_str() {
                "x-ratelimit-remaining" => h.remaining = pick(h.remaining, u64::min),
                "x-ratelimit-reset" => h.reset = pick(h.reset, u64::max),
                "retry-after" => h.retry_after = pick(h.retry_after, u64::max),
                _ => {}
            }
        }
        last = Some(h);
    }
    last
}

/// `loc` resolved against `base` (an https URL) to an absolute https URL, or `None` for anything else: other
/// schemes, backslashes, control characters or spaces, query-only references.
pub fn resolve_location(base: &str, loc: &str) -> Option<String> {
    if loc.is_empty() || !loc.bytes().all(|b| b.is_ascii_graphic()) || loc.contains('\\') {
        return None;
    }
    if loc.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://")) {
        return Some(loc.to_string());
    }
    if loc.starts_with("//") {
        return Some(format!("https:{loc}"));
    }
    if loc.find([':', '/', '?', '#']).is_some_and(|i| loc.as_bytes()[i] == b':') {
        return None;
    }
    let rest = base.get(8..)?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let origin = &base[..8 + end];
    if loc.starts_with('/') {
        return Some(format!("{origin}{loc}"));
    }
    if loc.starts_with(['?', '#']) {
        return None;
    }
    let path = rest[end..].split(['?', '#']).next().unwrap_or("");
    let dir = &path[..path.rfind('/').map_or(0, |i| i + 1)];
    Some(format!("{origin}{}{loc}", if dir.is_empty() { "/" } else { dir }))
}

/// 200 parses the release, 404 is no release, an exhausted limit (403/429 with remaining 0, or any 429, or a 403 or 429
/// carrying `retry-after`) is `RateLimited` with the reset time (`x-ratelimit-reset`, else now + `retry-after`, else 0).
pub fn classify(head: &Head, body: &str, now: u64) -> Result<Release, UpdateError> {
    let limited = match head.status {
        429 => true,
        403 => head.remaining == Some(0) || head.retry_after.is_some(),
        _ => false,
    };
    match head.status {
        200 => parse_release(body),
        404 => Err(UpdateError::NoRelease),
        _ if limited => Err(UpdateError::RateLimited {
            reset_epoch: head.reset.or(head.retry_after.map(|s| now.saturating_add(s))).unwrap_or(0),
        }),
        s => Err(UpdateError::Network(format!("HTTP {s}"))),
    }
}

pub fn default_curl() -> PathBuf {
    crate::platform::net::curl_program()
}

fn read_capped(path: &Path, cap: u64) -> Result<String, UpdateError> {
    let mut buf = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(cap + 1).read_to_end(&mut buf))
        .map_err(|_| UpdateError::Network("cannot read curl output".into()))?;
    if buf.len() as u64 > cap {
        return Err(UpdateError::TooLarge);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn drain(p: Option<impl Read + Send + 'static>, cap: u64) -> Option<std::thread::JoinHandle<String>> {
    p.map(|mut p| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = (&mut p).take(cap).read_to_end(&mut buf);
            let _ = std::io::copy(&mut p, &mut std::io::sink());
            String::from_utf8_lossy(&buf).into_owned()
        })
    })
}

/// Runs curl, polling every 50 ms: `cancel` or a `tick` error kills and reaps the child. Returns status, stdout, stderr.
fn run(program: &Path, args: &[OsString], cancel: &AtomicBool, mut tick: impl FnMut() -> Result<(), UpdateError>) -> Result<(ExitStatus, String, String), UpdateError> {
    let mut child = export_command(&program.to_string_lossy())
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_tied()
        .map_err(|e| UpdateError::Network(if e.kind() == std::io::ErrorKind::NotFound { CURL_MISSING.into() } else { "cannot start curl.exe".into() }))?;
    crate::engine::ffmpeg::assign_to_kill_on_close_job(&child);
    let (out, err) = (drain(child.stdout.take(), 4096), drain(child.stderr.take(), 4096));
    let text = |t: Option<std::thread::JoinHandle<String>>| t.and_then(|t| t.join().ok()).unwrap_or_default();
    let abort = |child: &mut std::process::Child, e| {
        let _ = child.kill();
        let _ = child.wait();
        Err(e)
    };
    loop {
        if cancel.load(Ordering::SeqCst) {
            return abort(&mut child, UpdateError::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(st)) => return Ok((st, text(out), text(err))),
            Ok(None) => {
                if let Err(e) = tick() {
                    return abort(&mut child, e);
                }
                std::thread::sleep(POLL);
            }
            Err(_) => return abort(&mut child, UpdateError::Network("waiting for curl.exe failed".into())),
        }
    }
}

/// Fixed user-facing error per curl exit class, plus the detail (exit code and stderr tail) for logs only.
fn curl_failed(status: ExitStatus, stderr: &str) -> (UpdateError, String) {
    let code = status.code();
    let tail: String = stderr.trim().chars().filter(|c| !c.is_control()).take(200).collect();
    let detail = format!("curl exit {}: {tail}", code.map_or("?".into(), |c| c.to_string()));
    let msg = match code {
        Some(CURLE_FILESIZE_EXCEEDED) => return (UpdateError::TooLarge, detail),
        Some(6) => "cannot resolve host",
        Some(7) => "cannot connect",
        Some(28) => "timed out",
        Some(35 | 60) => "TLS error",
        _ => "network error",
    };
    (UpdateError::Network(msg.into()), detail)
}

/// Requests `url` and follows redirects itself: every `location` is resolved, must be https on a host in `allowed`
/// and must be new, all before the next curl is spawned (at most `MAX_HOPS` redirects). Each hop's final URL is
/// checked again. Returns the head of the last response and its URL. `out` and `hdr` are cleared before every hop.
#[allow(clippy::too_many_arguments)]
fn follow(
    program: &Path,
    url: &str,
    allowed: &[&str],
    args: &dyn Fn(&str) -> Vec<OsString>,
    hdr: &Path,
    out: &Path,
    cancel: &AtomicBool,
    tick: &mut dyn FnMut() -> Result<(), UpdateError>,
    detail: &mut String,
) -> Result<(Head, String), UpdateError> {
    let mut url = url.to_string();
    let mut seen = vec![url.clone()];
    for hop in 0..=MAX_HOPS {
        for p in [hdr, out] {
            let _ = std::fs::remove_file(p);
        }
        let (st, effective, err) = run(program, &args(&url), cancel, &mut *tick)?;
        if !st.success() {
            let (e, d) = curl_failed(st, &err);
            *detail = d;
            return Err(e);
        }
        if !host_allowed(effective.trim(), allowed) {
            return Err(UpdateError::BadHost("final url".into()));
        }
        let head = parse_last_head(&read_capped(hdr, MAX_HEADERS)?).ok_or_else(|| UpdateError::Malformed("headers".into()))?;
        if !REDIRECTS.contains(&head.status) {
            return Ok((head, url));
        }
        if hop == MAX_HOPS {
            return Err(UpdateError::Network("too many redirects".into()));
        }
        let loc = head.location.as_deref().ok_or_else(|| UpdateError::Malformed("redirect".into()))?;
        let next = resolve_location(&url, loc).filter(|n| host_allowed(n, allowed)).ok_or_else(|| UpdateError::BadHost("redirect".into()))?;
        if seen.contains(&next) {
            return Err(UpdateError::Network("redirect loop".into()));
        }
        seen.push(next.clone());
        url = next;
    }
    unreachable!("the loop returns on its last hop")
}

fn now_epoch() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn store(slot: &Mutex<String>, detail: String) {
    if let Ok(mut s) = slot.lock() {
        *s = detail;
    }
}

pub struct GithubSource {
    pub repo: String,
    /// unique directory for the `-D` and `-o` files
    pub tmp: PathBuf,
    pub program: PathBuf,
    /// curl exit code and stderr tail of the last failure; for logs, never shown in the UI
    pub detail: Mutex<String>,
}

impl GithubSource {
    pub fn new(repo: String, tmp: PathBuf) -> Self {
        Self { repo, tmp, program: default_curl(), detail: Mutex::default() }
    }
}

impl ReleaseSource for GithubSource {
    fn latest(&self) -> Result<Release, UpdateError> {
        if !valid_repo(&self.repo) {
            return Err(UpdateError::Malformed("repo".into()));
        }
        std::fs::create_dir_all(&self.tmp).map_err(|_| UpdateError::Network("cannot create temp dir".into()))?;
        let (hdr, body) = (self.tmp.join("release.hdr"), self.tmp.join("release.json"));
        let result = (|| {
            let mut detail = String::new();
            let r = follow(&self.program, &api_url(&self.repo), API_HOSTS, &|u| api_curl_args(u, &hdr, &body), &hdr, &body, &AtomicBool::new(false), &mut || Ok(()), &mut detail);
            store(&self.detail, detail);
            let (head, _) = r?;
            let text = if head.status == 200 { read_capped(&body, MAX_JSON as u64)? } else { String::new() };
            classify(&head, &text, now_epoch())
        })();
        for p in [&hdr, &body] {
            let _ = std::fs::remove_file(p);
        }
        result
    }
}

pub fn part_path(dest: &Path) -> PathBuf {
    let mut p = dest.as_os_str().to_owned();
    p.push(".part");
    p.into()
}

fn hdr_path(dest: &Path) -> PathBuf {
    let mut p = dest.as_os_str().to_owned();
    p.push(".hdr");
    p.into()
}

pub struct CurlDownloader {
    pub program: PathBuf,
    /// every hop must be on one of these hosts
    pub hosts: &'static [&'static str],
    /// no file may be larger, whatever the caller asks
    pub cap: u64,
    /// curl exit code and stderr tail of the last failure; for logs, never shown in the UI
    pub detail: Mutex<String>,
}

impl CurlDownloader {
    pub fn with_program(program: PathBuf) -> Self {
        Self { program, hosts: DOWNLOAD_HOSTS, cap: MAX_EXE, detail: Mutex::default() }
    }
}

impl Default for CurlDownloader {
    fn default() -> Self {
        Self::with_program(default_curl())
    }
}

impl Downloader for CurlDownloader {
    fn fetch(&self, url: &str, max: u64, dest: &Path, cancel: &AtomicBool, progress: &(dyn Fn(u64) + Sync)) -> Result<String, UpdateError> {
        let max = max.min(self.cap);
        if !host_allowed(url, self.hosts) {
            return Err(UpdateError::BadHost("download url".into()));
        }
        if dest.symlink_metadata().is_ok() {
            return Err(UpdateError::Install("destination exists".into()));
        }
        let (part, hdr) = (part_path(dest), hdr_path(dest));
        let _ = std::fs::remove_file(&part);
        let size = || std::fs::metadata(&part).map_or(0, |m| m.len());
        let mut seen = 0;
        let result = (|| {
            let mut tick = || {
                let n = size();
                if n > max {
                    return Err(UpdateError::TooLarge);
                }
                if n != seen {
                    seen = n;
                    progress(n);
                }
                Ok(())
            };
            let mut detail = String::new();
            let r = follow(&self.program, url, self.hosts, &|u| download_curl_args(u, max, &part, &hdr), &hdr, &part, cancel, &mut tick, &mut detail);
            store(&self.detail, detail);
            let (head, final_url) = r?;
            if head.status != 200 {
                return Err(UpdateError::Network(format!("HTTP {}", head.status)));
            }
            match size() {
                0 => Err(UpdateError::Network("empty download".into())),
                n if n > max => Err(UpdateError::TooLarge),
                n => {
                    if n != seen {
                        progress(n);
                    }
                    Ok(final_url)
                }
            }
        })();
        let _ = std::fs::remove_file(&hdr);
        if result.is_err() {
            // a just-killed curl can still hold the file for a moment on Windows
            for _ in 0..5 {
                if std::fs::remove_file(&part).is_ok() || !part.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        result
    }
}

#[cfg(any(test, feature = "update-mock"))]
pub struct MockSource(pub Result<Release, UpdateError>);

#[cfg(any(test, feature = "update-mock"))]
impl ReleaseSource for MockSource {
    fn latest(&self) -> Result<Release, UpdateError> {
        self.0.clone()
    }
}

/// `files[url]` is written to `<dest>.part` in `chunks` pieces (progress after each, `delay` between, cancel checked
/// before each); `final_url` is what a redirect chain would end on.
#[cfg(any(test, feature = "update-mock"))]
pub struct MockDownloader {
    pub files: HashMap<String, Vec<u8>>,
    pub final_url: String,
    pub chunks: usize,
    pub delay: Duration,
}

#[cfg(any(test, feature = "update-mock"))]
impl MockDownloader {
    pub fn new(files: HashMap<String, Vec<u8>>, final_url: &str) -> Self {
        Self { files, final_url: final_url.into(), chunks: 1, delay: Duration::ZERO }
    }
}

#[cfg(any(test, feature = "update-mock"))]
impl Downloader for MockDownloader {
    fn fetch(&self, url: &str, max: u64, dest: &Path, cancel: &AtomicBool, progress: &(dyn Fn(u64) + Sync)) -> Result<String, UpdateError> {
        use std::io::Write;
        if !host_allowed(&self.final_url, DOWNLOAD_HOSTS) {
            return Err(UpdateError::BadHost("final url".into()));
        }
        let bytes = self.files.get(url).ok_or_else(|| UpdateError::Network("HTTP 404".into()))?;
        if bytes.len() as u64 > max.min(MAX_EXE) {
            return Err(UpdateError::TooLarge);
        }
        if dest.symlink_metadata().is_ok() {
            return Err(UpdateError::Install("destination exists".into()));
        }
        let part = part_path(dest);
        let io = |_| UpdateError::Network("cannot write download".into());
        let mut f = std::fs::File::create(&part).map_err(io)?;
        let step = bytes.len().div_ceil(self.chunks.max(1)).max(1);
        let mut done = 0;
        for piece in bytes.chunks(step) {
            if cancel.load(Ordering::SeqCst) {
                drop(f);
                let _ = std::fs::remove_file(&part);
                return Err(UpdateError::Cancelled);
            }
            std::thread::sleep(self.delay);
            f.write_all(piece).map_err(io)?;
            done += piece.len() as u64;
            progress(done);
        }
        if bytes.is_empty() {
            progress(0);
        }
        Ok(self.final_url.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;
    use std::sync::Mutex;

    const H200: &str = include_str!("../../tests/fixtures/update/headers_200.txt");
    const H403: &str = include_str!("../../tests/fixtures/update/headers_403_ratelimit.txt");
    const H429: &str = include_str!("../../tests/fixtures/update/headers_429.txt");
    const H404: &str = include_str!("../../tests/fixtures/update/headers_404.txt");
    const H302: &str = include_str!("../../tests/fixtures/update/headers_302_then_200.txt");
    const NEWER: &str = include_str!("../../tests/fixtures/update/newer.json");
    const EXE_URL: &str = "https://github.com/o/r/releases/download/v0.2.0/recorder-rs.exe";

    fn s(v: &[OsString]) -> Vec<String> {
        v.iter().map(|a| a.to_string_lossy().into_owned()).collect()
    }
    fn head(status: u16, remaining: Option<u64>, reset: Option<u64>, retry_after: Option<u64>) -> Head {
        Head { status, remaining, reset, retry_after, location: None }
    }
    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("recorder-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    fn mock(bytes: &[u8], final_url: &str) -> MockDownloader {
        MockDownloader::new(HashMap::from([(EXE_URL.to_string(), bytes.to_vec())]), final_url)
    }

    #[test]
    fn api_url_is_exact() {
        assert_eq!(api_url("o/r"), "https://api.github.com/repos/o/r/releases/latest");
    }

    #[test]
    fn repo_names_cannot_change_the_url() {
        for ok in ["o/r", "my-org/rec_order.rs", "a/b.c"] {
            assert!(valid_repo(ok), "{ok}");
        }
        for bad in ["", "o", "o/", "/r", "o/r/x", "o/r?x=1", "o/r#f", "o@h/r", "../r", "o/..", "o /r", "o/r\n", "o\\r", "o:1/r", "\u{e9}/r"] {
            assert!(!valid_repo(bad), "{bad:?}");
        }
    }

    #[test]
    fn api_args_are_exact() {
        let ua = format!("User-Agent: recorder-rs/{}", env!("CARGO_PKG_VERSION"));
        let got = s(&api_curl_args("https://api.github.com/repos/o/r/releases/latest", Path::new("h.txt"), Path::new("b.json")));
        let want = [
            "-q", "-sS", "--proto", "=https", "--proto-redir", "=https", "--max-redirs", "0", "--tlsv1.2", "--connect-timeout", "15", "--max-time", "30", "-H", &ua,
            "-H", "Accept: application/vnd.github+json", "-H", "X-GitHub-Api-Version: 2022-11-28", "-D", "h.txt", "-o", "b.json", "-w", "%{url_effective}",
            "https://api.github.com/repos/o/r/releases/latest",
        ];
        assert_eq!(got, want);
    }

    #[test]
    fn download_args_are_exact() {
        let ua = format!("User-Agent: recorder-rs/{}", env!("CARGO_PKG_VERSION"));
        let got = s(&download_curl_args(EXE_URL, 67_108_864, Path::new("x.new.part"), Path::new("x.new.hdr")));
        let want = [
            "-q", "--fail", "--silent", "--show-error", "--proto", "=https", "--proto-redir", "=https", "--max-redirs", "0", "--tlsv1.2", "--max-filesize", "67108864",
            "--speed-limit", "1024", "--speed-time", "30", "--connect-timeout", "15", "--max-time", "14400", "-H", &ua, "-D", "x.new.hdr", "-w", "%{url_effective}", "-o", "x.new.part", EXE_URL,
        ];
        assert_eq!(got, want);
    }

    #[test]
    fn the_url_is_one_argument_even_with_shell_characters() {
        let url = "https://github.com/o/r/x y;&|%PATH%\"$(x)";
        let a = s(&download_curl_args(url, 1, Path::new("d"), Path::new("h")));
        assert_eq!(a.last().unwrap(), url);
        assert_eq!(a.iter().filter(|x| x.contains(';')).count(), 1);
    }

    #[test]
    fn head_of_each_recorded_dump() {
        assert_eq!(parse_last_head(H200), Some(head(200, Some(59), Some(1761500000), None)));
        assert_eq!(parse_last_head(H403), Some(head(403, Some(0), Some(1761500000), None)));
        assert_eq!(parse_last_head(H429), Some(head(429, None, None, None)));
        assert_eq!(parse_last_head(H404), Some(head(404, Some(58), Some(1761500000), None)));
        assert_eq!(parse_last_head(H302), Some(head(200, Some(57), Some(1761500000), None)), "the block after the redirect wins");
    }

    #[test]
    fn fixtures_are_crlf_and_lf_dumps_parse_the_same() {
        assert!(H302.contains("\r\n"));
        assert_eq!(parse_last_head(&H302.replace("\r\n", "\n")), parse_last_head(H302));
    }

    #[test]
    fn redirect_chain_uses_the_last_block_and_not_the_location_header() {
        let d = "HTTP/1.1 302 Found\r\nlocation: https://evil.example/x\r\nx-ratelimit-remaining: 0\r\n\r\nHTTP/2 301\r\nLocation: https://api.github.com/a\r\n\r\nHTTP/2 200\r\n\r\n";
        assert_eq!(parse_last_head(d), Some(head(200, None, None, None)));
        assert_eq!(parse_last_head("HTTP/2 302\r\nlocation: https://x/\r\n\r\n"), Some(Head { location: Some("https://x/".into()), ..head(302, None, None, None) }));
    }

    #[test]
    fn interim_responses_are_skipped_and_garbage_is_none() {
        assert_eq!(parse_last_head("HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 403 Forbidden\r\nx-ratelimit-remaining: 0\r\n\r\n"), Some(head(403, Some(0), None, None)));
        for bad in ["", "\r\n\r\n", "hello\r\n\r\n", "HTTP/2\r\n\r\n", "HTTP/2 abc\r\n\r\n", "HTTP/2 99999\r\n\r\n", "HTTP/2 100\r\n\r\n", "x-ratelimit-remaining: 0\r\n"] {
            assert_eq!(parse_last_head(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn header_names_are_case_insensitive_and_values_trimmed() {
        for n in ["X-RateLimit-Remaining", "x-ratelimit-remaining", "X-RATELIMIT-REMAINING"] {
            assert_eq!(parse_last_head(&format!("HTTP/2 403\r\n{n}:   0 \t\r\n\r\n")).unwrap().remaining, Some(0), "{n}");
        }
        assert_eq!(parse_last_head("http/1.1 403 x\r\nRetry-After: 30\r\n\r\n").unwrap().retry_after, Some(30));
    }

    #[test]
    fn duplicate_headers_take_the_strictest_value() {
        let d = "HTTP/2 403\r\nx-ratelimit-remaining: 5\r\nx-ratelimit-remaining: 0\r\nx-ratelimit-remaining: 9\r\nx-ratelimit-reset: 100\r\nx-ratelimit-reset: 300\r\nx-ratelimit-reset: 200\r\nretry-after: 1\r\nretry-after: 7\r\n\r\n";
        assert_eq!(parse_last_head(d), Some(head(403, Some(0), Some(300), Some(7))));
    }

    #[test]
    fn folded_oversize_and_junk_values_are_ignored() {
        let long = format!("x-ratelimit-reset:{}5", " ".repeat(MAX_LINE));
        let d = format!("HTTP/2 403\r\nx-ratelimit-remaining: 0\r\n x-ratelimit-reset: 7\r\n\tretry-after: 8\r\n{long}\r\nx-ratelimit-reset: 12abc\r\nx-ratelimit-reset: -1\r\nx-ratelimit-reset: 99999999999999999999999\r\nno colon here\r\n: 5\r\nretry-after: Wed, 21 Oct 2026 07:28:00 GMT\r\n\r\n");
        assert_eq!(parse_last_head(&d), Some(head(403, Some(0), None, None)));
        assert_eq!(parse_last_head("HTTP/2 403\r\nx-ratelimit-remaining : 0\r\n\r\n").unwrap().remaining, None, "space before the colon is not that header");
    }

    #[test]
    fn classify_by_status() {
        let ok = classify(&head(200, None, None, None), &NEWER.replace("recorder-rs.exe", crate::update::EXE_ASSET), 0).unwrap();
        assert_eq!(ok.version, (0, 2, 0));
        assert!(matches!(classify(&head(200, None, None, None), "{", 0), Err(UpdateError::Malformed(_))));
        assert_eq!(classify(&head(404, None, None, None), "", 0), Err(UpdateError::NoRelease));
        assert_eq!(classify(&head(500, None, None, None), "", 0), Err(UpdateError::Network("HTTP 500".into())));
        assert_eq!(classify(&head(403, Some(12), None, None), "", 0), Err(UpdateError::Network("HTTP 403".into())), "a 403 that is not the limit is just an error");
        assert_eq!(classify(&head(302, None, None, None), "", 0), Err(UpdateError::Network("HTTP 302".into())));
    }

    #[test]
    fn rate_limits_carry_the_reset_time() {
        let limited = |e: u64| Err(UpdateError::RateLimited { reset_epoch: e });
        assert_eq!(classify(&parse_last_head(H403).unwrap(), "", 5), limited(1761500000));
        assert_eq!(classify(&parse_last_head(H429).unwrap(), "", 5), limited(0));
        assert_eq!(classify(&head(429, Some(3), Some(77), None), "", 5), limited(77));
        assert_eq!(classify(&head(429, None, None, Some(60)), "", 1000), limited(1060), "retry-after is relative to now");
        assert_eq!(classify(&head(403, Some(4), None, Some(10)), "", 100), limited(110), "secondary limit");
        assert_eq!(classify(&head(403, Some(0), Some(50), Some(10)), "", 100), limited(50), "reset header wins");
        assert_eq!(classify(&head(429, None, None, Some(u64::MAX)), "", 100), limited(u64::MAX));
    }

    #[test]
    fn recorded_403_body_is_not_a_release() {
        let body = include_str!("../../tests/fixtures/update/rate_limit_403.json");
        let h = parse_last_head(H403).unwrap();
        assert_eq!(classify(&h, body, 0), Err(UpdateError::RateLimited { reset_epoch: 1761500000 }));
    }

    #[test]
    fn mock_source_returns_what_it_holds() {
        let r = parse_release(&NEWER.replace("recorder-rs.exe", crate::update::EXE_ASSET)).unwrap();
        assert_eq!(MockSource(Ok(r.clone())).latest(), Ok(r));
        assert_eq!(MockSource(Err(UpdateError::NoRelease)).latest(), Err(UpdateError::NoRelease));
        for f in ["same", "older", "prerelease", "draft", "missing_exe", "bad_digest", "oversize", "wrong_name", "evil_host", "malformed"] {
            let json = std::fs::read_to_string(format!("tests/fixtures/update/{f}.json")).unwrap();
            assert_eq!(MockSource(parse_release(&json)).latest(), parse_release(&json), "{f}");
        }
    }

    #[test]
    fn mock_downloader_writes_the_part_file_only() {
        let d = temp("mock-ok");
        let dest = d.join("x.new");
        let seen = Mutex::new(vec![]);
        let url = mock(b"hello", "https://objects.githubusercontent.com/x").fetch(EXE_URL, 100, &dest, &AtomicBool::new(false), &|n| seen.lock().unwrap().push(n));
        assert_eq!(url, Ok("https://objects.githubusercontent.com/x".to_string()));
        assert_eq!(std::fs::read(part_path(&dest)).unwrap(), b"hello");
        assert!(!dest.exists());
        assert_eq!(*seen.lock().unwrap(), [5]);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn mock_downloader_refuses_big_unknown_evil_and_existing() {
        let d = temp("mock-bad");
        let dest = d.join("x.new");
        let no = AtomicBool::new(false);
        let m = mock(b"hello", "https://github.com/x");
        assert_eq!(m.fetch(EXE_URL, 4, &dest, &no, &|_| {}), Err(UpdateError::TooLarge));
        // built in place: `mock` would copy half a gigabyte of zero pages
        let huge = MockDownloader::new(HashMap::from([(EXE_URL.to_string(), vec![0; MAX_EXE as usize + 1])]), "https://github.com/x");
        assert_eq!(huge.fetch(EXE_URL, u64::MAX, &dest, &no, &|_| {}), Err(UpdateError::TooLarge), "the global cap holds whatever max says");
        assert!(matches!(m.fetch("https://github.com/other", 9, &dest, &no, &|_| {}), Err(UpdateError::Network(_))));
        assert_eq!(mock(b"hello", "https://evil.example/x").fetch(EXE_URL, 9, &dest, &no, &|_| {}), Err(UpdateError::BadHost("final url".into())));
        assert!(!part_path(&dest).exists(), "nothing written on refusal");
        std::fs::write(&dest, b"keep").unwrap();
        assert_eq!(m.fetch(EXE_URL, 9, &dest, &no, &|_| {}), Err(UpdateError::Install("destination exists".into())));
        assert_eq!(std::fs::read(&dest).unwrap(), b"keep");
        assert!(!part_path(&dest).exists());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn mock_downloader_reports_progress_and_honours_cancel() {
        let d = temp("mock-slow");
        let dest = d.join("x.new");
        let mut m = mock(&[7; 100], "https://github.com/x");
        m.chunks = 4;
        let seen = Mutex::new(vec![]);
        m.fetch(EXE_URL, 1000, &dest, &AtomicBool::new(false), &|n| seen.lock().unwrap().push(n)).unwrap();
        assert_eq!(*seen.lock().unwrap(), [25, 50, 75, 100]);
        let _ = std::fs::remove_file(part_path(&dest));
        let cancel = AtomicBool::new(false);
        let calls = AtomicU64::new(0);
        let r = m.fetch(EXE_URL, 1000, &dest, &cancel, &|_| {
            if calls.fetch_add(1, Ordering::SeqCst) == 1 {
                cancel.store(true, Ordering::SeqCst);
            }
        });
        assert_eq!(r, Err(UpdateError::Cancelled));
        assert_eq!(calls.load(Ordering::SeqCst), 2, "stops at the next chunk");
        assert!(!part_path(&dest).exists(), "own part file deleted");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn curl_downloader_rejects_before_spawning() {
        let d = temp("pre");
        let dl = CurlDownloader::with_program(d.join("no-such-curl.exe"));
        let no = AtomicBool::new(false);
        for bad in ["http://github.com/x", "https://evil.example/x", "-o", "https://github.com@evil.example/x"] {
            assert_eq!(dl.fetch(bad, 9, &d.join("x"), &no, &|_| {}), Err(UpdateError::BadHost("download url".into())), "{bad}");
        }
        std::fs::write(d.join("x"), b"keep").unwrap();
        assert_eq!(dl.fetch(EXE_URL, 9, &d.join("x"), &no, &|_| {}), Err(UpdateError::Install("destination exists".into())));
        assert_eq!(dl.fetch(EXE_URL, 9, &d.join("y"), &no, &|_| {}), Err(UpdateError::Network(CURL_MISSING.into())));
        assert!(!d.join("y.part").exists());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn github_source_rejects_a_bad_repo_and_a_missing_curl() {
        let d = temp("gh");
        let mut g = GithubSource::new("o/r?x".into(), d.join("t"));
        g.program = d.join("no-such-curl.exe");
        assert_eq!(g.latest(), Err(UpdateError::Malformed("repo".into())));
        g.repo = "o/r".into();
        assert_eq!(g.latest(), Err(UpdateError::Network(CURL_MISSING.into())));
        let _ = std::fs::remove_dir_all(d);
    }


    #[test]
    fn location_is_parsed_per_block_and_conflicts_are_blanked() {
        let h = |d: &str| parse_last_head(d).unwrap().location;
        assert_eq!(h("HTTP/2 302\r\nLocation: https://github.com/a?b=c:d\r\n\r\n"), Some("https://github.com/a?b=c:d".into()));
        assert_eq!(h("HTTP/2 302\r\nlocation: /a\r\nLOCATION: /a\r\n\r\n"), Some("/a".into()));
        assert_eq!(h("HTTP/2 302\r\nlocation: /a\r\nlocation: /b\r\n\r\n"), Some(String::new()), "two different targets are refused");
        assert_eq!(h("HTTP/2 302\r\nlocation: /a\r\n\r\nHTTP/2 200\r\n\r\n"), None, "a location of an earlier block does not leak");
        assert_eq!(h("HTTP/2 302\r\n location: /a\r\n\r\n"), None, "folded line");
    }

    #[test]
    fn resolve_location_accepts_only_absolute_https_results() {
        let base = "https://github.com/o/r/releases/download/v1/recorder-rs.exe?x=1";
        let r = |l: &str| resolve_location(base, l);
        assert_eq!(r("https://objects.githubusercontent.com/x"), Some("https://objects.githubusercontent.com/x".into()));
        assert_eq!(r("HTTPS://github.com/x"), Some("HTTPS://github.com/x".into()));
        assert_eq!(r("//release-assets.githubusercontent.com/x"), Some("https://release-assets.githubusercontent.com/x".into()));
        assert_eq!(r("/o/r/x"), Some("https://github.com/o/r/x".into()));
        assert_eq!(r("other.exe"), Some("https://github.com/o/r/releases/download/v1/other.exe".into()));
        assert_eq!(resolve_location("https://github.com", "x"), Some("https://github.com/x".into()));
        assert_eq!(resolve_location("https://github.com?q", "/x"), Some("https://github.com/x".into()));
        for bad in ["", "http://github.com/x", "ftp://github.com/x", "javascript:x", "?q=1", "#f", "https://a b/x", "/a\\b", "\\\\evil.example\\x", "/a\nb", "/a\rb", "/a\tb", "\u{e9}", "/\u{e9}"] {
            assert_eq!(r(bad), None, "{bad:?}");
        }
        assert!(!host_allowed(&r("https://github.com@evil.example/x").unwrap(), DOWNLOAD_HOSTS), "userinfo survives resolve but not the allow-list");
        assert!(!host_allowed(&r("//evil.example/x").unwrap(), DOWNLOAD_HOSTS));
    }

    #[cfg(windows)]
    #[test]
    fn curl_failures_map_to_fixed_messages_and_keep_the_detail_apart() {
        use std::os::windows::process::ExitStatusExt;
        let f = |code: u32| curl_failed(ExitStatus::from_raw(code), "curl: (x) secret https://github.com/o/r?token=abc\n");
        for (code, msg) in [(6, "cannot resolve host"), (7, "cannot connect"), (28, "timed out"), (35, "TLS error"), (60, "TLS error"), (22, "network error"), (1, "network error")] {
            let (e, d) = f(code);
            assert_eq!(e, UpdateError::Network(msg.into()), "{code}");
            assert!(d.starts_with(&format!("curl exit {code}: ")) && d.contains("token=abc"), "{d}");
        }
        assert_eq!(f(63).0, UpdateError::TooLarge);
    }
    #[test]
    fn the_missing_curl_text_names_the_platform_program() {
        assert_eq!(CURL_MISSING, if cfg!(windows) { "curl.exe not found" } else { "curl not found" });
    }

    #[cfg(windows)]
    #[test]
    fn default_curl_is_the_system32_copy() {
        let p = default_curl();
        assert!(p.ends_with(r"System32\curl.exe"), "{p:?}");
    }

    #[test]
    fn default_curl_is_an_absolute_path_never_a_path_lookup() {
        assert!(default_curl().is_absolute(), "{:?}", default_curl());
    }
}
