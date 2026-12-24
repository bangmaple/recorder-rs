//! Process-spawn path of the updater (`CurlDownloader`, `GithubSource`) against a fake curl: this very test binary,
//! started with `RS_FAKE_CURL` set, acts as curl (no real curl, no network). Own runner (harness = false) because the
//! fake receives curl's flags, which the libtest argument parser would reject.
use recorder::update::source::{part_path, CurlDownloader, GithubSource};
use recorder::update::{Downloader, ReleaseSource, UpdateError, MAX_EXE};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const EXE_URL: &str = "https://github.com/o/r/releases/download/v0.2.0/recorder-rs.exe";
const GOOD_FINAL: &str = "https://release-assets.githubusercontent.com/x";
const API_FINAL: &str = "https://api.github.com/repositories/1/releases/latest";

fn fixture(name: &str) -> String {
    format!("{}/tests/fixtures/update/{name}", env!("CARGO_MANIFEST_DIR"))
}

fn fake() {
    use std::io::Write;
    #[cfg(windows)]
    use windows::Win32::System::Threading::{GetCurrentProcess, GetPriorityClass};
    let env = |k: &str| std::env::var(k).ok();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = PathBuf::from(env("RS_FAKE_DIR").unwrap());
    let n: usize = std::fs::read_to_string(dir.join("count.txt")).map_or(0, |s| s.trim().parse().unwrap()) + 1;
    std::fs::write(dir.join("count.txt"), n.to_string()).unwrap();
    let url = args.last().cloned().unwrap_or_default();
    {
        let mut u = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("urls.txt")).unwrap();
        writeln!(u, "{url}").unwrap();
    }
    std::fs::write(dir.join(format!("argv{n}.txt")), args.join("
")).unwrap();
    let after = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
    if let Some(dir) = env("RS_FAKE_DIR") {
        let dir = PathBuf::from(dir);
        let _ = std::fs::write(dir.join("argv.txt"), args.join("\n"));
        #[cfg(windows)]
        let _ = std::fs::write(dir.join("prio.txt"), unsafe { GetPriorityClass(GetCurrentProcess()) }.to_string());
        #[cfg(not(windows))]
        let _ = std::fs::write(dir.join("prio.txt"), unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) }.to_string());
    }
    if let Some(h) = after("-D") {
        match (env(&format!("RS_FAKE_H{n}")), env("RS_FAKE_HDR")) {
            (Some(text), _) => std::fs::write(h, text).unwrap(),
            (None, Some(src)) => drop(std::fs::copy(src, h).unwrap()),
            _ => std::fs::write(h, "HTTP/2 200 

").unwrap(),
        }
    }
    if let Some(ms) = env("RS_FAKE_PREDELAY_MS") {
        std::thread::sleep(Duration::from_millis(ms.parse().unwrap()));
    }
    if let Some(o) = after("-o") {
        if let Some(src) = env("RS_FAKE_BODY") {
            std::fs::copy(src, &o).unwrap();
        } else if env("RS_FAKE_ATONCE").is_some() {
            let tmp = format!("{o}.tmp");
            std::fs::write(&tmp, vec![1u8; env("RS_FAKE_BYTES").unwrap().parse().unwrap()]).unwrap();
            std::fs::rename(tmp, &o).unwrap();
        } else if let Some(b) = env(&format!("RS_FAKE_B{n}")) {
            std::fs::write(&o, vec![1u8; b.parse().unwrap()]).unwrap();
        } else {
            let n: usize = env("RS_FAKE_BYTES").map_or(0, |v| v.parse().unwrap());
            let chunks: usize = env("RS_FAKE_CHUNKS").map_or(1, |v| v.parse().unwrap());
            let delay: u64 = env("RS_FAKE_DELAY_MS").map_or(0, |v| v.parse().unwrap());
            let mut f = std::fs::File::create(&o).unwrap();
            for _ in 0..chunks {
                f.write_all(&vec![1u8; n / chunks]).unwrap();
                f.flush().unwrap();
                std::thread::sleep(Duration::from_millis(delay));
            }
        }
    }
    if env("RS_FAKE_HANG").is_some() {
        let beat = PathBuf::from(env("RS_FAKE_DIR").unwrap()).join("beat.txt");
        let mut f = std::fs::File::create(beat).unwrap();
        loop {
            f.write_all(b"x").unwrap();
            f.flush().unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    print!("{}", env(&format!("RS_FAKE_U{n}")).or_else(|| env("RS_FAKE_URL")).unwrap_or(url));
    eprint!("{}", env("RS_FAKE_STDERR").unwrap_or_default());
    std::process::exit(env("RS_FAKE_EXIT").map_or(0, |v| v.parse().unwrap()));
}

struct Env {
    dir: PathBuf,
    dest: PathBuf,
}

impl Env {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("recorder-test-{}-curl-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("RS_FAKE_CURL", "1");
        std::env::set_var("RS_FAKE_DIR", &dir);
        let dest = dir.join("x.new");
        Env { dir, dest }
    }
    fn set(self, k: &str, v: &str) -> Self {
        std::env::set_var(k, v);
        self
    }
    fn dl(&self) -> CurlDownloader {
        CurlDownloader::with_program(std::env::current_exe().unwrap())
    }
    fn gh(&self) -> GithubSource {
        {
            let mut g = GithubSource::new("o/r".into(), self.dir.join("tmp"));
            g.program = std::env::current_exe().unwrap();
            g
        }
    }
    fn fetch(&self, max: u64) -> Result<String, UpdateError> {
        self.dl().fetch(EXE_URL, max, &self.dest, &AtomicBool::new(false), &|_| {})
    }
    fn argv(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("argv.txt")).unwrap().split('\n').map(String::from).collect()
    }
    fn part(&self) -> PathBuf {
        part_path(&self.dest)
    }
    fn beat(&self) -> u64 {
        std::fs::metadata(self.dir.join("beat.txt")).map_or(0, |m| m.len())
    }
}

fn download_ok_writes_only_the_part_file_with_the_pinned_argv_and_low_priority() {
    let e = Env::new("ok").set("RS_FAKE_URL", GOOD_FINAL).set("RS_FAKE_BYTES", "1000");
    let seen = Mutex::new(vec![]);
    let r = e.dl().fetch(EXE_URL, MAX_EXE, &e.dest, &AtomicBool::new(false), &|n| seen.lock().unwrap().push(n));
    assert_eq!(r, Ok(EXE_URL.to_string()));
    assert_eq!(std::fs::metadata(e.part()).unwrap().len(), 1000);
    assert!(!e.dest.exists(), "the final file is the installer's");
    assert_eq!(seen.lock().unwrap().last(), Some(&1000));
    let a = e.argv();
    assert_eq!(a[0], "-q");
    assert_eq!(a.last().unwrap(), EXE_URL);
    let pos = |f: &str| a.iter().position(|x| x == f).unwrap_or_else(|| panic!("{f} missing in {a:?}"));
    assert_eq!(a[pos("--proto") + 1], "=https");
    assert_eq!(a[pos("--proto-redir") + 1], "=https");
    assert_eq!(a[pos("--max-redirs") + 1], "0");
    assert!(a.contains(&"--tlsv1.2".to_string()) && !a.contains(&"-L".to_string()), "{a:?}");
    assert_eq!(a[pos("--max-filesize") + 1], MAX_EXE.to_string());
    assert_eq!(a[pos("-o") + 1], e.part().to_string_lossy());
    assert_eq!(a[pos("-w") + 1], "%{url_effective}");
    // Windows lowers the fake curl to BELOW_NORMAL_PRIORITY_CLASS; the Linux spawn sets no priority yet (no assertion).
    #[cfg(windows)]
    assert_eq!(std::fs::read_to_string(e.dir.join("prio.txt")).unwrap(), "16384", "BELOW_NORMAL_PRIORITY_CLASS");
}

fn a_final_url_outside_the_allow_list_is_refused_and_cleaned() {
    for evil in ["https://evil.example/x", "http://github.com/x", "", "https://github.com.evil.example/x"] {
        let e = Env::new("evil").set("RS_FAKE_URL", evil).set("RS_FAKE_BYTES", "10");
        assert_eq!(e.fetch(MAX_EXE), Err(UpdateError::BadHost("final url".into())), "{evil:?}");
        assert!(!e.part().exists(), "the part of a refused download is deleted");
    }
}

fn an_oversize_file_is_refused_by_length_even_when_curl_says_ok() {
    let e = Env::new("big").set("RS_FAKE_URL", GOOD_FINAL).set("RS_FAKE_BYTES", "1000");
    assert_eq!(e.fetch(100), Err(UpdateError::TooLarge));
    assert!(!e.part().exists());
}

fn curl_exit_63_is_too_large() {
    let e = Env::new("e63").set("RS_FAKE_EXIT", "63").set("RS_FAKE_BYTES", "10");
    assert_eq!(e.fetch(100), Err(UpdateError::TooLarge));
    assert!(!e.part().exists());
}

fn a_runaway_download_is_killed_as_soon_as_it_passes_the_cap() {
    let e = Env::new("runaway").set("RS_FAKE_URL", GOOD_FINAL).set("RS_FAKE_BYTES", "1000").set("RS_FAKE_HANG", "1");
    let t = Instant::now();
    assert_eq!(e.fetch(100), Err(UpdateError::TooLarge));
    assert!(t.elapsed() < Duration::from_secs(5));
    assert!(!e.part().exists());
    let b = e.beat();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(e.beat(), b, "the child was killed");
}

fn a_curl_failure_is_a_network_error_with_its_stderr_and_cleans_up() {
    let e = Env::new("fail").set("RS_FAKE_EXIT", "22").set("RS_FAKE_STDERR", "curl: (22) The requested URL returned error: 404\n").set("RS_FAKE_BYTES", "5");
    assert_eq!(e.fetch(100), Err(UpdateError::Network("network error".into())));
    assert!(!e.part().exists());
}

fn an_empty_download_is_an_error() {
    let e = Env::new("empty").set("RS_FAKE_URL", GOOD_FINAL);
    assert_eq!(e.fetch(100), Err(UpdateError::Network("empty download".into())));
    assert!(!e.part().exists());
}

fn a_slow_download_reports_growing_progress() {
    let e = Env::new("slow").set("RS_FAKE_URL", GOOD_FINAL).set("RS_FAKE_BYTES", "400").set("RS_FAKE_CHUNKS", "4").set("RS_FAKE_DELAY_MS", "250");
    let seen = Mutex::new(vec![]);
    e.dl().fetch(EXE_URL, MAX_EXE, &e.dest, &AtomicBool::new(false), &|n| seen.lock().unwrap().push(n)).unwrap();
    let v = seen.lock().unwrap().clone();
    assert!(v.len() >= 3, "{v:?}");
    assert!(v.windows(2).all(|w| w[0] < w[1]), "strictly growing: {v:?}");
    assert_eq!(v.last(), Some(&400));
}

fn cancel_kills_the_child_and_deletes_the_part_file() {
    let e = Env::new("cancel").set("RS_FAKE_BYTES", "50").set("RS_FAKE_HANG", "1");
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let dir = e.dir.clone();
    let t = std::thread::spawn(move || {
        let t = Instant::now();
        while std::fs::metadata(dir.join("beat.txt")).map_or(0, |m| m.len()) == 0 && t.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(10));
        }
        flag.store(true, Ordering::SeqCst);
        Instant::now()
    });
    let r = e.dl().fetch(EXE_URL, MAX_EXE, &e.dest, &cancel, &|_| {});
    let cancelled_at = t.join().unwrap();
    assert_eq!(r, Err(UpdateError::Cancelled));
    assert!(cancelled_at.elapsed() < Duration::from_secs(2), "{:?}", cancelled_at.elapsed());
    let gone = Instant::now();
    while e.part().exists() && gone.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!e.part().exists(), "own part file deleted");
    assert!(e.beat() > 0);
    let b = e.beat();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(e.beat(), b, "the child is dead, not just abandoned");
}

