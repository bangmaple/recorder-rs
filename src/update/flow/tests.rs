use super::*;
use crate::update::install::FileInstaller;
use crate::update::{EXE_ASSET, SIG_ASSET};
use crate::update::verify::{sha256_hex, MinisignVerifier};
use crate::update::{parse_release, Asset, MockDownloader, MockSource};
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;

const EXE_BYTES: &[u8] = include_bytes!("../../../tests/fixtures/update/mz.bin");
const SIG_NEW: &str = include_str!("../../../tests/fixtures/update/mz.bin.minisig");
const SIG_OLD: &str = include_str!("../../../tests/fixtures/update/mz.bin.old.minisig");
const PK: &str = "RWSX+1WodSNg+XqgeEl8+TAaszAeiFaq+TyqXBhlMO50+Mvk3nQ+jJuT";
const OTHER_PK: &str = "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
const BASE: &str = "https://github.com/o/r/releases/download/v0.2.0/";
const OBJ: &str = "https://objects.githubusercontent.com/x";
const CUR: Ver = (0, 1, 0);
const OLD: &[u8] = b"MZold";

fn env(name: &str) -> (PathBuf, PathBuf) {
    let d = std::env::temp_dir().join(format!("recorder-test-{}-flow-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let exe = d.join("recorder-rs.exe");
    std::fs::write(&exe, OLD).unwrap();
    (d, exe)
}

fn files(exe: &[u8], sig: &str, sums: &str) -> HashMap<String, Vec<u8>> {
    HashMap::from([
        (format!("{BASE}{EXE_ASSET}"), exe.to_vec()),
        (format!("{BASE}{SIG_ASSET}"), sig.as_bytes().to_vec()),
        (format!("{BASE}SHA256SUMS"), sums.as_bytes().to_vec()),
    ])
}

fn asset(name: &str, size: u64, digest: Option<String>) -> Asset {
    Asset { name: name.into(), size, url: format!("{BASE}{name}"), digest }
}

fn release_v(ver: Ver, size: u64, digest: Option<String>) -> Release {
    Release {
        tag: format!("v{}", ver_string(ver)),
        version: ver,
        notes: "## Changes".into(),
        html_url: "https://github.com/o/r/releases/tag/v0.2.0".into(),
        prerelease: false,
        draft: false,
        assets: vec![asset(EXE_ASSET, size, digest), asset(SIG_ASSET, 300, None), asset("SHA256SUMS", 100, None)],
    }
}

fn digest_of(b: &[u8]) -> String {
    format!("sha256:{}", sha256_hex(b).unwrap())
}

fn release(digest: Option<String>) -> Release {
    release_v((0, 2, 0), EXE_BYTES.len() as u64, digest)
}

fn good_release() -> Release {
    release(Some(digest_of(EXE_BYTES)))
}

fn good_dl() -> MockDownloader {
    MockDownloader::new(files(EXE_BYTES, SIG_NEW, ""), OBJ)
}

fn ver() -> MinisignVerifier {
    MinisignVerifier { pubkey: PK }
}

struct NoSleep;
impl Sleeper for NoSleep {
    fn sleep(&self, _: Duration) {}
}

#[derive(Default)]
struct Spy(AtomicUsize);
impl Installer for Spy {
    fn install(&self, _: &Path) -> Result<(), UpdateError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}
impl Spy {
    fn calls(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

struct CountSource(Result<Release, UpdateError>, AtomicUsize);
impl ReleaseSource for CountSource {
    fn latest(&self) -> Result<Release, UpdateError> {
        self.1.fetch_add(1, Ordering::SeqCst);
        self.0.clone()
    }
}
impl CountSource {
    fn new(r: Result<Release, UpdateError>) -> Self {
        Self(r, AtomicUsize::new(0))
    }
    fn calls(&self) -> usize {
        self.1.load(Ordering::SeqCst)
    }
}

struct TestClock(Mutex<i64>);
impl Clock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        use chrono::TimeZone;
        Utc.timestamp_opt(*self.0.lock().unwrap(), 0).unwrap()
    }
}
fn clock(t: i64) -> TestClock {
    TestClock(Mutex::new(t))
}

fn no_files(exe: &Path) {
    for p in [new_path(exe), part_path(exe)] {
        assert!(!p.exists(), "{} left behind", p.display());
    }
}

/// A host that may not create symlinks skips those cases; `REQUIRE_SYMLINK=1` turns the skip into a failure.
fn skip_symlink() {
    assert!(std::env::var_os("REQUIRE_SYMLINK").is_none_or(|v| v != "1"), "symlink not creatable and REQUIRE_SYMLINK=1");
    eprintln!("symlink not creatable here; case skipped");
}

fn not_busy() -> Option<&'static str> {
    None
}

fn run(h: &Handle, dl: &dyn Downloader, v: &dyn Verifier, exe: &Path) {
    h.run_check(&MockSource(Ok(good_release())), &clock(1_000), CUR, true).unwrap();
    h.run_download(dl, v, exe, CUR, &NoSleep).unwrap();
}

fn dl_err(r: &Release, dl: &dyn Downloader, v: &dyn Verifier, exe: &Path) -> UpdateError {
    download(r, dl, v, exe, CUR, &AtomicBool::new(false), &NoSleep, &|_| {}).unwrap_err()
}

fn part_path_of(dest: &Path) -> PathBuf {
    let mut p = dest.as_os_str().to_owned();
    p.push(".part");
    p.into()
}

#[cfg(windows)]
use std::os::windows::fs::symlink_file;
#[cfg(unix)]
use std::os::unix::fs::symlink as symlink_file;

#[test]
fn happy_path_end_to_end_with_real_signature() {
    let (d, exe) = env("happy");
    let h = Handle::new(true, None);
    h.run_check(&MockSource(Ok(good_release())), &clock(1_000), CUR, true).unwrap();
    let UpdateState::Available { ver, size, .. } = h.state() else { panic!("{:?}", h.state()) };
    assert_eq!((ver.as_str(), size), ("0.2.0", EXE_BYTES.len() as u64));
    h.run_download(&good_dl(), &self::ver(), &exe, CUR, &NoSleep).unwrap();
    let UpdateState::Ready { ver, sha } = h.state() else { panic!("{:?}", h.state()) };
    assert_eq!((ver.as_str(), sha.as_str()), ("0.2.0", sha256_hex(EXE_BYTES).unwrap().as_str()));
    assert_eq!(std::fs::read(new_path(&exe)).unwrap(), EXE_BYTES);
    assert!(!part_path(&exe).exists());
    #[cfg(any(windows, target_os = "linux"))]
    {
        h.run_install(&not_busy, &FileInstaller { exe: exe.clone(), magic: b"MZ" }, &exe, CUR).unwrap();
        assert_eq!(h.state(), UpdateState::RestartRequired);
        assert_eq!(std::fs::read(&exe).unwrap(), EXE_BYTES);
        let mut old = exe.as_os_str().to_owned();
        old.push(if cfg!(windows) { ".old" } else { ".recorder-update-old" });
        assert_eq!(std::fs::read(PathBuf::from(old)).unwrap(), OLD);
    }
    // macOS does not replace itself: the installer is a stub
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        h.run_install(&not_busy, &FileInstaller { exe: exe.clone(), magic: b"MZ" }, &exe, CUR).unwrap();
        assert!(matches!(h.state(), UpdateState::Error { kind: ErrKind::Install, .. }), "{:?}", h.state());
        assert_eq!(std::fs::read(&exe).unwrap(), OLD, "the running exe is untouched");
        let _ = std::fs::remove_file(new_path(&exe));
    }
    no_files(&exe);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn download_progress_is_observable_and_monotonic() {
    let (d, exe) = env("progress");
    let h = Handle::new(true, None);
    h.run_check(&MockSource(Ok(good_release())), &clock(1_000), CUR, true).unwrap();
    let mut dl = good_dl();
    dl.chunks = 4;
    let seen = Mutex::new(vec![]);
    struct Watch<'a>(&'a Handle, &'a MockDownloader, &'a Mutex<Vec<u8>>);
    impl Downloader for Watch<'_> {
        fn fetch(&self, u: &str, m: u64, d: &Path, c: &AtomicBool, p: &(dyn Fn(u64) + Sync)) -> Result<String, UpdateError> {
            self.1.fetch(u, m, d, c, &|n| {
                p(n);
                if let UpdateState::Downloading { progress, .. } = self.0.state() {
                    self.2.lock().unwrap().push(progress);
                }
            })
        }
    }
    h.run_download(&Watch(&h, &dl, &seen), &ver(), &exe, CUR, &NoSleep).unwrap();
    let seen = seen.into_inner().unwrap();
    assert!(seen.windows(2).all(|w| w[0] <= w[1]) && seen.last().copied().unwrap() > 0, "{seen:?}");
    assert_eq!(view(&UpdateState::Downloading { ver: "0.2.0".into(), progress: 50 }, "0.1.0").progress, 0.5);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn tampered_download_deleted() {
    let (d, exe) = env("tamper");
    let mut bad = EXE_BYTES.to_vec();
    *bad.last_mut().unwrap() ^= 1;
    // size and digest match the tampered bytes, so only the signature can catch it
    let r = release_v((0, 2, 0), bad.len() as u64, Some(digest_of(&bad)));
    let dl = MockDownloader::new(files(&bad, SIG_NEW, ""), OBJ);
    assert_eq!(dl_err(&r, &dl, &ver(), &exe), UpdateError::BadSignature);
    no_files(&exe);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn wrong_key_rejected() {
    let (d, exe) = env("wrongkey");
    let v = MinisignVerifier { pubkey: OTHER_PK };
    assert_eq!(dl_err(&good_release(), &good_dl(), &v, &exe), UpdateError::BadSignature);
    no_files(&exe);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn rollback_signature_for_older_version_rejected() {
    let (d, exe) = env("rollback");
    let dl = MockDownloader::new(files(EXE_BYTES, SIG_OLD, ""), OBJ);
    assert_eq!(dl_err(&good_release(), &dl, &ver(), &exe), UpdateError::BadSignature);
    no_files(&exe);
    // a genuine 0.2.0 signature replayed under a newer tag
    let r = release_v((0, 3, 0), EXE_BYTES.len() as u64, Some(digest_of(EXE_BYTES)));
    assert_eq!(dl_err(&r, &good_dl(), &ver(), &exe), UpdateError::BadSignature);
    no_files(&exe);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn older_and_equal_versions_are_not_offered_or_downloaded() {
    for (name, json) in [
        ("same", include_str!("../../../tests/fixtures/update/same.json").replace("recorder-rs.exe", EXE_ASSET)),
        ("older", include_str!("../../../tests/fixtures/update/older.json").replace("recorder-rs.exe", EXE_ASSET)),
    ] {
        let src = MockSource(Ok(parse_release(&json).unwrap()));
        assert_eq!(check(&src, CUR), Ok(None), "{name}");
        let h = Handle::new(true, None);
        h.run_check(&src, &clock(1), CUR, true).unwrap();
        assert_eq!(h.state(), UpdateState::UpToDate, "{name}");
    }
    let (d, exe) = env("notnewer");
    for cur in [(0, 2, 0), (0, 2, 1), (1, 0, 0)] {
        let r = download(&good_release(), &good_dl(), &ver(), &exe, cur, &AtomicBool::new(false), &NoSleep, &|_| {});
        assert_eq!(r, Err(UpdateError::NotNewer), "{cur:?}");
    }
    no_files(&exe);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn digest_mismatch_deleted() {
    let (d, exe) = env("digest");
    let r = release(Some(digest_of(b"other")));
    assert_eq!(dl_err(&r, &good_dl(), &ver(), &exe), UpdateError::BadDigest);
    no_files(&exe);
    std::fs::remove_dir_all(d).unwrap();
}

fn sums(hash: &str) -> String {
    format!("{hash}  {EXE_ASSET}\n")
}

#[test]
fn missing_digest_uses_sha256sums_and_never_skips() {
    let (d, exe) = env("sums");
    let good = sha256_hex(EXE_BYTES).unwrap();
    let dl = MockDownloader::new(files(EXE_BYTES, SIG_NEW, &sums(&good)), OBJ);
    let r = release(None);
    let ok = |dl: &MockDownloader| download(&r, dl, &ver(), &exe, CUR, &AtomicBool::new(false), &NoSleep, &|_| {});
    assert!(ok(&dl).is_ok());
    assert_eq!(std::fs::read(new_path(&exe)).unwrap(), EXE_BYTES);
    discard(&exe);
    let bad = sha256_hex(b"x").unwrap();
    let wrong = MockDownloader::new(files(EXE_BYTES, SIG_NEW, &sums(&bad)), OBJ);
    assert_eq!(dl_err(&r, &wrong, &ver(), &exe), UpdateError::BadDigest);
    let none = MockDownloader::new(files(EXE_BYTES, SIG_NEW, &format!("{good}  other.exe\n")), OBJ);
    assert_eq!(dl_err(&r, &none, &ver(), &exe), UpdateError::BadDigest);
    let star = MockDownloader::new(files(EXE_BYTES, SIG_NEW, &format!("{good} *{EXE_ASSET}\n")), OBJ);
    assert!(ok(&star).is_ok());
    discard(&exe);
    let dup = MockDownloader::new(files(EXE_BYTES, SIG_NEW, &format!("{good}  {EXE_ASSET}\n{bad}  {EXE_ASSET}\n")), OBJ);
    assert!(matches!(dl_err(&r, &dup, &ver(), &exe), UpdateError::Malformed(_)));
    let mut no_sums = release(None);
    no_sums.assets.retain(|a| a.name != "SHA256SUMS");
    assert_eq!(dl_err(&no_sums, &good_dl(), &ver(), &exe), UpdateError::NoAsset);
    no_files(&exe);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn size_guards() {
    let (d, exe) = env("size");
    let big = release_v((0, 2, 0), crate::update::MAX_EXE + 1, Some(digest_of(EXE_BYTES)));
    assert_eq!(dl_err(&big, &good_dl(), &ver(), &exe), UpdateError::TooLarge);
    let h = Handle::new(true, None);
    h.run_check(&MockSource(Ok(big)), &clock(1), CUR, true).unwrap();
    assert!(matches!(h.state(), UpdateState::Error { .. }));
    // file longer than the asset size: the downloader's cap trips
    let shorter = release_v((0, 2, 0), EXE_BYTES.len() as u64 - 1, Some(digest_of(EXE_BYTES)));
    assert_eq!(dl_err(&shorter, &good_dl(), &ver(), &exe), UpdateError::TooLarge);
    // file shorter than the asset size: the flow's own length check
    let longer = release_v((0, 2, 0), EXE_BYTES.len() as u64 + 1, Some(digest_of(EXE_BYTES)));
    assert_eq!(dl_err(&longer, &good_dl(), &ver(), &exe), UpdateError::BadSize);
    no_files(&exe);
    std::fs::remove_dir_all(d).unwrap();
}

/// Writes whatever it is told and reports an arbitrary final URL: the flow must not lean on a downloader's own check.
struct Raw(HashMap<String, Vec<u8>>, String);
impl Downloader for Raw {
    fn fetch(&self, url: &str, _: u64, dest: &Path, _: &AtomicBool, _: &(dyn Fn(u64) + Sync)) -> Result<String, UpdateError> {
        std::fs::write(part_path_of(dest), &self.0[url]).unwrap();
        Ok(self.1.clone())
    }
}

#[test]
fn evil_redirect_deleted() {
    let (d, exe) = env("evil");
    for evil in ["https://evil.example/x", "http://github.com/x", "https://github.com.evil.example/x", "https://github.com@evil.example/x"] {
        let dl = Raw(files(EXE_BYTES, SIG_NEW, ""), evil.into());
        assert!(matches!(dl_err(&good_release(), &dl, &ver(), &exe), UpdateError::BadHost(_)), "{evil}");
        no_files(&exe);
    }
    // evil only on the exe hop (the signature came from a good host)
    struct Split(Raw);
    impl Downloader for Split {
        fn fetch(&self, url: &str, m: u64, d: &Path, c: &AtomicBool, p: &(dyn Fn(u64) + Sync)) -> Result<String, UpdateError> {
            let r = self.0.fetch(url, m, d, c, p)?;
            Ok(if url.ends_with(EXE_ASSET) { "https://evil.example/x".into() } else { r })
        }
    }
    let dl = Split(Raw(files(EXE_BYTES, SIG_NEW, ""), OBJ.into()));
    assert!(matches!(dl_err(&good_release(), &dl, &ver(), &exe), UpdateError::BadHost(_)));
    no_files(&exe);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn oversize_signature_or_sums_rejected_even_from_a_downloader_that_ignores_max() {
    let (d, exe) = env("bigsig");
    let big = "x".repeat(crate::update::MAX_SIG as usize + 1);
    // the cap handed to the downloader
    let capped = MockDownloader::new(files(EXE_BYTES, &big, ""), OBJ);
    assert_eq!(dl_err(&good_release(), &capped, &ver(), &exe), UpdateError::TooLarge);
    // the flow's own length check (Raw ignores `max`)
    let raw = Raw(files(EXE_BYTES, &big, ""), OBJ.into());
    assert_eq!(dl_err(&good_release(), &raw, &ver(), &exe), UpdateError::TooLarge);
    let raw = Raw(files(EXE_BYTES, SIG_NEW, &big), OBJ.into());
    assert_eq!(dl_err(&release(None), &raw, &ver(), &exe), UpdateError::TooLarge);
    no_files(&exe);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn part_that_is_a_symlink_is_not_trusted() {
    let (d, exe) = env("partlink");
    let target = d.join("target.bin");
    std::fs::write(&target, EXE_BYTES).unwrap();
    struct Link(PathBuf, HashMap<String, Vec<u8>>);
    impl Downloader for Link {
        fn fetch(&self, url: &str, _: u64, dest: &Path, _: &AtomicBool, _: &(dyn Fn(u64) + Sync)) -> Result<String, UpdateError> {
            if url.ends_with(EXE_ASSET) {
                symlink_file(&self.0, part_path_of(dest)).map_err(|_| UpdateError::Network("no symlink".into()))?;
            } else {
                std::fs::write(part_path_of(dest), &self.1[url]).unwrap();
            }
            Ok(OBJ.into())
        }
    }
    let r = dl_err(&good_release(), &Link(target.clone(), files(EXE_BYTES, SIG_NEW, "")), &ver(), &exe);
    if r == UpdateError::Network("no symlink".into()) {
        skip_symlink();
    } else {
        assert_eq!(r, UpdateError::BadSize);
        assert!(target.exists());
    }
    no_files(&exe);
    std::fs::remove_dir_all(d).unwrap();
}

#[cfg(windows)] // a sharing violation (share_mode) has no Unix equivalent
#[test]
fn cancel_raised_during_the_final_rename_still_discards_the_file() {
    use std::os::windows::fs::OpenOptionsExt;
    let (d, exe) = env("late-cancel");
    let h = Handle::new(true, None);
    h.run_check(&MockSource(Ok(good_release())), &clock(1), CUR, true).unwrap();
    struct Lock(Mutex<Option<std::fs::File>>);
    impl Downloader for Lock {
        fn fetch(&self, u: &str, m: u64, d: &Path, c: &AtomicBool, p: &(dyn Fn(u64) + Sync)) -> Result<String, UpdateError> {
            let r = good_dl().fetch(u, m, d, c, p)?;
            if u.ends_with(EXE_ASSET) {
                *self.0.lock().unwrap() = Some(std::fs::OpenOptions::new().read(true).share_mode(3).open(part_path_of(d)).unwrap());
            }
            Ok(r)
        }
    }
    struct CancelThenUnlock<'a>(&'a Handle, &'a Lock, PathBuf);
    impl Sleeper for CancelThenUnlock<'_> {
        fn sleep(&self, _: Duration) {
            self.0.cancel(&self.2);
            self.1 .0.lock().unwrap().take();
        }
    }
    let dl = Lock(Mutex::new(None));
    h.run_download(&dl, &ver(), &exe, CUR, &CancelThenUnlock(&h, &dl, exe.clone())).unwrap();
    assert_eq!(h.state(), UpdateState::Cancelled);
    no_files(&exe);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn stale_new_and_part_from_a_crash_do_not_block_a_download() {
    let (d, exe) = env("stale");
    std::fs::write(new_path(&exe), b"MZstale").unwrap();
    std::fs::write(part_path(&exe), b"stale").unwrap();
    let r = download(&good_release(), &good_dl(), &ver(), &exe, CUR, &AtomicBool::new(false), &NoSleep, &|_| {});
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(std::fs::read(new_path(&exe)).unwrap(), EXE_BYTES);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn caps_handed_to_the_downloader() {
    let (d, exe) = env("caps");
    struct Rec(Mutex<Vec<(String, u64)>>);
    let rec = Rec(Mutex::new(vec![]));
    let sums = sha256_hex(EXE_BYTES).unwrap();
    let dl = MockDownloader::new(files(EXE_BYTES, SIG_NEW, &format!("{sums}  {EXE_ASSET}\n")), OBJ);
    struct Wrap<'a>(&'a Rec, MockDownloader);
    impl Downloader for Wrap<'_> {
        fn fetch(&self, u: &str, m: u64, dest: &Path, c: &AtomicBool, p: &(dyn Fn(u64) + Sync)) -> Result<String, UpdateError> {
            self.0 .0.lock().unwrap().push((u.rsplit('/').next().unwrap().into(), m));
            self.1.fetch(u, m, dest, c, p)
        }
    }
    download(&release(None), &Wrap(&rec, dl), &ver(), &exe, CUR, &AtomicBool::new(false), &NoSleep, &|_| {}).unwrap();
    let got = rec.0.into_inner().unwrap();
    let max = crate::update::MAX_SIG;
    assert_eq!(
        got,
        [(SIG_ASSET.to_string(), max), ("SHA256SUMS".to_string(), max), (EXE_ASSET.to_string(), EXE_BYTES.len() as u64)]
    );
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn flag_raised_during_verification_stops_before_the_rename() {
    let (d, exe) = env("flag-verify");
    let flag = AtomicBool::new(false);
    struct Raise<'a>(&'a AtomicBool);
    impl Verifier for Raise<'_> {
        fn verify(&self, _: &[u8], _: &str, _: &str) -> Result<(), UpdateError> {
            unreachable!()
        }
        fn verify_read(&self, r: &mut dyn Read, sig: &str, v: &str) -> Result<(), UpdateError> {
            self.0.store(true, Ordering::SeqCst);
            ver().verify_read(r, sig, v)
        }
    }
    let r = download(&good_release(), &good_dl(), &Raise(&flag), &exe, CUR, &flag, &NoSleep, &|_| {});
    assert_eq!(r, Err(UpdateError::Cancelled));
    no_files(&exe);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn a_second_worker_is_refused_even_when_the_state_would_allow_it() {
    // cancel puts the state back to Cancelled (where Check is legal) while the first worker is still unwinding
    struct CancelThenCheck(Handle, Mutex<Option<Result<(), UpdateError>>>);
    impl ReleaseSource for CancelThenCheck {
        fn latest(&self) -> Result<Release, UpdateError> {
            self.0.cancel(Path::new("unused.exe"));
            *self.1.lock().unwrap() = Some(self.0.run_check(&MockSource(Ok(good_release())), &clock(1), CUR, true));
            Ok(good_release())
        }
    }
    let h = Handle::new(true, None);
    let s = CancelThenCheck(h.clone(), Mutex::new(None));
    h.run_check(&s, &clock(1), CUR, true).unwrap();
    assert_eq!(s.1.lock().unwrap().clone(), Some(Err(UpdateError::Busy)));
    assert_eq!(h.state(), UpdateState::Cancelled);
}

#[test]
fn rate_limit_clamps_and_blocks_immediate_retry() {
    let now = 1_800_000_000u64;
    assert_eq!(clamp_reset(0, now), now + 3600);
    assert_eq!(clamp_reset(now - 5, now), now + 3600);
    assert_eq!(clamp_reset(now + 600, now), now + 600);
    assert_eq!(clamp_reset(now + 10 * 86_400, now), now + 86_400);
    let c = clock(now as i64);
    let h = Handle::new(true, None);
    let src = CountSource::new(Err(UpdateError::RateLimited { reset_epoch: 0 }));
    h.run_check(&src, &c, CUR, true).unwrap();
    assert_eq!(
        h.state(),
        UpdateState::Error { message: "GitHub rate limit reached; try again later".into(), kind: ErrKind::RateLimited { until: now + 3600 } }
    );
    assert_eq!((src.calls(), h.backoff_until()), (1, now + 3600));
    // retry right away (manual or auto): no request
    h.run_check(&src, &c, CUR, true).unwrap();
    h.run_check(&src, &c, CUR, false).unwrap();
    assert_eq!(src.calls(), 1);
    *c.0.lock().unwrap() = (now + 3599) as i64;
    h.run_check(&src, &c, CUR, true).unwrap();
    assert_eq!(src.calls(), 1);
    *c.0.lock().unwrap() = (now + 3601) as i64;
    h.run_check(&src, &c, CUR, true).unwrap();
    assert_eq!(src.calls(), 2);
    // a far-future reset is capped
    let h = Handle::new(true, None);
    let src = CountSource::new(Err(UpdateError::RateLimited { reset_epoch: u64::MAX }));
    h.run_check(&src, &clock(now as i64), CUR, true).unwrap();
    assert_eq!(h.backoff_until(), now + 86_400);
}

#[test]
fn plain_403_also_backs_off() {
    let now = 1_800_000_000u64;
    let c = clock(now as i64);
    let h = Handle::new(true, None);
    let src = CountSource::new(Err(UpdateError::Network("HTTP 403".into())));
    h.run_check(&src, &c, CUR, true).unwrap();
    assert_eq!(h.backoff_until(), now + 3600);
    h.run_check(&src, &c, CUR, true).unwrap();
    assert_eq!(src.calls(), 1);
    // an ordinary server failure does not back off
    let h = Handle::new(true, None);
    let src = CountSource::new(Err(UpdateError::Network("HTTP 500".into())));
    h.run_check(&src, &c, CUR, true).unwrap();
    h.run_check(&src, &c, CUR, true).unwrap();
    assert_eq!((src.calls(), h.backoff_until()), (2, 0));
}

#[test]
fn auto_check_throttle_uses_due() {
    use chrono::TimeZone;
    let now = Utc.with_ymd_and_hms(2026, 10, 26, 12, 0, 0).unwrap();
    assert!(Handle::new(true, None).auto_check_due(now));
    assert!(!Handle::new(true, Some(now - chrono::Duration::hours(23))).auto_check_due(now));
    assert!(Handle::new(true, Some(now - chrono::Duration::hours(24))).auto_check_due(now));
    assert!(!Handle::new(false, None).auto_check_due(now));
    let h = Handle::new(true, None);
    h.run_check(&MockSource(Ok(good_release())), &clock(now.timestamp()), CUR, false).unwrap();
    assert_eq!(h.last_check(), Some(now));
    // a pending backoff blocks the auto check even when 24 h have passed
    let h = Handle::new(true, Some(now - chrono::Duration::hours(30)));
    h.lock().backoff_until = (now + chrono::Duration::hours(2)).timestamp() as u64;
    assert!(!h.auto_check_due(now));
    h.lock().backoff_until = 0;
    assert!(h.auto_check_due(now));
}

#[test]
fn auto_check_rate_limit_is_quiet_but_backs_off() {
    let now = 1_800_000_000u64;
    let h = Handle::new(true, None);
    let src = CountSource::new(Err(UpdateError::RateLimited { reset_epoch: 0 }));
    h.run_check(&src, &clock(now as i64), CUR, false).unwrap();
    assert_eq!(h.state(), UpdateState::Idle);
    assert_eq!(h.backoff_until(), now + 3600);
}

#[test]
fn disabled_makes_no_calls() {
    let (d, exe) = env("disabled");
    let h = Handle::new(false, None);
    let src = CountSource::new(Ok(good_release()));
    assert_eq!(h.run_check(&src, &clock(1), CUR, true), Err(UpdateError::Disabled));
    assert_eq!(h.run_download(&good_dl(), &ver(), &exe, CUR, &NoSleep), Err(UpdateError::Disabled));
    let spy = Spy::default();
    assert_eq!(h.run_install(&not_busy, &spy, &exe, CUR), Err(UpdateError::Disabled));
    assert_eq!((src.calls(), spy.calls(), h.state()), (0, 0, UpdateState::Disabled));
    assert!(!h.auto_check_due(Utc::now()));
    let v = h.view("0.1.0");
    assert_eq!((v.text.as_str(), v.action), ("Updates: no update source configured", 0));
    std::fs::remove_dir_all(d).unwrap();
}

#[cfg(unix)]
#[test]
fn a_folder_that_is_not_writable_says_so_and_leaves_the_app_alone() {
    use std::os::unix::fs::PermissionsExt;
    let (d, exe) = env("ro-folder");
    std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o555)).unwrap();
    // root writes anywhere: nothing to check there
    if std::fs::write(d.join("probe"), b"").is_err() {
        let h = Handle::new(true, None);
        h.run_check(&MockSource(Ok(good_release())), &clock(1), CUR, true).unwrap();
        h.run_download(&good_dl(), &ver(), &exe, CUR, &NoSleep).unwrap();
        let UpdateState::Error { message, kind } = h.state() else { panic!("{:?}", h.state()) };
        assert!(matches!(kind, ErrKind::Install) && message.contains("no write access"), "{message}");
        assert_eq!(std::fs::read(&exe).unwrap(), OLD);
    }
    std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn busy_gate_refuses_install_for_each_reason() {
    for reason in ["recording", "exporting", "agent job", "meeting recording", "auto-transcript"] {
        let (d, exe) = env("busy");
        let h = Handle::new(true, None);
        run(&h, &good_dl(), &ver(), &exe);
        assert!(matches!(h.state(), UpdateState::Ready { .. }));
        let spy = Spy::default();
        h.run_install(&|| Some(reason), &spy, &exe, CUR).unwrap();
        assert_eq!(spy.calls(), 0, "{reason}");
        assert_eq!(
            h.state(),
            UpdateState::Error { message: "Finish recording, export and agent jobs first".into(), kind: ErrKind::Busy(reason) }
        );
        assert_eq!(std::fs::read(&exe).unwrap(), OLD);
        no_files(&exe);
        std::fs::remove_dir_all(d).unwrap();
    }
    let spy = Spy::default();
    let r = install(&|| Some("recording"), &AtomicBool::new(false), CUR, "0.2.0", "00", &spy, Path::new("x.exe"));
    assert_eq!((r, spy.calls()), (Err(UpdateError::Busy), 0));
}

/// Calls `h.cancel` from inside the stage it wants to interrupt.
struct CancelSource<'a>(&'a Handle, PathBuf);
impl ReleaseSource for CancelSource<'_> {
    fn latest(&self) -> Result<Release, UpdateError> {
        self.0.cancel(&self.1);
        Ok(good_release())
    }
}

struct CancelDl<'a>(&'a Handle, PathBuf, &'static str);
impl Downloader for CancelDl<'_> {
    fn fetch(&self, u: &str, m: u64, d: &Path, c: &AtomicBool, p: &(dyn Fn(u64) + Sync)) -> Result<String, UpdateError> {
        if u.ends_with(self.2) {
            self.0.cancel(&self.1);
        }
        good_dl().fetch(u, m, d, c, p)
    }
}

struct CancelVerify<'a>(&'a Handle, PathBuf);
impl Verifier for CancelVerify<'_> {
    fn verify(&self, _: &[u8], _: &str, _: &str) -> Result<(), UpdateError> {
        unreachable!()
    }
    fn verify_read(&self, r: &mut dyn Read, sig: &str, v: &str) -> Result<(), UpdateError> {
        self.0.cancel(&self.1);
        ver().verify_read(r, sig, v)
    }
}

