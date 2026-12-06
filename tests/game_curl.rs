//! `CurlFetch` against a fake curl. This test exe is its own fake `curl.exe`: re-run with `RS_FAKE_CURL=<dir>`
//! it records its argv, priority class and proxy variables, then answers from scripted files in `<dir>`
//! (`hdr-<n>` or `hdr-default`, `body-<n>`, `exit-<n>`) and optionally sleeps. No network is touched.
use recorder::games::net::{curl_args, CurlFetch, Fetch, NetError, IMAGE_HOSTS};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> *mut std::ffi::c_void;
    fn GetPriorityClass(process: *mut std::ffi::c_void) -> u32;
}

/// The Windows priority class; on Unix the nice value (recorded for the record, asserted only on Windows).
fn priority_class() -> u32 {
    #[cfg(windows)]
    return unsafe { GetPriorityClass(GetCurrentProcess()) };
    #[cfg(not(windows))]
    return unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) } as u32;
}

const FIX: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/games/http/");
const URL: &str = "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/620/library_600x900_2x.jpg";

fn fake_curl(dir: &Path) {
    let n = (0..).find(|i| !dir.join(format!("argv-{i}")).exists()).unwrap();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    std::fs::write(dir.join(format!("argv-{n}")), argv.join("\n")).unwrap();
    let class = priority_class();
    let proxy = ["HTTPS_PROXY", "https_proxy", "ALL_PROXY"].iter().any(|k| std::env::var_os(k).is_some());
    std::fs::write(dir.join(format!("env-{n}")), format!("{class:#x}\n{proxy}")).unwrap();
    if dir.join("sleep").exists() {
        std::thread::sleep(Duration::from_secs(10));
    }
    let arg = |flag: &str| argv.iter().position(|a| a == flag).map(|i| PathBuf::from(&argv[i + 1])).unwrap();
    let hdr = if dir.join(format!("hdr-{n}")).exists() { format!("hdr-{n}") } else { "hdr-default".to_string() };
    std::fs::copy(dir.join(hdr), arg("-D")).unwrap();
    if dir.join(format!("body-{n}")).exists() {
        std::fs::copy(dir.join(format!("body-{n}")), arg("-o")).unwrap();
    }
    let code = std::fs::read_to_string(dir.join(format!("exit-{n}"))).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    std::process::exit(code);
}

struct Scenario {
    dir: PathBuf,
}