fn an_existing_final_file_is_never_touched_and_curl_never_starts() {
    let e = Env::new("exists").set("RS_FAKE_URL", GOOD_FINAL).set("RS_FAKE_BYTES", "9");
    std::fs::write(&e.dest, b"keep").unwrap();
    assert_eq!(e.fetch(100), Err(UpdateError::Install("destination exists".into())));
    assert_eq!(std::fs::read(&e.dest).unwrap(), b"keep");
    assert!(!e.dir.join("argv.txt").exists(), "curl was not even started");
}

fn a_stale_part_file_is_replaced_not_appended() {
    let e = Env::new("stale").set("RS_FAKE_URL", GOOD_FINAL).set("RS_FAKE_BYTES", "10");
    std::fs::write(e.part(), vec![9u8; 500]).unwrap();
    e.fetch(100).unwrap();
    assert_eq!(std::fs::metadata(e.part()).unwrap().len(), 10);
}

/// The release fixtures name the Windows program; each system looks for its own package.
fn release_body(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("recorder-test-{}-{name}", std::process::id()));
    let text = std::fs::read_to_string(fixture(name)).unwrap();
    std::fs::write(&p, text.replace("recorder-rs.exe", recorder::update::EXE_ASSET)).unwrap();
    p
}

fn api(e: &Env, hdr: &str, body: &str, url: &str) -> Result<recorder::update::Release, UpdateError> {
    std::env::set_var("RS_FAKE_HDR", fixture(hdr));
    std::env::set_var("RS_FAKE_BODY", release_body(body));
    std::env::set_var("RS_FAKE_URL", url);
    e.gh().latest()
}

