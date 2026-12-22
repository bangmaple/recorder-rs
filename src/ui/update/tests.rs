use super::super::record::fake::{pump_until, TempDir};
use super::super::settings::{set_update_keys, update_keys};
use super::super::test_support::{install_platform, pump, pump_lock};
use super::*;
use recorder::update::install::{new_path, part_path};
use recorder::update::verify::sha256_hex;
use recorder::update::{Asset, Release, UpdateError, EXE_ASSET, SIG_ASSET};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc::{channel, Receiver};
use recorder::update::{Downloader, Installer, ReleaseSource, Verifier};
use std::sync::Mutex;
use std::time::Instant;
use recorder::app::update::RESTART_FAILED;
use recorder::update::{flow, version};

fn current() -> String {
    flow::ver_string(version::current())
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

const BLOB: &[u8] = b"MZ new build";
const BUSY_TEXT: &str = "Finish recording, export and agent jobs first";

fn release(ver: (u64, u64, u64)) -> Release {
    let tag = format!("v{}.{}.{}", ver.0, ver.1, ver.2);
    let base = format!("https://github.com/o/r/releases/download/{tag}");
    Release {
        tag: tag.clone(),
        version: ver,
        notes: "fixes".into(),
        html_url: format!("https://github.com/o/r/releases/tag/{tag}"),
        prerelease: false,
        draft: false,
        assets: vec![
            Asset { name: EXE_ASSET.into(), size: BLOB.len() as u64, url: format!("{base}/{EXE_ASSET}"), digest: Some(format!("sha256:{}", sha256_hex(BLOB).unwrap())) },
            Asset { name: SIG_ASSET.into(), size: 3, url: format!("{base}/{SIG_ASSET}"), digest: None },
        ],
    }
}

enum Act {
    Give(Release),
    Fail(UpdateError),
    Panic,
}

struct Src {
    calls: AtomicUsize,
    act: Mutex<Act>,
    gate: Mutex<Option<Receiver<()>>>,
}
impl ReleaseSource for Src {
    fn latest(&self) -> Result<Release, UpdateError> {
        self.calls.fetch_add(1, SeqCst);
        if let Some(rx) = lock(&self.gate).take() {
            rx.recv_timeout(Duration::from_secs(10)).expect("gate");
        }
        match &*lock(&self.act) {
            Act::Give(r) => Ok(r.clone()),
            Act::Fail(e) => Err(e.clone()),
            Act::Panic => panic!("source blew up"),
        }
    }
}

/// Writes the asset into `<dest>.part`; `slow`: the exe trickles in until cancelled.
#[derive(Default)]
struct Dl {
    calls: AtomicUsize,
    slow: AtomicBool,
    started: AtomicBool,
    hold: Mutex<Option<Receiver<()>>>,
}
impl Downloader for Dl {
    fn fetch(&self, url: &str, _: u64, dest: &Path, cancel: &AtomicBool, progress: &(dyn Fn(u64) + Sync)) -> Result<String, UpdateError> {
        self.calls.fetch_add(1, SeqCst);
        let part = PathBuf::from(format!("{}.part", dest.display()));
        if url.ends_with(EXE_ASSET) {
            if let Some(rx) = lock(&self.hold).take() {
                self.started.store(true, SeqCst);
                rx.recv_timeout(Duration::from_secs(10)).expect("hold");
            }
            if self.slow.load(SeqCst) {
                std::fs::write(&part, b"MZ").unwrap();
                self.started.store(true, SeqCst);
                while !cancel.load(SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                return Err(UpdateError::Cancelled);
            }
            std::fs::write(&part, BLOB).unwrap();
            progress(BLOB.len() as u64);
        } else {
            std::fs::write(&part, b"sig").unwrap();
        }
        Ok(url.to_string())
    }
}

struct Ver;
impl Verifier for Ver {
    fn verify(&self, _: &[u8], _: &str, _: &str) -> Result<(), UpdateError> {
        Ok(())
    }
    fn verify_read(&self, _: &mut dyn std::io::Read, _: &str, _: &str) -> Result<(), UpdateError> {
        Ok(())
    }
}

struct Inst {
    calls: AtomicUsize,
    fail: Mutex<Option<UpdateError>>,
}
impl Installer for Inst {
    fn install(&self, _: &Path) -> Result<(), UpdateError> {
        self.calls.fetch_add(1, SeqCst);
        lock(&self.fail).clone().map_or(Ok(()), Err)
    }
}

thread_local! {
    static PERSISTS: Cell<usize> = const { Cell::new(0) };
    static OPENED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static SPAWNS: Cell<usize> = const { Cell::new(0) };
}

fn count_persist(_: &App) -> Result<bool, String> {
    PERSISTS.with(|p| p.set(p.get() + 1));
    Ok(true)
}
fn record_open(_: &App, url: String) {
    OPENED.with(|o| o.borrow_mut().push(url));
}
fn inline(job: Box<dyn FnOnce() + Send>) -> Result<(), String> {
    SPAWNS.with(|s| s.set(s.get() + 1));
    job();
    Ok(())
}
fn threaded(job: Box<dyn FnOnce() + Send>) -> Result<(), String> {
    SPAWNS.with(|s| s.set(s.get() + 1));
    spawn_thread(job)
}

struct T {
    ui: App,
    src: Arc<Src>,
    dl: Arc<Dl>,
    inst: Arc<Inst>,
    exe: PathBuf,
    _dir: TempDir,
}

fn deps_with(src: &Arc<Src>, dl: &Arc<Dl>, inst: &Arc<Inst>, exe: &Path, enabled: bool) -> Deps {
    let core = core::Deps {
        source: src.clone(),
        dl: dl.clone(),
        verifier: Arc::new(Ver),
        installer: inst.clone(),
        exe: exe.to_path_buf(),
        enabled,
        tmp: None,
    };
    Deps { core, persist: count_persist, open: record_open }
}

/// An App with update keys `last`/`backoff`, wired with fakes; `auto`: the Check automatically switch.
fn setup(act: Act, enabled: bool, auto: bool, last: i64, spawn: Spawn) -> T {
    install_platform();
    let ui = App::new().expect("app");
    let dir = TempDir::new("ui-update");
    let exe = dir.0.join("recorder-rs.exe");
    std::fs::write(&exe, b"MZold").unwrap();
    set_update_keys(|k| {
        k.last_update_check = last;
        k.update_backoff_until = 0;
    });
    ui.set_auto_check_updates(auto);
    PERSISTS.with(|p| p.set(0));
    SPAWNS.with(|s| s.set(0));
    OPENED.with(|o| o.borrow_mut().clear());
    let src = Arc::new(Src { calls: AtomicUsize::new(0), act: Mutex::new(act), gate: Mutex::new(None) });
    let (dl, inst) = (Arc::new(Dl::default()), Arc::new(Inst { calls: AtomicUsize::new(0), fail: Mutex::new(None) }));
    let t = T { ui, src, dl, inst, exe, _dir: dir };
    // a manual-only setup wires with the check not yet due
    let _ = wire(&t.ui, deps_with(&t.src, &t.dl, &t.inst, &t.exe, enabled), spawn, Utc::now());
    t
}

fn manual(act: Act) -> T {
    setup(act, true, false, 0, inline)
}

fn to_ready(t: &T) {
    t.ui.invoke_update_check();
    pump();
    assert_eq!((t.ui.get_update_action(), t.ui.get_update_text().as_str()), (2, "Version 0.2.0 available"));
    t.ui.invoke_update_download();
    pump();
    assert_eq!((t.ui.get_update_action(), t.ui.get_update_text().as_str()), (3, "Version 0.2.0 ready"));
}

fn now() -> i64 {
    Utc::now().timestamp()
}

#[test]
fn disabled_makes_no_calls() {
    let _g = pump_lock();
    let t = setup(Act::Give(release((0, 2, 0))), false, true, 0, inline);
    for f in [App::invoke_update_check, App::invoke_update_download, App::invoke_update_install, App::invoke_update_later, App::invoke_open_notes] {
        f(&t.ui);
    }
    pump();
    assert_eq!((t.src.calls.load(SeqCst), t.dl.calls.load(SeqCst), SPAWNS.with(Cell::get), PERSISTS.with(Cell::get)), (0, 0, 0, 0));
    assert!(t.ui.get_update_disabled());
    assert_eq!((t.ui.get_update_text().as_str(), t.ui.get_update_action()), ("Updates: no update source configured", 0));
    // the shipped constants are empty: disabled, and no temp folder is made
    let d = real_deps();
    assert!(!d.enabled && d.tmp.is_none());
}

#[test]
fn startup_auto_check_only_when_due() {
    let _g = pump_lock();
    let calls = |auto: bool, last: i64| {
        let t = setup(Act::Give(release((0, 2, 0))), true, auto, last, inline);
        pump();
        (t.src.calls.load(SeqCst), t)
    };
    assert_eq!(calls(true, now() - 3600).0, 0, "checked 1 h ago");
    assert_eq!(calls(false, now() - 25 * 3600).0, 0, "switch off");
    let (n, t) = calls(true, now() - 25 * 3600);
    assert_eq!(n, 1, "due after 24 h");
    // never auto-downloads: the card offers Download and waits for the click
    assert_eq!((t.dl.calls.load(SeqCst), t.ui.get_update_action()), (0, 2));
    // the check time is saved
    assert!(update_keys().last_update_check >= now() - 5 && PERSISTS.with(Cell::get) >= 1);
}

#[test]
fn auto_check_waits_out_a_saved_backoff_and_a_busy_app() {
    let _g = pump_lock();
    let t = setup(Act::Give(release((0, 2, 0))), true, false, 0, inline);
    t.ui.set_auto_check_updates(true);
    let start = |backoff: i64, recording: bool| {
        set_update_keys(|k| {
            k.last_update_check = 0;
            k.update_backoff_until = backoff;
        });
        t.ui.set_recording(recording);
        let before = t.src.calls.load(SeqCst);
        let _ = wire(&t.ui, deps_with(&t.src, &t.dl, &t.inst, &t.exe, true), inline, Utc::now());
        t.src.calls.load(SeqCst) - before
    };
    assert_eq!(start(now() + 600, false), 0, "backing off");
    assert_eq!(start(0, true), 0, "recording");
    assert_eq!(start(0, false), 1, "neither");
}

#[test]
fn a_rate_limit_is_saved_as_backoff() {
    let _g = pump_lock();
    let t = manual(Act::Fail(UpdateError::RateLimited { reset_epoch: 0 }));
    t.ui.invoke_update_check();
    pump();
    assert_eq!(t.ui.get_update_text().as_str(), "GitHub rate limit reached; try again later");
    assert!(update_keys().update_backoff_until >= now() + 3000);
}

#[test]
fn manual_check_to_ready_drives_properties() {
    let _g = pump_lock();
    let t = manual(Act::Give(release((0, 2, 0))));
    assert_eq!((t.ui.get_update_action(), t.ui.get_update_text().to_string()), (1, format!("Version {}", current())));
    to_ready(&t);
    assert_eq!(std::fs::read(new_path(&t.exe)).unwrap(), BLOB);
    assert!(!t.ui.get_update_busy());
}

#[test]
fn install_refused_when_busy_even_if_button_enabled() {
    let _g = pump_lock();
    let t = manual(Act::Give(release((0, 2, 0))));
    to_ready(&t);
    t.ui.set_recording(true);
    t.ui.invoke_update_install();
    pump();
    assert_eq!(t.inst.calls.load(SeqCst), 0);
    assert_eq!(t.ui.get_update_text().as_str(), BUSY_TEXT);
    assert!(!take_relaunch());
    assert_eq!(start_blocked(), None, "a refused install unblocks recording");
}

#[test]
fn install_success_sets_relaunch() {
    let _g = pump_lock();
    let t = manual(Act::Give(release((0, 2, 0))));
    to_ready(&t);
    t.ui.invoke_update_install();
    assert_eq!(start_blocked(), Some(UPDATING));
    pump();
    assert_eq!(t.inst.calls.load(SeqCst), 1);
    assert_eq!(t.ui.get_update_text().as_str(), "Restarting\u{2026}");
    assert_eq!(start_blocked(), Some(UPDATING), "nothing starts while the app restarts");
    struct R(AtomicUsize, bool);
    impl Relauncher for R {
        fn relaunch(&self, _: &Path) -> Result<(), UpdateError> {
            self.0.fetch_add(1, SeqCst);
            if self.1 { Err(UpdateError::Install("x".into())) } else { Ok(()) }
        }
    }
    let r = R(AtomicUsize::new(0), false);
    let mut recorded = Vec::new();
    assert!(relaunch_after_exit(&r, &t.exe, |m| recorded.push(m.to_string())));
    assert_eq!((r.0.load(SeqCst), recorded.len()), (1, 0));
    assert!(!relaunch_after_exit(&r, &t.exe, |_| {}), "once");
    assert_eq!(r.0.load(SeqCst), 1);
}

#[test]
fn a_failed_relaunch_is_kept_for_the_next_start() {
    let _g = pump_lock();
    let t = manual(Act::Give(release((0, 2, 0))));
    to_ready(&t);
    t.ui.invoke_update_install();
    pump();
    struct Fails;
    impl Relauncher for Fails {
        fn relaunch(&self, _: &Path) -> Result<(), UpdateError> {
            Err(UpdateError::Install("restart failed: denied".into()))
        }
    }
    let mut recorded = Vec::new();
    assert!(relaunch_after_exit(&Fails, &t.exe, |m| recorded.push(m.to_string())));
    assert_eq!(recorded, [RESTART_FAILED]);
}

#[test]
fn no_relaunch_when_restore_failed() {
    let _g = pump_lock();
    let t = manual(Act::Give(release((0, 2, 0))));
    to_ready(&t);
    *lock(&t.inst.fail) = Some(UpdateError::RestoreFailed("C:\\secret\\path".into()));
    t.ui.invoke_update_install();
    pump();
    let text = t.ui.get_update_text().to_string();
    assert_eq!(text, "Install failed; rename recorder-rs.exe.old back to recorder-rs.exe");
    assert!(!text.contains("secret"));
    struct Spy(AtomicUsize);
    impl Relauncher for Spy {
        fn relaunch(&self, _: &Path) -> Result<(), UpdateError> {
            self.0.fetch_add(1, SeqCst);
            Ok(())
        }
    }
    let spy = Spy(AtomicUsize::new(0));
    assert!(!relaunch_after_exit(&spy, &t.exe, |_| {}));
    assert_eq!(spy.0.load(SeqCst), 0);
    assert_eq!(start_blocked(), None);
}

#[test]
fn install_error_text_never_shows_the_path() {
    let _g = pump_lock();
    let t = manual(Act::Give(release((0, 2, 0))));
    to_ready(&t);
    *lock(&t.inst.fail) = Some(UpdateError::Install("C:\\secret\\dir locked".into()));
    t.ui.invoke_update_install();
    pump();
    assert_eq!(t.ui.get_update_text().as_str(), "Install failed");
}

#[test]
fn stale_result_dropped() {
    let _g = pump_lock();
    let t = setup(Act::Give(release((0, 2, 0))), true, false, 0, threaded);
    let (tx, rx) = channel();
    *lock(&t.src.gate) = Some(rx);
    t.ui.invoke_update_check();
    pump_until(|| t.src.calls.load(SeqCst) == 1);
    // the second click while the first check runs starts nothing; only the first result lands
    *lock(&t.src.act) = Act::Give(release((0, 3, 0)));
    t.ui.invoke_update_check();
    std::thread::sleep(Duration::from_millis(50));
    *lock(&t.src.act) = Act::Give(release((0, 2, 0)));
    tx.send(()).unwrap();
    pump_until(|| t.ui.get_update_action() == 2);
    pump();
    assert_eq!(t.ui.get_update_text().as_str(), "Version 0.2.0 available");
    assert_eq!((t.src.calls.load(SeqCst), SPAWNS.with(Cell::get)), (1, 2));
}

#[test]
fn a_panicking_worker_shows_an_error_and_frees_the_updater() {
    let _g = pump_lock();
    let t = manual(Act::Panic);
    t.ui.invoke_update_check();
    pump();
    assert_eq!((t.ui.get_update_text().as_str(), t.ui.get_update_action()), ("Update failed unexpectedly", 1));
    *lock(&t.src.act) = Act::Give(release((0, 2, 0)));
    t.ui.invoke_update_check();
    pump();
    assert_eq!(t.ui.get_update_action(), 2, "the next check runs");
}

#[test]
fn busy_mirror_follows_recording_mid_download() {
    let _g = pump_lock();
    let t = setup(Act::Give(release((0, 2, 0))), true, false, 0, threaded);
    t.ui.invoke_update_check();
    pump_until(|| t.ui.get_update_action() == 2);
    let (tx, rx) = channel();
    *lock(&t.dl.hold) = Some(rx);
    t.ui.invoke_update_download();
    pump_until(|| t.dl.started.load(SeqCst));
    let busy = wired().unwrap().busy.clone();
    assert_eq!(*lock(&busy), None);
    t.ui.set_recording(true);
    refresh(&t.ui); // the card timer's tick
    assert_eq!(*lock(&busy), Some("Finish the recording first"));
    tx.send(()).unwrap();
    pump_until(|| t.ui.get_update_action() == 3);
    assert!(t.ui.get_update_busy(), "Install shows as locked");
    t.ui.set_recording(false);
    refresh(&t.ui);
    assert_eq!(*lock(&busy), None);
}

#[test]
fn shutdown_while_downloading_cancels_in_time_and_removes_the_part() {
    let _g = pump_lock();
    let t = setup(Act::Give(release((0, 2, 0))), true, false, 0, threaded);
    t.ui.invoke_update_check();
    pump_until(|| t.ui.get_update_action() == 2);
    t.dl.slow.store(true, SeqCst);
    t.ui.invoke_update_download();
    pump_until(|| t.dl.started.load(SeqCst));
    assert!(part_path(&t.exe).exists());
    let w = wired().unwrap();
    let tmp = t._dir.0.join("curl-tmp");
    std::fs::create_dir(&tmp).unwrap();
    let core = Updater::new(core::Deps { tmp: Some(tmp.clone()), ..w.deps.clone() }, w.spawn, &Default::default());
    let core = Updater { handle: w.handle.clone(), busy: w.busy.clone(), ..Arc::into_inner(core).unwrap() };
    WIRED.with(|x| *x.borrow_mut() = Some(Rc::new(Wired { core: Arc::new(core), persist: w.persist, open: w.open })));
    let t0 = Instant::now();
    shutdown();
    assert!(t0.elapsed() < Duration::from_secs(2), "{:?}", t0.elapsed());
    assert!(!w.handle.is_working());
    assert!(!part_path(&t.exe).exists() && !new_path(&t.exe).exists() && !tmp.exists());
}

#[test]
fn cleanup_of_stale_files_is_delayed_and_spares_a_staged_update() {
    let _g = pump_lock();
    let t = manual(Act::Give(release((0, 2, 0))));
    let old = PathBuf::from(format!("{}.old", t.exe.display()));
    std::fs::write(&old, b"MZprev").unwrap();
    let mut job: Option<Box<dyn FnOnce()>> = None;
    schedule_cleanup(t.exe.clone(), |d, f| {
        assert_eq!(d, Duration::from_secs(10));
        job = Some(f);
    });
    assert!(old.exists(), "kept until the new version has run for a while");
    job.take().unwrap()();
    assert!(!old.exists() && t.exe.exists());
    // a download of this run is left alone
    to_ready(&t);
    std::fs::write(&old, b"MZprev").unwrap();
    schedule_cleanup(t.exe.clone(), |_, f| f());
    assert!(new_path(&t.exe).exists() && old.exists());
}

#[test]
fn later_hides_the_version_until_a_newer_one_or_a_manual_check() {
    let _g = pump_lock();
    let t = setup(Act::Give(release((0, 2, 0))), true, true, 0, inline);
    pump();
    assert_eq!(t.ui.get_update_action(), 2);
    let before = PERSISTS.with(Cell::get);
    t.ui.invoke_update_later();
    assert_eq!(update_keys().update_dismissed_version, "0.2.0");
    assert!(PERSISTS.with(Cell::get) > before);
    assert_eq!((t.ui.get_update_action(), t.ui.get_update_text().to_string()), (1, format!("Version {}", current())));
    // next start: the auto-check finds the same version and stays quiet
    let t2 = setup(Act::Give(release((0, 2, 0))), true, true, 0, inline);
    pump();
    assert_eq!(t2.ui.get_update_action(), 1);
    t2.ui.invoke_update_check();
    pump();
    assert_eq!(t2.ui.get_update_action(), 2, "the user asked: show it");
    let t3 = setup(Act::Give(release((0, 3, 0))), true, true, 0, inline);
    pump();
    assert_eq!((t3.ui.get_update_action(), t3.ui.get_update_text().as_str()), (2, "Version 0.3.0 available"));
}

#[test]
fn notes_link_opens_only_github_https() {
    let _g = pump_lock();
    let t = manual(Act::Give(release((0, 2, 0))));
    for bad in ["https://evil.example/x", "http://github.com/o/r", "file:///C:/Windows/System32/calc.exe", ""] {
        t.ui.set_update_notes_url(bad.into());
        t.ui.invoke_open_notes();
    }
    assert!(OPENED.with(|o| o.borrow().is_empty()));
    t.ui.invoke_update_check();
    pump();
    t.ui.invoke_open_notes();
    assert_eq!(OPENED.with(|o| o.borrow().clone()), ["https://github.com/o/r/releases/tag/v0.2.0"]);
}

#[test]
fn each_process_gets_its_own_temp_folder() {
    let (a, b) = (deps_for("o/r", "RWx"), deps_for("o/r", "RWx"));
    let (ta, tb) = (a.tmp.clone().unwrap(), b.tmp.clone().unwrap());
    assert!(a.enabled && ta != tb && ta.is_dir() && tb.is_dir());
    let pid = std::process::id().to_string();
    assert!(ta.starts_with(std::env::temp_dir()) && ta.file_name().unwrap().to_string_lossy().contains(&pid));
    let _ = (std::fs::remove_dir(ta), std::fs::remove_dir(tb));
}