impl Scenario {
    fn new(name: &str) -> Scenario {
        let dir = std::env::temp_dir().join(format!("rs-game-curl-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("RS_FAKE_CURL", &dir);
        Scenario { dir }
    }
    fn put(&self, name: &str, bytes: impl AsRef<[u8]>) -> &Self {
        std::fs::write(self.dir.join(name), bytes).unwrap();
        self
    }
    fn hdr(&self, name: &str, fixture: &str) -> &Self {
        self.put(name, std::fs::read(format!("{FIX}{fixture}")).unwrap())
    }
    fn requests(&self) -> usize {
        std::fs::read_dir(&self.dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("argv-")).count()
    }
    fn argv(&self, n: usize) -> Vec<String> {
        std::fs::read_to_string(self.dir.join(format!("argv-{n}"))).unwrap().lines().map(String::from).collect()
    }
    fn out(&self) -> PathBuf {
        self.dir.join("out.jpg")
    }
    fn get(&self, cancel: &AtomicBool) -> Result<(), NetError> {
        CurlFetch { program: std::env::current_exe().unwrap() }.get(URL, IMAGE_HOSTS, 1000, &self.out(), cancel)
    }
    fn nothing_left_but_out(&self) {
        for ext in [".part", ".hdr"] {
            assert!(!self.dir.join(format!("out.jpg{ext}")).exists(), "{ext} left behind");
        }
    }
}

impl Drop for Scenario {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn no() -> AtomicBool {
    AtomicBool::new(false)
}

fn curl_child_gets_pinned_argv_and_runs_below_normal() {
    let s = Scenario::new("argv");
    s.hdr("hdr-default", "h200.txt").put("body-0", "abcd");
    std::env::set_var("HTTPS_PROXY", "http://127.0.0.1:9");
    let r = s.get(&no());
    std::env::remove_var("HTTPS_PROXY");
    assert_eq!(r, Ok(()));
    assert_eq!(std::fs::read(s.out()).unwrap(), b"abcd");
    let want: Vec<String> = curl_args(URL, 1000, &s.dir.join("out.jpg.hdr"), &s.dir.join("out.jpg.part")).iter().map(|a| a.to_string_lossy().into_owned()).collect();
    assert_eq!(s.argv(0), want);
    let env = std::fs::read_to_string(s.dir.join("env-0")).unwrap();
    #[cfg(windows)]
    assert_eq!(env.lines().next(), Some("0x4000"), "below normal priority");
    assert_eq!(env.lines().nth(1), Some("false"), "proxy variables are not passed on");
    s.nothing_left_but_out();
}

fn manual_redirect_akamai_to_cloudflare_is_followed() {
    let s = Scenario::new("redir");
    s.hdr("hdr-0", "h302_akamai_to_cloudflare.txt").hdr("hdr-1", "h200.txt").put("body-1", "img");
    assert_eq!(s.get(&no()), Ok(()));
    assert_eq!(s.requests(), 2);
    assert!(s.argv(1).last().unwrap().starts_with("https://shared.cloudflare.steamstatic.com/"));
    assert_eq!(std::fs::read(s.out()).unwrap(), b"img");
    s.nothing_left_but_out();
}

fn redirect_to_evil_is_not_followed_and_no_second_request() {
    let s = Scenario::new("evil");
    s.hdr("hdr-default", "h302_to_evil.txt");
    assert_eq!(s.get(&no()), Err(NetError::BadHost));
    assert_eq!(s.requests(), 1);
    assert!(!s.out().exists());
    s.nothing_left_but_out();
}

fn four_hops_are_refused() {
    let s = Scenario::new("hops");
    s.hdr("hdr-default", "h302_akamai_to_cloudflare.txt");
    assert!(matches!(s.get(&no()), Err(NetError::Other(_))));
    assert_eq!(s.requests(), 4, "the original request and three redirects, never a fifth");
    assert!(!s.out().exists());
    s.nothing_left_but_out();
}

fn exit_6_is_offline() {
    let s = Scenario::new("exit6");
    s.hdr("hdr-default", "h200.txt").put("exit-0", "6");
    assert_eq!(s.get(&no()), Err(NetError::Offline));
    assert_eq!(s.requests(), 1);
    s.nothing_left_but_out();
}

fn max_filesize_exit_63_is_too_big_and_part_deleted() {
    let s = Scenario::new("exit63");
    s.hdr("hdr-default", "h200.txt").put("exit-0", "63").put("body-0", "partial");
    assert_eq!(s.get(&no()), Err(NetError::TooBig));
    assert!(!s.out().exists());
    s.nothing_left_but_out();
}

fn status_errors_are_classified() {
    let s = Scenario::new("status");
    s.hdr("hdr-default", "h404.txt").put("body-0", "x");
    assert_eq!(s.get(&no()), Err(NetError::Http(404)));
    s.nothing_left_but_out();
    let s = Scenario::new("status429");
    s.hdr("hdr-default", "h429.txt");
    assert_eq!(s.get(&no()), Err(NetError::RateLimited));
    s.nothing_left_but_out();
}

fn cancel_kills_child_quickly() {
    let s = Scenario::new("cancel");
    s.hdr("hdr-default", "h200.txt").put("sleep", "");
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let c = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        c.store(true, Ordering::SeqCst);
    });
    let t = Instant::now();
    assert_eq!(s.get(&cancel), Err(NetError::Cancelled));
    assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    s.nothing_left_but_out();
}

fn main() {
    if let Some(dir) = std::env::var_os("RS_FAKE_CURL").filter(|_| std::env::args().any(|a| a == "-q")) {
        return fake_curl(Path::new(&dir));
    }
    let tests: [(&str, fn()); 8] = [
        ("curl_child_gets_pinned_argv_and_runs_below_normal", curl_child_gets_pinned_argv_and_runs_below_normal),
        ("manual_redirect_akamai_to_cloudflare_is_followed", manual_redirect_akamai_to_cloudflare_is_followed),
        ("redirect_to_evil_is_not_followed_and_no_second_request", redirect_to_evil_is_not_followed_and_no_second_request),
        ("four_hops_are_refused", four_hops_are_refused),
        ("exit_6_is_offline", exit_6_is_offline),
        ("max_filesize_exit_63_is_too_big_and_part_deleted", max_filesize_exit_63_is_too_big_and_part_deleted),
        ("status_errors_are_classified", status_errors_are_classified),
        ("cancel_kills_child_quickly", cancel_kills_child_quickly),
    ];
    for (name, f) in tests {
        f();
        println!("test {name} ... ok");
    }
}