fn api_success_sends_the_pinned_argv_and_leaves_no_temp_files() {
    let e = Env::new("api-ok");
    let r = api(&e, "headers_200.txt", "newer.json", API_FINAL).unwrap();
    assert_eq!(r.version, (0, 2, 0));
    let a = e.argv();
    assert_eq!(&a[..10], ["-q", "-sS", "--proto", "=https", "--proto-redir", "=https", "--max-redirs", "0", "--tlsv1.2", "--connect-timeout"]);
    assert_eq!(a.last().unwrap(), "https://api.github.com/repos/o/r/releases/latest");
    assert!(a.contains(&"Accept: application/vnd.github+json".to_string()) && a.contains(&"X-GitHub-Api-Version: 2022-11-28".to_string()));
    assert!(a.iter().any(|x| x.starts_with("User-Agent: recorder-rs/")));
    #[cfg(windows)]
    assert_eq!(std::fs::read_to_string(e.dir.join("prio.txt")).unwrap(), "16384");
    assert_eq!(std::fs::read_dir(e.dir.join("tmp")).unwrap().count(), 0);
}

fn api_http_statuses_become_typed_errors() {
    let limited = |e: u64| Some(UpdateError::RateLimited { reset_epoch: e });
    let e = Env::new("api-status");
    assert_eq!(api(&e, "headers_403_ratelimit.txt", "rate_limit_403.json", API_FINAL).err(), limited(1761500000));
    assert_eq!(api(&e, "headers_429.txt", "rate_limit_403.json", API_FINAL).err(), limited(0));
    assert_eq!(api(&e, "headers_404.txt", "rate_limit_403.json", API_FINAL).err(), Some(UpdateError::NoRelease));
    assert_eq!(api(&e, "headers_302_then_200.txt", "newer.json", API_FINAL).unwrap().version, (0, 2, 0));
}

