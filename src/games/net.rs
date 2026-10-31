//! Hardened fetch of Steam metadata and images with the system `curl.exe` (no HTTP stack in this binary).
//! Pattern shared with the updater: absolute System32 path, `-q` (no .curlrc), https only, redirects followed here
//! by hand and only to allow-listed hosts, size caps, timeouts, proxy and CA environment removed, no credentials.
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const API_HOSTS: &[&str] = &["api.steampowered.com", "store.steampowered.com"];
pub const IMAGE_HOSTS: &[&str] = &["shared.akamai.steamstatic.com", "cdn.akamai.steamstatic.com", "shared.cloudflare.steamstatic.com", "cdn.cloudflare.steamstatic.com"];
pub const MAX_JSON: u64 = 1_048_576;
pub use super::art::MAX_IMAGE;
pub const MAX_HOPS: usize = 3;
const MAX_HEADERS: u64 = 64 * 1024;
const POLL: Duration = Duration::from_millis(50);
const REDIRECTS: [u16; 5] = [301, 302, 303, 307, 308];
/// Variables that could route curl through a proxy or a foreign trust store or config.
pub(crate) const SCRUBBED_ENV: &[&str] = &[
    "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY", "http_proxy", "https_proxy", "all_proxy", "no_proxy", "CURL_CA_BUNDLE", "SSL_CERT_FILE", "SSL_CERT_DIR", "CURL_HOME",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetError {
    Offline,
    RateLimited,
    Http(u16),
    TooBig,
    BadHost,
    Cancelled,
    Other(String),
}

pub trait Fetch: Sync {
    /// GET `url` (https, host in `hosts`) into `dest`, at most `max` bytes. `dest` exists only on success.
    fn get(&self, url: &str, hosts: &[&str], max: u64, dest: &Path, cancel: &AtomicBool) -> Result<(), NetError>;
}

fn os<const N: usize>(a: [&str; N]) -> Vec<OsString> {
    a.into_iter().map(OsString::from).collect()
}

/// One hop. Redirects are never followed by curl (`--max-redirs 0`, no `-L`): `CurlFetch` validates each one.
pub fn curl_args(url: &str, max: u64, hdr: &Path, body: &Path) -> Vec<OsString> {
    let mut a = os(["-q", "-sS", "--proto", "=https", "--proto-redir", "=https", "--max-redirs", "0", "--tlsv1.2", "--connect-timeout", "15", "--max-time", "30", "--max-filesize"]);
    a.push(max.to_string().into());
    a.extend(["-D".into(), hdr.into(), "-o".into(), body.into(), "-H".into(), format!("User-Agent: recorder-rs/{}", env!("CARGO_PKG_VERSION")).into(), url.into()]);
    a
}

/// `https://` (lowercase) + exact lowercase listed host, no userinfo, port absent or 443.
pub fn host_allowed(url: &str, hosts: &[&str]) -> bool {
    if !url.bytes().all(|b| b.is_ascii_graphic()) || url.contains('\\') {
        return false;
    }
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let auth = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    if auth.contains('@') {
        return false;
    }
    let (host, port) = match auth.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (auth, None),
    };
    port.is_none_or(|p| p == "443") && hosts.contains(&host)
}

/// `Ok(None)`: not a redirect. `Ok(Some(url))`: follow it. A target outside `hosts` is `BadHost`.
pub fn next_hop(status: u16, location: Option<&str>, base: &str, hosts: &[&str]) -> Result<Option<String>, NetError> {
    if !REDIRECTS.contains(&status) {
        return Ok(None);
    }
    let loc = location.ok_or_else(|| NetError::Other("redirect without location".into()))?;
    let next = if loc.starts_with('/') && !loc.starts_with("//") {
        let rest = base.get(8..).unwrap_or("");
        format!("{}{loc}", &base[..8 + rest.find(['/', '?', '#']).unwrap_or(rest.len())])
    } else {
        loc.to_string()
    };
    if host_allowed(&next, hosts) { Ok(Some(next)) } else { Err(NetError::BadHost) }
}