#[test]
fn cancel_at_every_stage_cleans_up() {
    let (d, exe) = env("cancel");
    // checking
    let h = Handle::new(true, None);
    h.run_check(&CancelSource(&h, exe.clone()), &clock(1), CUR, true).unwrap();
    assert_eq!(h.state(), UpdateState::Cancelled);
    h.run_check(&MockSource(Ok(good_release())), &clock(1), CUR, true).unwrap();
    assert!(matches!(h.state(), UpdateState::Available { .. }), "check restarts after a cancel");
    // downloading: during the signature fetch, during the exe fetch, during verification (before the rename)
    for at in [".minisig", EXE_ASSET] {
        let h = Handle::new(true, None);
        h.run_check(&MockSource(Ok(good_release())), &clock(1), CUR, true).unwrap();
        h.run_download(&CancelDl(&h, exe.clone(), at), &ver(), &exe, CUR, &NoSleep).unwrap();
        assert_eq!(h.state(), UpdateState::Cancelled, "{at}");
        no_files(&exe);
    }
    let h = Handle::new(true, None);
    h.run_check(&MockSource(Ok(good_release())), &clock(1), CUR, true).unwrap();
    h.run_download(&good_dl(), &CancelVerify(&h, exe.clone()), &exe, CUR, &NoSleep).unwrap();
    assert_eq!(h.state(), UpdateState::Cancelled);
    no_files(&exe);
    // ready: cancel discards .new
    let h = Handle::new(true, None);
    run(&h, &good_dl(), &ver(), &exe);
    assert!(new_path(&exe).exists());
    h.cancel(&exe);
    assert_eq!(h.state(), UpdateState::Cancelled);
    no_files(&exe);
    // installing: the flag is checked before the installer runs
    run(&h, &good_dl(), &ver(), &exe);
    let spy = Spy::default();
    let r = install(&not_busy, &AtomicBool::new(true), CUR, "0.2.0", &sha256_hex(EXE_BYTES).unwrap(), &spy, &exe);
    assert_eq!((r, spy.calls()), (Err(UpdateError::Cancelled), 0));
    no_files(&exe);
    assert_eq!(std::fs::read(&exe).unwrap(), OLD);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn new_file_swapped_after_verification_is_caught_at_install() {
    let (d, exe) = env("swap");
    let h = Handle::new(true, None);
    run(&h, &good_dl(), &ver(), &exe);
    std::fs::write(new_path(&exe), b"MZ evil payload").unwrap();
    let spy = Spy::default();
    h.run_install(&not_busy, &spy, &exe, CUR).unwrap();
    assert_eq!(spy.calls(), 0);
    assert!(matches!(h.state(), UpdateState::Error { kind: ErrKind::Verify, .. }), "{:?}", h.state());
    assert_eq!(std::fs::read(&exe).unwrap(), OLD);
    no_files(&exe);
    std::fs::remove_dir_all(d).unwrap();
}

/// Swaps the file while the signature is read: the bytes hashed first are no longer the ones that were verified.
struct SwapDuringVerify(PathBuf);
impl Verifier for SwapDuringVerify {
    fn verify(&self, _: &[u8], _: &str, _: &str) -> Result<(), UpdateError> {
        unreachable!()
    }
    fn verify_read(&self, r: &mut dyn Read, sig: &str, v: &str) -> Result<(), UpdateError> {
        let res = ver().verify_read(r, sig, v);
        let mut other = EXE_BYTES.to_vec();
        other[3] ^= 1;
        std::fs::write(part_path(&self.0), other).unwrap();
        res
    }
}

#[test]
fn file_changed_after_signature_check_is_rejected() {
    let (d, exe) = env("tocttou");
    let r = dl_err(&good_release(), &good_dl(), &SwapDuringVerify(exe.clone()), &exe);
    assert_eq!(r, UpdateError::BadDigest);
    no_files(&exe);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn newer_check_is_repeated_right_before_install() {
    let (d, exe) = env("renewer");
    let h = Handle::new(true, None);
    run(&h, &good_dl(), &ver(), &exe);
    let spy = Spy::default();
    h.run_install(&not_busy, &spy, &exe, (0, 2, 0)).unwrap();
    assert_eq!(spy.calls(), 0);
    assert_eq!(h.state(), UpdateState::Error { message: "This version is already installed or newer".into(), kind: ErrKind::Other });
    no_files(&exe);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn symlinked_new_file_is_refused_by_the_real_installer() {
    let (d, exe) = env("symlink");
    let h = Handle::new(true, None);
    run(&h, &good_dl(), &ver(), &exe);
    let target = d.join("elsewhere.exe");
    std::fs::write(&target, EXE_BYTES).unwrap();
    std::fs::remove_file(new_path(&exe)).unwrap();
    if symlink_file(&target, new_path(&exe)).is_err() {
        skip_symlink();
        return;
    }
    // same content as the verified file, so the re-hash passes and only the installer can refuse it
    h.run_install(&not_busy, &FileInstaller { exe: exe.clone(), magic: b"MZ" }, &exe, CUR).unwrap();
    assert!(matches!(h.state(), UpdateState::Error { kind: ErrKind::Install, .. }), "{:?}", h.state());
    assert_eq!(std::fs::read(&exe).unwrap(), OLD);
    assert!(target.exists(), "the link target must survive cleanup");
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn double_install_second_is_refused() {
    let (d, exe) = env("double");
    let h = Handle::new(true, None);
    run(&h, &good_dl(), &ver(), &exe);
    let spy = Spy::default();
    h.run_install(&not_busy, &spy, &exe, CUR).unwrap();
    assert_eq!(h.state(), UpdateState::RestartRequired);
    assert_eq!(h.run_install(&not_busy, &spy, &exe, CUR), Err(UpdateError::Busy));
    assert_eq!(spy.calls(), 1);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn only_one_worker_at_a_time() {
    struct Reentrant(Handle, Mutex<Option<Result<(), UpdateError>>>);
    impl ReleaseSource for Reentrant {
        fn latest(&self) -> Result<Release, UpdateError> {
            *self.1.lock().unwrap() = Some(self.0.run_check(&MockSource(Ok(good_release())), &clock(1), CUR, true));
            Ok(good_release())
        }
    }
    let h = Handle::new(true, None);
    let s = Reentrant(h.clone(), Mutex::new(None));
    h.run_check(&s, &clock(1), CUR, true).unwrap();
    assert_eq!(s.1.lock().unwrap().clone(), Some(Err(UpdateError::Busy)));
    assert!(matches!(h.state(), UpdateState::Available { .. }));
}

#[cfg(windows)] // a sharing violation (share_mode) has no Unix equivalent
#[test]
fn rename_retries_a_transiently_locked_download() {
    use std::os::windows::fs::OpenOptionsExt;
    let (d, exe) = env("lock");
    // share read+write but not delete: renaming the file fails with a sharing violation (32) until the handle drops
    struct Lock(MockDownloader, Mutex<Option<std::fs::File>>);
    impl Downloader for Lock {
        fn fetch(&self, u: &str, m: u64, d: &Path, c: &AtomicBool, p: &(dyn Fn(u64) + Sync)) -> Result<String, UpdateError> {
            let r = self.0.fetch(u, m, d, c, p)?;
            if u.ends_with(EXE_ASSET) {
                *self.1.lock().unwrap() = Some(std::fs::OpenOptions::new().read(true).share_mode(3).open(part_path_of(d)).unwrap());
            }
            Ok(r)
        }
    }
    struct Unlock<'a>(&'a Lock, AtomicUsize);
    impl Sleeper for Unlock<'_> {
        fn sleep(&self, _: Duration) {
            self.1.fetch_add(1, Ordering::SeqCst);
            self.0 .1.lock().unwrap().take();
        }
    }
    let dl = Lock(good_dl(), Mutex::new(None));
    let sl = Unlock(&dl, AtomicUsize::new(0));
    let r = download(&good_release(), &dl, &ver(), &exe, CUR, &AtomicBool::new(false), &sl, &|_| {});
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(sl.1.load(Ordering::SeqCst), 1);
    assert!(new_path(&exe).exists());
    // never unlocked: gives up after the retries and cleans up
    let dl = Lock(good_dl(), Mutex::new(None));
    let r = download(&good_release(), &dl, &ver(), &exe, CUR, &AtomicBool::new(false), &NoSleep, &|_| {});
    assert!(matches!(r, Err(UpdateError::Install(_))), "{r:?}");
    // the held handle also blocks the cleanup itself; startup `cleanup_stale` removes the leftover
    drop(dl);
    crate::update::cleanup_stale(&exe);
    no_files(&exe);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn install_error_text_never_reaches_the_user_copy() {
    let secret = r"C:\Users\victim\secret dir";
    let all = [
        UpdateError::Install(format!("cannot move the running app aside: x in {secret}")),
        UpdateError::Install(format!("read {secret}\\a.new: oops")),
        UpdateError::NoWriteAccess(secret.into()),
        UpdateError::RestoreFailed { backup: Path::new(secret).join("a.old"), target: Path::new(secret).join("a.exe"), why: format!("x in {secret}") },
    ];
    for e in all {
        let m = format!("{e:?}");
        let s = error(&e);
        let UpdateState::Error { message, kind } = &s else { panic!() };
        assert!(!message.contains("victim") && !message.contains("secret"), "{m}");
        assert_eq!(*kind, ErrKind::Install);
        assert!(!view(&s, "0.1.0").text.contains("victim"));
    }
    assert_eq!(
        error_text(&UpdateError::NoWriteAccess("C:\\x".into())),
        "Install failed: no write access to the app folder; download manually"
    );
    // the detail keeps the raw text, separately
    let (d, exe) = env("sanitised");
    let h = Handle::new(true, None);
    run(&h, &good_dl(), &ver(), &exe);
    struct Failing;
    impl Installer for Failing {
        fn install(&self, _: &Path) -> Result<(), UpdateError> {
            Err(UpdateError::Install(r"cannot move the running app aside: in C:\victim".into()))
        }
    }
    h.run_install(&not_busy, &Failing, &exe, CUR).unwrap();
    let UpdateState::Error { message, .. } = h.state() else { panic!() };
    assert_eq!(message, "Install failed");
    assert!(h.detail().contains("victim"));
    assert!(!h.view("0.1.0").text.contains("victim"));
    no_files(&exe);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn failed_install_with_missing_exe_keeps_new_for_recovery() {
    let (d, exe) = env("recover");
    let h = Handle::new(true, None);
    run(&h, &good_dl(), &ver(), &exe);
    struct Breaks(PathBuf);
    impl Installer for Breaks {
        fn install(&self, _: &Path) -> Result<(), UpdateError> {
            std::fs::remove_file(&self.0).unwrap();
            Err(UpdateError::RestoreFailed { backup: "app.bak".into(), target: "app".into(), why: "x".into() })
        }
    }
    h.run_install(&not_busy, &Breaks(exe.clone()), &exe, CUR).unwrap();
    assert!(new_path(&exe).exists());
    let UpdateState::Error { message, .. } = h.state() else { panic!() };
    assert_eq!(message, "Install failed; rename app.bak back to app");
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn check_requires_assets_and_returns_errors() {
    let mut r = good_release();
    r.assets.retain(|a| a.name != SIG_ASSET);
    assert_eq!(check(&MockSource(Ok(r)), CUR), Err(UpdateError::NoAsset));
    assert_eq!(check(&MockSource(Err(UpdateError::NoRelease)), CUR), Err(UpdateError::NoRelease));
    assert_eq!(check(&MockSource(Ok(good_release())), CUR).unwrap().unwrap().version, (0, 2, 0));
}

#[test]
fn expected_version_must_match_the_parsed_tag() {
    let (d, exe) = env("tagver");
    let mut r = good_release();
    r.tag = "v0.9.9".into();
    assert!(matches!(dl_err(&r, &good_dl(), &ver(), &exe), UpdateError::Malformed(_)));
    std::fs::remove_dir_all(d).unwrap();
}

fn states() -> Vec<UpdateState> {
    vec![
        UpdateState::Disabled,
        UpdateState::Idle,
        UpdateState::Checking,
        UpdateState::UpToDate,
        UpdateState::NoRelease,
        UpdateState::Available { ver: "0.2.0".into(), notes: "n".into(), size: 5, url: "u".into() },
        UpdateState::Downloading { ver: "0.2.0".into(), progress: 10 },
        UpdateState::Ready { ver: "0.2.0".into(), sha: "ab".into() },
        UpdateState::Installing,
        UpdateState::RestartRequired,
        UpdateState::Error { message: "m".into(), kind: ErrKind::Other },
        UpdateState::Cancelled,
    ]
}

fn events() -> Vec<(&'static str, Event)> {
    vec![
        ("check", Event::Check { manual: true }),
        ("checked", Event::Checked { manual: true, result: Ok(None) }),
        ("download", Event::Download),
        ("progress", Event::Progress(50)),
        ("downloaded", Event::Downloaded(Ok(("0.2.0".into(), "ab".into())))),
        ("install", Event::Install),
        ("installed", Event::Installed(Ok(()))),
        ("refused", Event::Refused("recording")),
        ("cancel", Event::Cancel),
    ]
}

#[test]
fn transition_table_is_exact() {
    let legal: [(&str, &[&str]); 12] = [
        ("Disabled", &[]),
        ("Idle", &["check"]),
        ("Checking", &["checked", "cancel"]),
        ("UpToDate", &["check"]),
        ("NoRelease", &["check"]),
        ("Available", &["check", "download", "cancel"]),
        ("Downloading", &["progress", "downloaded", "cancel"]),
        ("Ready", &["install", "cancel"]),
        ("Installing", &["installed", "refused"]),
        ("RestartRequired", &[]),
        ("Error", &["check"]),
        ("Cancelled", &["check"]),
    ];
    for (s, (name, ok)) in states().iter().zip(legal) {
        assert!(format!("{s:?}").starts_with(name), "{s:?} vs {name}");
        for (en, e) in events() {
            let got = transition(s, e.clone());
            assert_eq!(got.is_some(), ok.contains(&en), "{name} + {en}");
            if got.is_none() {
                assert_eq!(step(s, e), *s, "an illegal event must leave {name} unchanged");
            }
        }
    }
}

#[test]
fn transition_results() {
    let s = |r| transition(&UpdateState::Checking, Event::Checked { manual: true, result: r }).unwrap();
    assert!(matches!(s(Ok(Some(good_release()))), UpdateState::Available { ref ver, size, .. } if ver == "0.2.0" && size == EXE_BYTES.len() as u64));
    assert_eq!(s(Ok(None)), UpdateState::UpToDate);
    assert_eq!(s(Err(UpdateError::NoRelease)), UpdateState::NoRelease);
    assert_eq!(s(Err(UpdateError::Cancelled)), UpdateState::Cancelled);
    assert_eq!(s(Err(UpdateError::Network("x".into()))), UpdateState::Error { message: "Update check failed: x".into(), kind: ErrKind::Network });
    let q = |m, r| transition(&UpdateState::Checking, Event::Checked { manual: m, result: r }).unwrap();
    assert_eq!(q(false, Err(UpdateError::Network("x".into()))), UpdateState::Idle, "auto check stays quiet");
    assert_eq!(q(false, Err(UpdateError::RateLimited { reset_epoch: 5 })), UpdateState::Idle);
    assert!(matches!(q(false, Err(UpdateError::NoAsset)), UpdateState::Error { .. }));
    let dl = UpdateState::Downloading { ver: "0.2.0".into(), progress: 40 };
    let at = |p| UpdateState::Downloading { ver: "0.2.0".into(), progress: p };
    assert_eq!(transition(&dl, Event::Progress(30)).unwrap(), at(40));
    assert_eq!(transition(&dl, Event::Progress(250)).unwrap(), at(100));
    assert_eq!(
        transition(&dl, Event::Downloaded(Err(UpdateError::BadSignature))).unwrap(),
        UpdateState::Error { message: "Update failed verification and was deleted".into(), kind: ErrKind::Verify }
    );
    assert_eq!(transition(&UpdateState::Installing, Event::Installed(Err(UpdateError::Cancelled))).unwrap(), UpdateState::Cancelled);
}

#[test]
fn no_event_sequence_without_install_reaches_installing() {
    let mut frontier = vec![UpdateState::Ready { ver: "0.2.0".into(), sha: "ab".into() }];
    let mut seen = frontier.clone();
    while let Some(s) = frontier.pop() {
        for (n, e) in events() {
            if n == "install" {
                continue;
            }
            if let Some(next) = transition(&s, e) {
                assert_ne!(next, UpdateState::Installing, "{s:?} -> installing without Install");
                assert_ne!(next, UpdateState::RestartRequired);
                if !seen.contains(&next) {
                    seen.push(next.clone());
                    frontier.push(next);
                }
            }
        }
    }
}

#[test]
fn error_texts_are_exact() {
    let t = |e| error_text(&e);
    assert_eq!(t(UpdateError::Disabled), "Updates: no update source configured");
    assert_eq!(t(UpdateError::Network("m".into())), "Update check failed: m");
    assert_eq!(t(UpdateError::RateLimited { reset_epoch: 1 }), "GitHub rate limit reached; try again later");
    assert_eq!(t(UpdateError::NoRelease), "No releases published yet");
    let none = if cfg!(target_os = "linux") { "Release has no Linux build" } else { "Release has no Windows build" };
    assert_eq!(t(UpdateError::Malformed("x".into())), none);
    assert_eq!(t(UpdateError::NoAsset), none);
    assert_eq!(t(UpdateError::TooLarge), "Update is too large");
    for e in [UpdateError::BadHost("h".into()), UpdateError::BadSize, UpdateError::BadDigest, UpdateError::BadSignature] {
        assert_eq!(t(e), "Update failed verification and was deleted");
    }
    assert_eq!(t(UpdateError::Busy), "Finish recording, export and agent jobs first");
}

#[test]
fn view_texts() {
    let v = |s: UpdateState| view(&s, "0.1.0");
    let x = v(UpdateState::Disabled);
    assert_eq!((x.text.as_str(), x.action, x.progress), ("Updates: no update source configured", 0, -1.0));
    let x = v(UpdateState::Idle);
    assert_eq!((x.text.as_str(), x.action), ("Version 0.1.0", 1));
    let x = v(UpdateState::Checking);
    assert_eq!((x.text.as_str(), x.action), ("Checking for updates\u{2026}", 0));
    let x = v(UpdateState::UpToDate);
    assert_eq!((x.text.as_str(), x.action), ("Up to date (v0.1.0)", 1));
    let x = v(UpdateState::NoRelease);
    assert_eq!((x.text.as_str(), x.action), ("No releases published yet", 1));
    let url = "https://github.com/o/r/releases/tag/v0.2.0";
    let x = v(UpdateState::Available { ver: "0.2.0".into(), notes: "n".into(), size: 1, url: url.into() });
    assert_eq!((x.text.as_str(), x.action, x.notes_url.as_str()), ("Version 0.2.0 available", 2, url));
    let x = v(UpdateState::Downloading { ver: "0.2.0".into(), progress: 42 });
    assert_eq!((x.text.as_str(), x.action, x.progress), ("Downloading 0.2.0\u{2026} 42%", 0, 0.42));
    let x = v(UpdateState::Ready { ver: "0.2.0".into(), sha: "ab".into() });
    assert_eq!((x.text.as_str(), x.action), ("Version 0.2.0 ready", 3));
    let x = v(UpdateState::Installing);
    assert_eq!((x.text.as_str(), x.action), ("Installing\u{2026}", 0));
    let x = v(UpdateState::RestartRequired);
    assert_eq!((x.text.as_str(), x.action), ("Restarting\u{2026}", 0));
    let x = v(UpdateState::Error { message: "boom".into(), kind: ErrKind::Other });
    assert_eq!((x.text.as_str(), x.action), ("boom", 1));
    let x = v(UpdateState::Cancelled);
    assert_eq!((x.text.as_str(), x.action), ("Update cancelled", 1));
}

#[test]
fn state_and_handle_are_send() {
    fn is_send<T: Send + Sync>() {}
    is_send::<UpdateState>();
    is_send::<Handle>();
}

/// Runs the worker with `f` panicking inside it, on its own thread, and returns the handle.
fn panicked(name: &str, f: impl FnOnce(&Handle, &Path) + Send + 'static) -> (Handle, PathBuf, PathBuf) {
    let (d, exe) = env(name);
    let h = Handle::new(true, None);
    let (h2, e2) = (h.clone(), exe.clone());
    assert!(std::thread::spawn(move || f(&h2, &e2)).join().is_err(), "the worker must have panicked");
    (h, d, exe)
}

struct Boom;
impl ReleaseSource for Boom {
    fn latest(&self) -> Result<Release, UpdateError> {
        panic!("boom")
    }
}
impl Downloader for Boom {
    fn fetch(&self, _: &str, _: u64, dest: &Path, _: &AtomicBool, _: &(dyn Fn(u64) + Sync)) -> Result<String, UpdateError> {
        std::fs::write(part_path_of(dest), b"half").unwrap();
        panic!("boom")
    }
}
impl Installer for Boom {
    fn install(&self, _: &Path) -> Result<(), UpdateError> {
        panic!("boom")
    }
}

fn recovered(h: &Handle) {
    let msg = "Update failed unexpectedly";
    assert_eq!(h.state(), UpdateState::Error { message: msg.into(), kind: ErrKind::Other });
    assert_eq!(h.view("0.1.0").text, msg);
    h.run_check(&MockSource(Ok(good_release())), &clock(1), CUR, true).unwrap();
    assert!(matches!(h.state(), UpdateState::Available { .. }), "a later check runs: {:?}", h.state());
}

#[test]
fn a_panicking_source_does_not_wedge_the_updater() {
    let (h, d, _) = panicked("p-src", |h, _| {
        let _ = h.run_check(&Boom, &clock(1), CUR, true);
    });
    recovered(&h);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn a_panicking_downloader_does_not_wedge_the_updater_and_leaves_no_file() {
    let (h, d, exe) = panicked("p-dl", |h, exe| {
        h.run_check(&MockSource(Ok(good_release())), &clock(1), CUR, true).unwrap();
        let _ = h.run_download(&Boom, &ver(), exe, CUR, &NoSleep);
    });
    no_files(&exe);
    recovered(&h);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn a_panicking_installer_does_not_wedge_the_updater() {
    let (h, d, exe) = panicked("p-inst", |h, exe| {
        run(h, &good_dl(), &ver(), exe);
        let _ = h.run_install(&not_busy, &Boom, exe, CUR);
    });
    assert_eq!(std::fs::read(&exe).unwrap(), OLD);
    recovered(&h);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn a_user_can_decline_and_check_again_or_cancel_from_available() {
    let h = Handle::new(true, None);
    h.run_check(&MockSource(Ok(good_release())), &clock(1), CUR, true).unwrap();
    h.run_check(&MockSource(Ok(good_release())), &clock(2), CUR, true).unwrap();
    assert!(matches!(h.state(), UpdateState::Available { .. }));
    h.cancel(Path::new("unused.exe"));
    assert_eq!(h.state(), UpdateState::Cancelled);
}

#[test]
fn production_code_has_no_panicking_calls() {
    let src = include_str!("../flow.rs");
    let prod = &src[..src.find("#[cfg(test)]").unwrap()];
    for needle in ["unreachable!", "unwrap(", "expect(", "panic!", "todo!", "unimplemented!"] {
        assert!(!prod.contains(needle), "{needle} in production code of flow.rs");
    }
}