fn api_final_url_must_be_the_api_host() {
    let e = Env::new("api-evil");
    for evil in ["https://evil.example/x", "https://github.com/x", "http://api.github.com/x", ""] {
        assert_eq!(api(&e, "headers_200.txt", "newer.json", evil).err(), Some(UpdateError::BadHost("final url".into())), "{evil:?}");
    }
}

fn api_curl_failure_and_oversize_inputs() {
    let e = Env::new("api-bad");
    std::env::set_var("RS_FAKE_EXIT", "6");
    std::env::set_var("RS_FAKE_STDERR", "curl: (6) Could not resolve host\n");
    assert_eq!(api(&e, "headers_200.txt", "newer.json", API_FINAL).err(), Some(UpdateError::Network("cannot resolve host".into())));
    std::env::remove_var("RS_FAKE_EXIT");
    std::env::remove_var("RS_FAKE_STDERR");
    std::env::remove_var("RS_FAKE_BODY");
    std::env::set_var("RS_FAKE_HDR", fixture("headers_200.txt"));
    std::env::set_var("RS_FAKE_URL", API_FINAL);
    std::env::set_var("RS_FAKE_BYTES", ((1 << 20) + 1).to_string());
    assert_eq!(e.gh().latest().err(), Some(UpdateError::TooLarge), "body over 1 MiB");
    let big = format!("HTTP/2 200\r\nx-pad: {}\r\n\r\n", "a".repeat(70_000));
    std::env::remove_var("RS_FAKE_BYTES");
    let hdr = e.dir.join("big.hdr");
    std::fs::write(&hdr, big).unwrap();
    std::env::set_var("RS_FAKE_HDR", &hdr);
    assert_eq!(e.gh().latest().err(), Some(UpdateError::TooLarge), "header dump over 64 KiB");
}

