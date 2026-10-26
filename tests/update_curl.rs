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
const VARS: &[&str] = &["RS_FAKE_CURL", "RS_FAKE_DIR", "RS_FAKE_URL", "RS_FAKE_HDR", "RS_FAKE_BODY", "RS_FAKE_BYTES", "RS_FAKE_CHUNKS", "RS_FAKE_DELAY_MS", "RS_FAKE_HANG", "RS_FAKE_EXIT", "RS_FAKE_STDERR"];

fn fixture(name: &str) -> String {
    format!("{}/tests/fixtures/update/{name}", env!("CARGO_MANIFEST_DIR"))
}

fn fake() {
    use std::io::Write;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetPriorityClass};
    let env = |k: &str| std::env::var(k).ok();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let after = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
    if let Some(dir) = env("RS_FAKE_DIR") {
        let dir = PathBuf::from(dir);
        let _ = std::fs::write(dir.join("argv.txt"), args.join("\n"));
        let _ = std::fs::write(dir.join("prio.txt"), unsafe { GetPriorityClass(GetCurrentProcess()) }.to_string());
    }
    if let (Some(h), Some(src)) = (after("-D"), env("RS_FAKE_HDR")) {
        std::fs::copy(src, h).unwrap();
    }
    if let Some(o) = after("-o") {
        if let Some(src) = env("RS_FAKE_BODY") {
            std::fs::copy(src, &o).unwrap();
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
    print!("{}", env("RS_FAKE_URL").unwrap_or_default());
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
        CurlDownloader { program: std::env::current_exe().unwrap() }
    }
    fn gh(&self) -> GithubSource {
        GithubSource { repo: "o/r".into(), tmp: self.dir.join("tmp"), program: std::env::current_exe().unwrap() }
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
    assert_eq!(r, Ok(GOOD_FINAL.to_string()));
    assert_eq!(std::fs::metadata(e.part()).unwrap().len(), 1000);
    assert!(!e.dest.exists(), "the final file is the installer's");
    assert_eq!(seen.lock().unwrap().last(), Some(&1000));
    let a = e.argv();
    assert_eq!(a[0], "-q");
    assert_eq!(a.last().unwrap(), EXE_URL);
    let pos = |f: &str| a.iter().position(|x| x == f).unwrap_or_else(|| panic!("{f} missing in {a:?}"));
    assert_eq!(a[pos("--proto") + 1], "=https");
    assert_eq!(a[pos("--proto-redir") + 1], "=https");
    assert_eq!(a[pos("--max-redirs") + 1], "3");
    assert_eq!(a[pos("--max-filesize") + 1], MAX_EXE.to_string());
    assert_eq!(a[pos("-o") + 1], e.part().to_string_lossy());
    assert_eq!(a[pos("-w") + 1], "%{url_effective}");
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
    assert_eq!(e.fetch(100), Err(UpdateError::Network("curl exit 22: curl: (22) The requested URL returned error: 404".into())));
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
    });
    let started = Instant::now();
    let r = e.dl().fetch(EXE_URL, MAX_EXE, &e.dest, &cancel, &|_| {});
    t.join().unwrap();
    assert_eq!(r, Err(UpdateError::Cancelled));
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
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

fn api(e: &Env, hdr: &str, body: &str, url: &str) -> Result<recorder::update::Release, UpdateError> {
    std::env::set_var("RS_FAKE_HDR", fixture(hdr));
    std::env::set_var("RS_FAKE_BODY", fixture(body));
    std::env::set_var("RS_FAKE_URL", url);
    e.gh().latest()
}

fn api_success_sends_the_pinned_argv_and_leaves_no_temp_files() {
    let e = Env::new("api-ok");
    let r = api(&e, "headers_200.txt", "newer.json", API_FINAL).unwrap();
    assert_eq!(r.version, (0, 2, 0));
    let a = e.argv();
    assert_eq!(&a[..9], ["-q", "-sS", "--proto", "=https", "--proto-redir", "=https", "--max-redirs", "3", "-L"]);
    assert_eq!(a.last().unwrap(), "https://api.github.com/repos/o/r/releases/latest");
    assert!(a.contains(&"Accept: application/vnd.github+json".to_string()) && a.contains(&"X-GitHub-Api-Version: 2022-11-28".to_string()));
    assert!(a.iter().any(|x| x.starts_with("User-Agent: recorder-rs/")));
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
    assert_eq!(api(&e, "headers_200.txt", "newer.json", API_FINAL).err(), Some(UpdateError::Network("curl exit 6: curl: (6) Could not resolve host".into())));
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
    ];
    let mut failed = 0;
    for (name, f) in tests {
        for v in VARS {
            std::env::remove_var(v);
        }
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
    for v in VARS {
        std::env::remove_var(v);
    }
    let prefix = format!("recorder-test-{}-curl-", std::process::id());
    for d in std::fs::read_dir(std::env::temp_dir()).into_iter().flatten().flatten() {
        if d.file_name().to_string_lossy().starts_with(&prefix) {
            let _ = std::fs::remove_dir_all(d.path());
        }
    }
    println!("\ntest result: {}. {} passed; {failed} failed", if failed == 0 { "ok" } else { "FAILED" }, tests.len() - failed);
    std::process::exit((failed > 0) as i32);
}