pub fn classify_exit(code: i32) -> NetError {
    match code {
        6 | 7 | 28 => NetError::Offline,
        63 => NetError::TooBig,
        c => NetError::Other(format!("curl exit {c}")),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Head {
    pub status: u16,
    pub location: Option<String>,
    pub remaining: Option<u64>,
}

/// Last final (>= 200) response block of a `-D` dump; header names case-insensitive; a repeated `location` or
/// `x-ratelimit-remaining` keeps the strictest value (two different locations become "" and are refused later).
pub fn parse_head(dump: &str) -> Option<Head> {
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
        let mut h = Head { status, location: None, remaining: None };
        for l in lines.filter(|l| l.len() <= 8192) {
            let Some((name, value)) = l.split_once(':') else { continue };
            let value = value.trim();
            match name.to_ascii_lowercase().as_str() {
                "location" => h.location = Some(match &h.location { Some(old) if old != value => String::new(), _ => value.to_string() }),
                "x-ratelimit-remaining" => {
                    if let Ok(v) = value.parse::<u64>() {
                        h.remaining = Some(h.remaining.map_or(v, |c| c.min(v)));
                    }
                }
                _ => {}
            }
        }
        last = Some(h);
    }
    last
}

pub struct CurlFetch {
    pub program: PathBuf,
}

impl Default for CurlFetch {
    fn default() -> Self {
        let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        CurlFetch { program: root.join("System32").join("curl.exe") }
    }
}

fn sibling(dest: &Path, ext: &str) -> PathBuf {
    let mut p = dest.as_os_str().to_owned();
    p.push(ext);
    p.into()
}

impl CurlFetch {
    /// One curl process: Ok(exit code) or Cancelled / TooBig (body grew past `max`: `--max-filesize` cannot see a
    /// chunked body) / Other. The child is killed and reaped on every abort.
    fn run(&self, args: &[OsString], body: &Path, max: u64, cancel: &AtomicBool) -> Result<i32, NetError> {
        let mut c = crate::editor::cmd::export_command(&self.program.to_string_lossy());
        for k in SCRUBBED_ENV {
            c.env_remove(k);
        }
        let mut child = c.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map_err(|e| {
            NetError::Other(if e.kind() == std::io::ErrorKind::NotFound { "curl.exe not found".into() } else { "cannot start curl.exe".into() })
        })?;
        crate::engine::ffmpeg::assign_to_kill_on_close_job(&child);
        let start = Instant::now();
        loop {
            let abort = if cancel.load(Ordering::SeqCst) {
                Some(NetError::Cancelled)
            } else if std::fs::metadata(body).is_ok_and(|m| m.len() > max) {
                Some(NetError::TooBig)
            } else if start.elapsed() > Duration::from_secs(40) {
                Some(NetError::Offline)
            } else {
                None
            };
            if let Some(e) = abort {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
            match child.try_wait() {
                Ok(Some(st)) => return Ok(st.code().unwrap_or(-1)),
                Ok(None) => std::thread::sleep(POLL),
                Err(_) => return Err(NetError::Other("waiting for curl.exe failed".into())),
            }
        }
    }

    fn hops(&self, url: &str, hosts: &[&str], max: u64, hdr: &Path, part: &Path, cancel: &AtomicBool) -> Result<(), NetError> {
        let mut url = url.to_string();
        for _ in 0..=MAX_HOPS {
            if !host_allowed(&url, hosts) {
                return Err(NetError::BadHost);
            }
            let _ = std::fs::remove_file(hdr);
            let _ = std::fs::remove_file(part);
            let code = self.run(&curl_args(&url, max, hdr, part), part, max, cancel)?;
            if code != 0 {
                return Err(classify_exit(code));
            }
            let mut dump = String::new();
            std::fs::File::open(hdr).and_then(|f| f.take(MAX_HEADERS).read_to_string(&mut dump)).map_err(|_| NetError::Other("no headers".into()))?;
            let head = parse_head(&dump).ok_or_else(|| NetError::Other("bad headers".into()))?;
            match head.status {
                429 => return Err(NetError::RateLimited),
                403 if head.remaining == Some(0) => return Err(NetError::RateLimited),
                _ => {}
            }
            if let Some(next) = next_hop(head.status, head.location.as_deref(), &url, hosts)? {
                url = next;
                continue;
            }
            if head.status != 200 {
                return Err(NetError::Http(head.status));
            }
            return match std::fs::metadata(part) {
                Ok(m) if m.len() > max => Err(NetError::TooBig),
                Ok(_) => Ok(()),
                Err(_) => Err(NetError::Other("no body".into())),
            };
        }
        Err(NetError::Other("too many redirects".into()))
    }
}

impl Fetch for CurlFetch {
    fn get(&self, url: &str, hosts: &[&str], max: u64, dest: &Path, cancel: &AtomicBool) -> Result<(), NetError> {
        let (hdr, part) = (sibling(dest, ".hdr"), sibling(dest, ".part"));
        let r = self.hops(url, hosts, max, &hdr, &part, cancel).and_then(|()| std::fs::rename(&part, dest).map_err(|_| NetError::Other("cannot store download".into())));
        let _ = std::fs::remove_file(&hdr);
        if r.is_err() {
            // the killed child may still hold the file for a moment
            for _ in 0..5 {
                if std::fs::remove_file(&part).is_ok() || !part.exists() {
                    break;
                }
                std::thread::sleep(POLL);
            }
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curl_args_pin() {
        let a: Vec<String> = curl_args("https://api.steampowered.com/x", 1_048_576, Path::new("h"), Path::new("b")).iter().map(|s| s.to_string_lossy().into_owned()).collect();
        let want = format!(
            "-q -sS --proto =https --proto-redir =https --max-redirs 0 --tlsv1.2 --connect-timeout 15 --max-time 30 --max-filesize 1048576 -D h -o b -H User-Agent: recorder-rs/{} https://api.steampowered.com/x",
            env!("CARGO_PKG_VERSION")
        );
        // the User-Agent value holds a space: one argument, so compare joined
        assert_eq!(a.join(" "), want);
        assert_eq!(a.last().unwrap(), "https://api.steampowered.com/x");
        assert!(!a.iter().any(|x| x == "-L" || x == "-k" || x == "--insecure" || x == "--location"));
    }

    #[test]
    fn host_allowed_table() {
        let h = IMAGE_HOSTS;
        for (u, ok) in [
            ("https://shared.akamai.steamstatic.com/a.jpg", true),
            ("https://shared.akamai.steamstatic.com", true),
            ("https://shared.akamai.steamstatic.com:443/a", true),
            ("http://shared.akamai.steamstatic.com/a", false),
            ("https://evil.com/a", false),
            ("https://shared.akamai.steamstatic.com.evil.com/a", false),
            ("https://evil.com/shared.akamai.steamstatic.com", false),
            ("https://evilshared.akamai.steamstatic.com/a", false),
            ("https://x.shared.akamai.steamstatic.com/a", false),
            ("https://u@shared.akamai.steamstatic.com/a", false),
            ("https://shared.akamai.steamstatic.com:8443/a", false),
            ("https://shared.akamai.steamstatic.com:/a", false),
            ("HTTPS://shared.akamai.steamstatic.com/a", false),
            ("https://SHARED.akamai.steamstatic.com/a", false),
            ("https://shared.akamai.steamstatic.com\\@evil.com/", false),
            ("https://shared.akamai.steamstatic.com/a b", false),
            ("", false),
        ] {
            assert_eq!(host_allowed(u, h), ok, "{u}");
        }
        assert!(!host_allowed("https://shared.akamai.steamstatic.com/a", API_HOSTS), "image host is not an API host");
    }

    #[test]
    fn redirect_to_unlisted_host_is_refused() {
        let base = "https://shared.akamai.steamstatic.com/a";
        assert_eq!(next_hop(302, Some("https://evil.com/x"), base, IMAGE_HOSTS), Err(NetError::BadHost));
        assert_eq!(next_hop(302, Some("//evil.com/x"), base, IMAGE_HOSTS), Err(NetError::BadHost));
        assert_eq!(next_hop(302, Some("http://shared.akamai.steamstatic.com/x"), base, IMAGE_HOSTS), Err(NetError::BadHost));
        assert_eq!(next_hop(302, Some("x/y"), base, IMAGE_HOSTS), Err(NetError::BadHost));
        assert!(matches!(next_hop(302, None, base, IMAGE_HOSTS), Err(NetError::Other(_))));
        assert_eq!(next_hop(200, Some("https://evil.com/x"), base, IMAGE_HOSTS), Ok(None));
        assert_eq!(next_hop(404, None, base, IMAGE_HOSTS), Ok(None));
    }

    #[test]
    fn relative_redirect_resolves_on_same_host() {
        let base = "https://shared.akamai.steamstatic.com/a/b?q=1";
        assert_eq!(next_hop(301, Some("/c/d.jpg"), base, IMAGE_HOSTS), Ok(Some("https://shared.akamai.steamstatic.com/c/d.jpg".into())));
        assert_eq!(
            next_hop(302, Some("https://shared.cloudflare.steamstatic.com/z"), base, IMAGE_HOSTS),
            Ok(Some("https://shared.cloudflare.steamstatic.com/z".into()))
        );
    }

    #[test]
    fn classify_exit_table() {
        for c in [6, 7, 28] {
            assert_eq!(classify_exit(c), NetError::Offline);
        }
        assert_eq!(classify_exit(63), NetError::TooBig);
        assert!(matches!(classify_exit(35), NetError::Other(_)));
    }

    #[test]
    fn parse_head_fixtures() {
        let f = |s: &str| parse_head(s).unwrap();
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/games/http/");
        let read = |n: &str| std::fs::read_to_string(format!("{dir}{n}")).unwrap();
        assert_eq!(f(&read("h200.txt")).status, 200);
        assert_eq!(f(&read("h404.txt")).status, 404);
        assert_eq!(f(&read("h429.txt")).status, 429);
        let h = f(&read("h302_to_evil.txt"));
        assert_eq!((h.status, h.location.as_deref()), (302, Some("https://evil.com/x")));
        assert!(f(&read("h302_akamai_to_cloudflare.txt")).location.unwrap().contains("cloudflare"));
        let h = f("HTTP/1.1 100 Continue\r\n\r\nHTTP/2 403\r\nX-RateLimit-Remaining: 0\r\nx-ratelimit-remaining: 5\r\n\r\n");
        assert_eq!((h.status, h.remaining), (403, Some(0)));
        assert_eq!(f("HTTP/2 302\nLocation: /a\nlocation: /b\n\n").location.as_deref(), Some(""));
        assert!(parse_head("garbage").is_none());
    }
}