fn redir(code: u16, loc: &str) -> String {
    format!("HTTP/2 {code} \r\nlocation: {loc}\r\n\r\n")
}
const OK: &str = "HTTP/2 200 \r\n\r\n";

/// Scripts response `n` (1-based) of the fake: header dump and body length.
fn hop(n: usize, head: &str, bytes: usize) {
    std::env::set_var(format!("RS_FAKE_H{n}"), head);
    std::env::set_var(format!("RS_FAKE_B{n}"), bytes.to_string());
}

impl Env {
    /// every URL the fake was asked for, in order: one line per spawned curl
    fn urls(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("urls.txt")).map_or(vec![], |s| s.lines().map(String::from).collect())
    }
    fn argv_of(&self, n: usize) -> Vec<String> {
        std::fs::read_to_string(self.dir.join(format!("argv{n}.txt"))).unwrap().split('\n').map(String::from).collect()
    }
    fn nothing_left(&self) {
        assert!(!self.part().exists() && !self.dir.join("x.new.hdr").exists(), "part and header files are cleaned");
    }
}

const RA: &str = "https://release-assets.githubusercontent.com/o/x.exe?sig=1";

fn download_follows_github_to_release_assets_with_plain_headers() {
    let e = Env::new("chain");
    hop(1, &redir(302, RA), 0);
    hop(2, OK, 300);
    assert_eq!(e.fetch(MAX_EXE), Ok(RA.to_string()));
    assert_eq!(e.urls(), [EXE_URL, RA]);
    assert_eq!(std::fs::metadata(e.part()).unwrap().len(), 300);
    assert!(!e.dir.join("x.new.hdr").exists());
    for n in [1, 2] {
        let a = e.argv_of(n);
        let at = |f: &str| a.iter().position(|x| x == f).map(|i| a[i + 1].clone());
        assert_eq!(at("--max-redirs").as_deref(), Some("0"), "curl never follows on its own");
        assert!(!a.contains(&"-L".to_string()), "{a:?}");
        assert!(a.iter().all(|x| !x.contains("Accept") && !x.contains("X-GitHub") && !x.to_lowercase().contains("authorization")), "no API headers on download hops: {a:?}");
        assert!(a.iter().any(|x| x.starts_with("User-Agent: recorder-rs/")));
    }
    assert_eq!(e.argv_of(2).last().unwrap(), RA);
}

fn a_redirect_to_an_evil_host_is_blocked_before_the_next_spawn() {
    let e = Env::new("evil-hop");
    hop(1, &redir(302, "https://evil.example/recorder-rs.exe"), 0);
    hop(2, OK, 500);
    assert_eq!(e.fetch(MAX_EXE), Err(UpdateError::BadHost("redirect".into())));
    assert_eq!(e.urls(), [EXE_URL], "exactly one request: evil.example was never contacted");
    e.nothing_left();
}

fn unsafe_locations_are_refused_without_a_second_request() {
    for loc in [
        "http://github.com/x",
        "//evil.example/x",
        "https://github.com@evil.example/x",
        "https://github.com.evil.example/x",
        "https://evil.example/x",
        "/a\\b",
        "https://github.com\\@evil.example/",
        "https://github.com/a\rb",
        "ftp://github.com/x",
        "?x=1",
        "https://github.com:8443/x",
        "",
    ] {
        let e = Env::new("bad-loc");
        hop(1, &redir(302, loc), 0);
        hop(2, OK, 5);
        assert_eq!(e.fetch(MAX_EXE), Err(UpdateError::BadHost("redirect".into())), "{loc:?}");
        assert_eq!(e.urls().len(), 1, "{loc:?}");
        e.nothing_left();
    }
}

fn relative_locations_resolve_against_the_current_url() {
    let e = Env::new("rel");
    hop(1, &redir(302, "/o/r/other.exe"), 0);
    hop(2, &redir(302, "sibling.exe"), 0);
    hop(3, OK, 7);
    assert_eq!(e.fetch(MAX_EXE), Ok("https://github.com/o/r/sibling.exe".to_string()));
    assert_eq!(e.urls(), [EXE_URL, "https://github.com/o/r/other.exe", "https://github.com/o/r/sibling.exe"]);
}

fn a_redirect_without_a_location_is_malformed() {
    let e = Env::new("noloc");
    hop(1, "HTTP/2 302 \r\nserver: github.com\r\n\r\n", 0);
    assert_eq!(e.fetch(MAX_EXE), Err(UpdateError::Malformed("redirect".into())));
    assert_eq!(e.urls().len(), 1);
    e.nothing_left();
    let e = Env::new("twoloc");
    hop(1, "HTTP/2 302 \r\nlocation: /a\r\nlocation: /b\r\n\r\n", 0);
    assert_eq!(e.fetch(MAX_EXE), Err(UpdateError::BadHost("redirect".into())), "two different targets");
    assert_eq!(e.urls().len(), 1);
}

fn all_five_redirect_statuses_are_followed() {
    for code in [301, 302, 303, 307, 308] {
        let e = Env::new("codes");
        hop(1, &redir(code, RA), 0);
        hop(2, OK, 11);
        assert_eq!(e.fetch(MAX_EXE), Ok(RA.to_string()), "{code}");
        assert_eq!(e.urls().len(), 2, "{code}");
    }
}

fn three_redirects_are_fine_a_fourth_is_not() {
    let e = Env::new("hops3");
    for (n, p) in ["a1", "a2", "a3"].iter().enumerate() {
        hop(n + 1, &redir(302, &format!("https://github.com/{p}")), 0);
    }
    hop(4, OK, 9);
    assert_eq!(e.fetch(MAX_EXE), Ok("https://github.com/a3".to_string()));
    assert_eq!(e.urls().len(), 4);
    let e = Env::new("hops5");
    for n in 1..=5 {
        hop(n, &redir(302, &format!("https://github.com/a{n}")), 0);
    }
    assert_eq!(e.fetch(MAX_EXE), Err(UpdateError::Network("too many redirects".into())));
    assert_eq!(e.urls().len(), 4, "the fifth hop is never requested");
    e.nothing_left();
}

fn a_redirect_loop_is_detected_before_requesting_again() {
    let e = Env::new("loop1");
    hop(1, &redir(302, EXE_URL), 0);
    assert_eq!(e.fetch(MAX_EXE), Err(UpdateError::Network("redirect loop".into())));
    assert_eq!(e.urls().len(), 1);
    let e = Env::new("loop2");
    hop(1, &redir(302, "https://github.com/b"), 0);
    hop(2, &redir(302, EXE_URL), 0);
    assert_eq!(e.fetch(MAX_EXE), Err(UpdateError::Network("redirect loop".into())));
    assert_eq!(e.urls().len(), 2);
    e.nothing_left();
}

fn a_bogus_location_on_a_200_or_a_304_is_not_followed() {
    let e = Env::new("bogus200");
    hop(1, "HTTP/2 200 \r\nlocation: https://evil.example/x\r\n\r\n", 20);
    assert_eq!(e.fetch(MAX_EXE), Ok(EXE_URL.to_string()));
    assert_eq!(e.urls().len(), 1);
    let e = Env::new("n304");
    hop(1, "HTTP/2 304 \r\nlocation: https://github.com/x\r\n\r\n", 5);
    assert_eq!(e.fetch(MAX_EXE), Err(UpdateError::Network("HTTP 304".into())));
    assert_eq!(e.urls().len(), 1);
    e.nothing_left();
}

fn an_unexpected_effective_url_on_a_later_hop_is_refused() {
    let e = Env::new("eff2");
    hop(1, &redir(302, RA), 0);
    hop(2, OK, 30);
    std::env::set_var("RS_FAKE_U2", "https://evil.example/x");
    assert_eq!(e.fetch(MAX_EXE), Err(UpdateError::BadHost("final url".into())));
    e.nothing_left();
}

fn the_api_call_follows_only_api_host_redirects_with_api_headers() {
    let e = Env::new("api-redir");
    std::env::set_var("RS_FAKE_BODY", release_body("newer.json"));
    hop(1, &redir(301, "/repositories/1/releases/latest"), 0);
    hop(2, "HTTP/2 200 \r\nx-ratelimit-remaining: 50\r\n\r\n", 0);
    assert_eq!(e.gh().latest().unwrap().version, (0, 2, 0));
    assert_eq!(e.urls(), ["https://api.github.com/repos/o/r/releases/latest", "https://api.github.com/repositories/1/releases/latest"]);
    for n in [1, 2] {
        let a = e.argv_of(n);
        assert!(a.contains(&"Accept: application/vnd.github+json".to_string()), "{a:?}");
        assert_eq!(a[a.iter().position(|x| x == "--max-redirs").unwrap() + 1], "0");
    }
    for evil in ["https://github.com/o/r/releases/latest", "https://evil.example/x", "http://api.github.com/x", "//evil.example/x"] {
        let e = Env::new("api-evil-hop");
        std::env::set_var("RS_FAKE_BODY", release_body("newer.json"));
        hop(1, &redir(302, evil), 0);
        assert_eq!(e.gh().latest().err(), Some(UpdateError::BadHost("redirect".into())), "{evil}");
        assert_eq!(e.urls().len(), 1, "{evil}");
    }
}

fn the_final_length_check_alone_stops_a_file_that_appears_at_once() {
    for i in 0..5 {
        let e = Env::new("atonce").set("RS_FAKE_URL", GOOD_FINAL).set("RS_FAKE_BYTES", "1000").set("RS_FAKE_ATONCE", "1").set("RS_FAKE_PREDELAY_MS", "150");
        assert_eq!(e.fetch(100), Err(UpdateError::TooLarge), "run {i}");
        assert!(!e.part().exists());
    }
}

fn the_size_cap_never_exceeds_max_exe() {
    let e = Env::new("clamp").set("RS_FAKE_URL", GOOD_FINAL).set("RS_FAKE_BYTES", "10");
    e.fetch(u64::MAX).unwrap();
    let a = e.argv();
    assert_eq!(a[a.iter().position(|x| x == "--max-filesize").unwrap() + 1], MAX_EXE.to_string());
}

fn curl_errors_are_fixed_messages_and_the_detail_stays_in_the_field() {
    for (code, msg) in [("6", "cannot resolve host"), ("7", "cannot connect"), ("28", "timed out"), ("35", "TLS error"), ("60", "TLS error"), ("56", "network error")] {
        let e = Env::new("fixed").set("RS_FAKE_EXIT", code).set("RS_FAKE_STDERR", "curl: (x) secret-detail-xyz\n");
        let dl = e.dl();
        let r = dl.fetch(EXE_URL, 100, &e.dest, &AtomicBool::new(false), &|_| {});
        assert_eq!(r, Err(UpdateError::Network(msg.into())), "{code}");
        assert!(!format!("{r:?}").contains("secret-detail"));
        let d = dl.detail.lock().unwrap().clone();
        assert!(d.contains("secret-detail-xyz") && d.starts_with(&format!("curl exit {code}:")), "{d}");
    }
}

fn clear_env() {
    for (k, _) in std::env::vars() {
        if k.starts_with("RS_FAKE_") {
            std::env::remove_var(k);
        }
    }
}

fn main() {
    if std::env::var_os("RS_FAKE_CURL").is_some() {
        fake();
        return;
    }
    let tests: &[(&str, fn())] = &[
        ("download_ok_writes_only_the_part_file_with_the_pinned_argv_and_low_priority", download_ok_writes_only_the_part_file_with_the_pinned_argv_and_low_priority),
        ("a_final_url_outside_the_allow_list_is_refused_and_cleaned", a_final_url_outside_the_allow_list_is_refused_and_cleaned),
        ("an_oversize_file_is_refused_by_length_even_when_curl_says_ok", an_oversize_file_is_refused_by_length_even_when_curl_says_ok),
        ("curl_exit_63_is_too_large", curl_exit_63_is_too_large),
        ("a_runaway_download_is_killed_as_soon_as_it_passes_the_cap", a_runaway_download_is_killed_as_soon_as_it_passes_the_cap),
        ("a_curl_failure_is_a_network_error_with_its_stderr_and_cleans_up", a_curl_failure_is_a_network_error_with_its_stderr_and_cleans_up),
        ("an_empty_download_is_an_error", an_empty_download_is_an_error),
        ("a_slow_download_reports_growing_progress", a_slow_download_reports_growing_progress),
        ("cancel_kills_the_child_and_deletes_the_part_file", cancel_kills_the_child_and_deletes_the_part_file),
        ("an_existing_final_file_is_never_touched_and_curl_never_starts", an_existing_final_file_is_never_touched_and_curl_never_starts),
        ("a_stale_part_file_is_replaced_not_appended", a_stale_part_file_is_replaced_not_appended),
        ("api_success_sends_the_pinned_argv_and_leaves_no_temp_files", api_success_sends_the_pinned_argv_and_leaves_no_temp_files),
        ("api_http_statuses_become_typed_errors", api_http_statuses_become_typed_errors),
        ("api_final_url_must_be_the_api_host", api_final_url_must_be_the_api_host),
        ("api_curl_failure_and_oversize_inputs", api_curl_failure_and_oversize_inputs),
        ("download_follows_github_to_release_assets_with_plain_headers", download_follows_github_to_release_assets_with_plain_headers),
        ("a_redirect_to_an_evil_host_is_blocked_before_the_next_spawn", a_redirect_to_an_evil_host_is_blocked_before_the_next_spawn),
        ("unsafe_locations_are_refused_without_a_second_request", unsafe_locations_are_refused_without_a_second_request),
        ("relative_locations_resolve_against_the_current_url", relative_locations_resolve_against_the_current_url),
        ("a_redirect_without_a_location_is_malformed", a_redirect_without_a_location_is_malformed),
        ("all_five_redirect_statuses_are_followed", all_five_redirect_statuses_are_followed),
        ("three_redirects_are_fine_a_fourth_is_not", three_redirects_are_fine_a_fourth_is_not),
        ("a_redirect_loop_is_detected_before_requesting_again", a_redirect_loop_is_detected_before_requesting_again),
        ("a_bogus_location_on_a_200_or_a_304_is_not_followed", a_bogus_location_on_a_200_or_a_304_is_not_followed),
        ("an_unexpected_effective_url_on_a_later_hop_is_refused", an_unexpected_effective_url_on_a_later_hop_is_refused),
        ("the_api_call_follows_only_api_host_redirects_with_api_headers", the_api_call_follows_only_api_host_redirects_with_api_headers),
        ("the_final_length_check_alone_stops_a_file_that_appears_at_once", the_final_length_check_alone_stops_a_file_that_appears_at_once),
        ("the_size_cap_never_exceeds_max_exe", the_size_cap_never_exceeds_max_exe),
        ("curl_errors_are_fixed_messages_and_the_detail_stays_in_the_field", curl_errors_are_fixed_messages_and_the_detail_stays_in_the_field),

    ];
    let mut failed = 0;
    for (name, f) in tests {
        clear_env();
        let done = Arc::new(AtomicBool::new(false));
        let d = done.clone();
        // a test that hangs (an unkilled child, a stuck wait) must fail the run, not freeze it
        std::thread::spawn(move || {
            let t = Instant::now();
            while !d.load(Ordering::SeqCst) {
                if t.elapsed() > Duration::from_secs(60) {
                    eprintln!("test {name} ... HUNG");
                    std::process::exit(2);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let r = std::panic::catch_unwind(f);
        done.store(true, Ordering::SeqCst);
        println!("test {name} ... {}", if r.is_ok() { "ok" } else { "FAILED" });
        failed += r.is_err() as usize;
    }
    clear_env();
    let prefix = format!("recorder-test-{}-curl-", std::process::id());
    for d in std::fs::read_dir(std::env::temp_dir()).into_iter().flatten().flatten() {
        if d.file_name().to_string_lossy().starts_with(&prefix) {
            let _ = std::fs::remove_dir_all(d.path());
        }
    }
    println!("\ntest result: {}. {} passed; {failed} failed", if failed == 0 { "ok" } else { "FAILED" }, tests.len() - failed);
    std::process::exit((failed > 0) as i32);
}
